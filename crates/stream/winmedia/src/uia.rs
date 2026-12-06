//! Dedicated-thread Microsoft UI Automation (UIA) engine for Windows AI Agent control.
//!
//! Design:
//! - Owns a single COM MTA OS thread (`moralink-win-uia`) holding a reusable `IUIAutomation`
//!   instance and a 60-second element reference cache (`win-ui-<seq>-n<idx>`).
//! - Never blocks `stream-host` media/input hot loops.
//! - Prefers semantic UIA Control Patterns (`Invoke`, `Value`, `Toggle`, `SelectionItem`,
//!   `ExpandCollapse`, `Scroll`) so Agent actions work cleanly without hijacking the cursor
//!   whenever possible, and gracefully falls back to arbitrated Win32 `SendInput`.

use crate::desktop;
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use session::desktop_bridge::{DisplayGeometry, LocalRect, SharedDesktopHub};
use std::collections::VecDeque;
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR, BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded, IUIAutomation,
    IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTogglePattern, IUIAutomationTreeWalker, IUIAutomationValuePattern,
    ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement, ScrollAmount_NoAmount,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_ClassNamePropertyId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_CustomControlTypeId, UIA_DataGridControlTypeId,
    UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_ExpandCollapsePatternId, UIA_GroupControlTypeId, UIA_HasKeyboardFocusPropertyId,
    UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_InvokePatternId,
    UIA_IsEnabledPropertyId, UIA_IsExpandCollapsePatternAvailablePropertyId,
    UIA_IsInvokePatternAvailablePropertyId, UIA_IsKeyboardFocusablePropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsScrollPatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId, UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId, UIA_IsWindowPatternAvailablePropertyId,
    UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId,
    UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_ProcessIdPropertyId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_ScrollPatternId, UIA_SelectionItemPatternId, UIA_SliderControlTypeId,
    UIA_SplitButtonControlTypeId, UIA_TabControlTypeId, UIA_TabItemControlTypeId,
    UIA_TextControlTypeId, UIA_TogglePatternId, UIA_ToolBarControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
    UIA_WindowControlTypeId, UIA_CONTROLTYPE_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SetForegroundWindow, ShowWindow, SW_RESTORE,
};
use wire::input::MouseButton;

const CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_VISITED_ELEMENTS: usize = 1600;
const TRAVERSAL_BUDGET: Duration = Duration::from_millis(1600);

enum UiaRequest {
    Snapshot {
        hub: Arc<SharedDesktopHub>,
        params: Value,
        reply: mpsc::SyncSender<Result<Value>>,
    },
    Action {
        hub: Arc<SharedDesktopHub>,
        params: Value,
        reply: mpsc::SyncSender<Result<Value>>,
    },
}

struct UiaWorkerHandle {
    tx: mpsc::SyncSender<UiaRequest>,
}

static UIA_WORKER: OnceLock<Result<UiaWorkerHandle, String>> = OnceLock::new();

fn worker() -> Result<&'static UiaWorkerHandle> {
    let entry = UIA_WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<UiaRequest>(16);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let spawn = std::thread::Builder::new()
            .name("moralink-win-uia".into())
            .spawn(move || uia_thread_main(rx, ready_tx));
        if let Err(err) = spawn {
            return Err(format!("启动 Windows UIA 工作线程失败: {err}"));
        }
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(UiaWorkerHandle { tx }),
            Ok(Err(err)) => Err(err),
            Err(_) => Err("Windows UIA 工作线程初始化超时".into()),
        }
    });
    match entry {
        Ok(h) => Ok(h),
        Err(err) => Err(anyhow!("{err}")),
    }
}

/// Captures a compact accessibility tree snapshot of the active (or selected) Windows window.
pub fn snapshot(hub: Arc<SharedDesktopHub>, params: Value, timeout: Duration) -> Result<Value> {
    desktop::ensure_dpi_awareness();
    let w = worker()?;
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    w.tx.send(UiaRequest::Snapshot {
        hub,
        params,
        reply: reply_tx,
    })
    .map_err(|_| anyhow!("Windows UIA 工作线程不可用"))?;
    reply_rx
        .recv_timeout(timeout)
        .map_err(|_| anyhow!("Windows ui.snapshot 执行超时"))?
}

/// Executes a semantic UIA action (with arbitrated `SendInput` fallback) on Windows.
pub fn action(hub: Arc<SharedDesktopHub>, params: Value, timeout: Duration) -> Result<Value> {
    desktop::ensure_dpi_awareness();
    let w = worker()?;
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    w.tx.send(UiaRequest::Action {
        hub,
        params,
        reply: reply_tx,
    })
    .map_err(|_| anyhow!("Windows UIA 工作线程不可用"))?;
    reply_rx
        .recv_timeout(timeout)
        .map_err(|_| anyhow!("Windows ui.action 执行超时"))?
}

#[derive(Clone, Debug)]
struct TopWindowInfo {
    hwnd: isize,
    title: String,
    process_name: String,
    pid: u32,
    rect: RECT,
    focused: bool,
    display_name: Option<String>,
}

#[derive(Clone, Debug)]
struct CachedNodeMeta {
    id: String,
    short_id: String,
    name: String,
    role: String,
    class_name: String,
    automation_id: String,
    value: String,
    screen_rect: RECT,
    local_rect: LocalRect,
    clickable: bool,
    editable: bool,
    scrollable: bool,
    enabled: bool,
    visible: bool,
    focused: bool,
    patterns: Vec<&'static str>,
}

struct CachedEntry {
    meta: CachedNodeMeta,
    element: IUIAutomationElement,
}

struct SnapshotCache {
    seq: u64,
    snapshot_id: String,
    created_at: Instant,
    display: Option<DisplayGeometry>,
    entries: Vec<CachedEntry>,
}

impl Default for SnapshotCache {
    fn default() -> Self {
        Self {
            seq: 0,
            snapshot_id: String::new(),
            created_at: Instant::now(),
            display: None,
            entries: Vec::new(),
        }
    }
}

struct UiaContext {
    automation: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    cache_req: IUIAutomationCacheRequest,
    cache: SnapshotCache,
}

fn uia_thread_main(rx: mpsc::Receiver<UiaRequest>, ready: mpsc::SyncSender<Result<(), String>>) {
    desktop::ensure_dpi_awareness();
    let ctx = unsafe { init_uia_context() };
    let mut ctx = match ctx {
        Ok(c) => {
            let _ = ready.send(Ok(()));
            c
        }
        Err(err) => {
            let _ = ready.send(Err(format!("{err:#}")));
            return;
        }
    };

    while let Ok(req) = rx.recv() {
        match req {
            UiaRequest::Snapshot { hub, params, reply } => {
                let res = ctx.handle_snapshot(&hub, &params);
                let _ = reply.send(res);
            }
            UiaRequest::Action { hub, params, reply } => {
                let res = ctx.handle_action(&hub, &params);
                let _ = reply.send(res);
            }
        }
    }
}

unsafe fn init_uia_context() -> Result<UiaContext> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let automation: IUIAutomation =
        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .context("初始化 IUIAutomation COM 实例失败")?;
    let walker = automation
        .ControlViewWalker()
        .context("获取 ControlViewWalker 失败")?;
    let cache_req = automation
        .CreateCacheRequest()
        .context("创建 IUIAutomationCacheRequest 失败")?;
    for prop in [
        UIA_NamePropertyId,
        UIA_ControlTypePropertyId,
        UIA_AutomationIdPropertyId,
        UIA_ClassNamePropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_IsKeyboardFocusablePropertyId,
        UIA_HasKeyboardFocusPropertyId,
        UIA_ProcessIdPropertyId,
        UIA_ValueValuePropertyId,
        UIA_IsInvokePatternAvailablePropertyId,
        UIA_IsValuePatternAvailablePropertyId,
        UIA_IsTogglePatternAvailablePropertyId,
        UIA_IsSelectionItemPatternAvailablePropertyId,
        UIA_IsExpandCollapsePatternAvailablePropertyId,
        UIA_IsScrollPatternAvailablePropertyId,
        UIA_IsWindowPatternAvailablePropertyId,
    ] {
        let _ = cache_req.AddProperty(prop);
    }
    Ok(UiaContext {
        automation,
        walker,
        cache_req,
        cache: SnapshotCache::default(),
    })
}

fn process_name_for_pid(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string()
    }
}

fn enumerate_top_windows(displays: &[DisplayGeometry]) -> Vec<TopWindowInfo> {
    struct State<'a> {
        fg: HWND,
        displays: &'a [DisplayGeometry],
        out: Vec<TopWindowInfo>,
    }

    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let st = unsafe { &mut *(lparam.0 as *mut State<'_>) };
        if hwnd.is_invalid() || hwnd == unsafe { GetShellWindow() } || hwnd == unsafe { GetDesktopWindow() } {
            return true.into();
        }
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return true.into();
        }
        let title_len = unsafe { GetWindowTextLengthW(hwnd) };
        if title_len <= 0 {
            return true.into();
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return true.into();
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w < 32 || h < 24 {
            return true.into();
        }
        let mut buf = vec![0u16; (title_len as usize) + 1];
        let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if copied <= 0 {
            return true.into();
        }
        let title = String::from_utf16_lossy(&buf[..copied as usize])
            .trim()
            .to_string();
        if title.is_empty() {
            return true.into();
        }
        let mut pid = 0u32;
        unsafe {
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        let cx = rect.left + w / 2;
        let cy = rect.top + h / 2;
        let display_name = st
            .displays
            .iter()
            .find(|d| d.contains_point(cx, cy))
            .map(|d| d.name.clone());
        st.out.push(TopWindowInfo {
            hwnd: hwnd.0 as isize,
            title: truncate_chars(&title, 120),
            process_name: process_name_for_pid(pid),
            pid,
            rect,
            focused: hwnd == st.fg,
            display_name,
        });
        (st.out.len() < 40).into()
    }

    let fg = unsafe { GetForegroundWindow() };
    let mut state = State {
        fg,
        displays,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM((&mut state as *mut State<'_>) as isize));
    }
    state.out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

#[allow(non_upper_case_globals)]
fn control_type_name(id: UIA_CONTROLTYPE_ID) -> &'static str {
    match id {
        UIA_ButtonControlTypeId => "Button",
        UIA_EditControlTypeId => "Edit",
        UIA_DocumentControlTypeId => "Document",
        UIA_HyperlinkControlTypeId => "Hyperlink",
        UIA_CheckBoxControlTypeId => "CheckBox",
        UIA_RadioButtonControlTypeId => "RadioButton",
        UIA_ComboBoxControlTypeId => "ComboBox",
        UIA_ListControlTypeId => "List",
        UIA_ListItemControlTypeId => "ListItem",
        UIA_MenuControlTypeId => "Menu",
        UIA_MenuBarControlTypeId => "MenuBar",
        UIA_MenuItemControlTypeId => "MenuItem",
        UIA_TabControlTypeId => "Tab",
        UIA_TabItemControlTypeId => "TabItem",
        UIA_TextControlTypeId => "Text",
        UIA_TreeControlTypeId => "Tree",
        UIA_TreeItemControlTypeId => "TreeItem",
        UIA_WindowControlTypeId => "Window",
        UIA_PaneControlTypeId => "Pane",
        UIA_ToolBarControlTypeId => "ToolBar",
        UIA_SliderControlTypeId => "Slider",
        UIA_ScrollBarControlTypeId => "ScrollBar",
        UIA_DataGridControlTypeId => "DataGrid",
        UIA_DataItemControlTypeId => "DataItem",
        UIA_GroupControlTypeId => "Group",
        UIA_ImageControlTypeId => "Image",
        UIA_SplitButtonControlTypeId => "SplitButton",
        UIA_CustomControlTypeId => "Custom",
        _ => "Control",
    }
}

fn variant_bool(v: Result<VARIANT, windows::core::Error>) -> bool {
    v.ok()
        .and_then(|var| bool::try_from(&var).ok())
        .unwrap_or(false)
}

fn variant_string(v: Result<VARIANT, windows::core::Error>) -> String {
    v.ok()
        .and_then(|var| BSTR::try_from(&var).ok())
        .map(|b| truncate_chars(&b.to_string(), 160))
        .unwrap_or_default()
}

fn rect_json(r: RECT) -> Value {
    let w = (r.right - r.left).max(0);
    let h = (r.bottom - r.top).max(0);
    json!({
        "left": r.left,
        "top": r.top,
        "right": r.right,
        "bottom": r.bottom,
        "width": w,
        "height": h,
    })
}

fn local_rect_json(r: LocalRect) -> Value {
    json!({
        "left": r.left,
        "top": r.top,
        "right": r.right,
        "bottom": r.bottom,
        "width": r.width,
        "height": r.height,
    })
}

impl UiaContext {
    fn resolve_root_window(
        &self,
        params: &Value,
        windows: &[TopWindowInfo],
        display: &DisplayGeometry,
    ) -> Option<TopWindowInfo> {
        // Explicit hwnd
        if let Some(hwnd) = params.get("hwnd").and_then(Value::as_i64) {
            if let Some(w) = windows.iter().find(|w| w.hwnd == hwnd as isize) {
                return Some(w.clone());
            }
            return Some(TopWindowInfo {
                hwnd: hwnd as isize,
                title: String::new(),
                process_name: String::new(),
                pid: 0,
                rect: RECT::default(),
                focused: false,
                display_name: Some(display.name.clone()),
            });
        }
        // Explicit title or processName filter
        if let Some(title_q) = params
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let q = title_q.to_ascii_lowercase();
            if let Some(w) = windows
                .iter()
                .find(|w| w.title.to_ascii_lowercase().contains(&q))
            {
                return Some(w.clone());
            }
        }
        if let Some(proc_q) = params
            .get("processName")
            .or_else(|| params.get("process"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let q = proc_q.to_ascii_lowercase();
            if let Some(w) = windows
                .iter()
                .find(|w| w.process_name.to_ascii_lowercase().contains(&q))
            {
                return Some(w.clone());
            }
        }
        let scope = params
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("foreground")
            .trim()
            .to_ascii_lowercase();
        if scope == "display" {
            // Prefer focused window on the target display, otherwise top-most visible window on it.
            if let Some(w) = windows.iter().find(|w| {
                w.focused
                    && w.display_name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(&display.name))
            }) {
                return Some(w.clone());
            }
            if let Some(w) = windows.iter().find(|w| {
                w.display_name
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&display.name))
            }) {
                return Some(w.clone());
            }
        }
        if let Some(fg) = windows.iter().find(|w| w.focused) {
            return Some(fg.clone());
        }
        windows.first().cloned()
    }

    fn handle_snapshot(&mut self, hub: &SharedDesktopHub, params: &Value) -> Result<Value> {
        let displays = desktop::list_displays(hub).unwrap_or_default();
        let explicit_display = params.get("display").and_then(Value::as_str);
        let target_display = desktop::resolve_display(hub, explicit_display).unwrap_or_else(|_| {
            DisplayGeometry {
                name: "primary".into(),
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
                primary: true,
                is_virtual: false,
            }
        });
        let windows = enumerate_top_windows(&displays);
        let chosen_win = self.resolve_root_window(params, &windows, &target_display);

        // Align coordinate frame to the monitor hosting the chosen window (unless display explicitly pinned).
        let coord_display = if explicit_display.is_some() {
            target_display.clone()
        } else if let Some(ref w) = chosen_win {
            w.display_name
                .as_deref()
                .and_then(|name| displays.iter().find(|d| d.name.eq_ignore_ascii_case(name)))
                .cloned()
                .unwrap_or_else(|| target_display.clone())
        } else {
            target_display.clone()
        };

        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(120)
            .clamp(10, 300) as usize;
        let max_depth = params
            .get("maxDepth")
            .or_else(|| params.get("max_depth"))
            .and_then(Value::as_u64)
            .unwrap_or(8)
            .clamp(1, 16) as usize;
        let include_offscreen = params
            .get("includeOffscreen")
            .or_else(|| params.get("include_offscreen"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let root_elem: IUIAutomationElement = unsafe {
            if let Some(ref win) = chosen_win {
                self.automation
                    .ElementFromHandleBuildCache(HWND(win.hwnd as *mut _), &self.cache_req)
                    .or_else(|_| self.automation.GetRootElementBuildCache(&self.cache_req))
                    .context("无法读取目标窗口 UIA 根节点")?
            } else {
                self.automation
                    .GetRootElementBuildCache(&self.cache_req)
                    .context("无法读取桌面 UIA 根节点")?
            }
        };

        self.cache.seq = self.cache.seq.saturating_add(1);
        let snap_id = format!("win-ui-{}", self.cache.seq);

        let mut entries: Vec<CachedEntry> = Vec::with_capacity(limit.min(128));
        let mut nodes_json: Vec<Value> = Vec::with_capacity(limit.min(128));
        let mut targets_json: Vec<Value> = Vec::with_capacity(limit.min(120));

        let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
        queue.push_back((root_elem, 0));
        let started = Instant::now();
        let mut visited = 0usize;
        let mut truncated = false;

        while let Some((elem, depth)) = queue.pop_front() {
            if entries.len() >= limit || visited >= MAX_VISITED_ELEMENTS || started.elapsed() >= TRAVERSAL_BUDGET {
                truncated = true;
                break;
            }
            visited += 1;

            let meta_opt = unsafe {
                extract_cached_meta(&elem, &coord_display, include_offscreen, depth == 0)
            };

            if depth < max_depth && queue.len() < MAX_VISITED_ELEMENTS * 2 {
                unsafe {
                    if let Ok(mut child) = self
                        .walker
                        .GetFirstChildElementBuildCache(&elem, &self.cache_req)
                    {
                        let mut siblings = 0usize;
                        loop {
                            queue.push_back((child.clone(), depth + 1));
                            siblings += 1;
                            if siblings >= 256
                                || queue.len() >= MAX_VISITED_ELEMENTS * 2
                                || started.elapsed() >= TRAVERSAL_BUDGET
                            {
                                truncated = true;
                                break;
                            }
                            match self
                                .walker
                                .GetNextSiblingElementBuildCache(&child, &self.cache_req)
                            {
                                Ok(next) => child = next,
                                Err(_) => break,
                            }
                        }
                    }
                }
            }

            let Some(mut meta) = meta_opt else {
                continue;
            };
            let idx = entries.len();
            let short_id = format!("n{idx}");
            let full_id = format!("{snap_id}-{short_id}");
            meta.id = full_id.clone();
            meta.short_id = short_id.clone();

            let label = if !meta.name.is_empty() {
                meta.name.clone()
            } else if !meta.value.is_empty() {
                meta.value.clone()
            } else {
                meta.automation_id.clone()
            };

            let actionable = meta.clickable || meta.editable || meta.scrollable;
            let (cx, cy) = meta.local_rect.center();

            nodes_json.push(json!({
                "id": full_id,
                "shortId": short_id,
                "role": meta.role,
                "class": meta.class_name,
                "text": label,
                "name": meta.name,
                "value": meta.value,
                "automationId": meta.automation_id,
                "x": meta.local_rect.left,
                "y": meta.local_rect.top,
                "w": meta.local_rect.width,
                "h": meta.local_rect.height,
                "bounds": local_rect_json(meta.local_rect),
                "screenBounds": rect_json(meta.screen_rect),
                "clickable": meta.clickable,
                "editable": meta.editable,
                "scrollable": meta.scrollable,
                "enabled": meta.enabled,
                "visible": meta.visible,
                "focused": meta.focused,
                "patterns": meta.patterns,
            }));

            if meta.visible && !meta.local_rect.is_empty() && (actionable || !label.is_empty()) && targets_json.len() < 120 {
                targets_json.push(json!({
                    "target": meta.id,
                    "shortId": meta.short_id,
                    "text": label,
                    "role": meta.role,
                    "automationId": meta.automation_id,
                    "bounds": local_rect_json(meta.local_rect),
                    "screenBounds": rect_json(meta.screen_rect),
                    "center": { "x": cx, "y": cy },
                    "clickable": meta.clickable,
                    "editable": meta.editable,
                    "scrollable": meta.scrollable,
                    "patterns": meta.patterns,
                }));
            }

            entries.push(CachedEntry {
                meta,
                element: elem,
            });
        }

        self.cache.snapshot_id = snap_id.clone();
        self.cache.created_at = Instant::now();
        self.cache.display = Some(coord_display.clone());
        self.cache.entries = entries;

        let windows_json: Vec<Value> = windows
            .iter()
            .take(24)
            .map(|w| {
                json!({
                    "hwnd": w.hwnd,
                    "title": w.title,
                    "processName": w.process_name,
                    "pid": w.pid,
                    "focused": w.focused,
                    "display": w.display_name,
                    "bounds": rect_json(w.rect),
                })
            })
            .collect();

        let fg_pkg = chosen_win
            .as_ref()
            .map(|w| w.process_name.clone())
            .unwrap_or_default();
        let window_obj = chosen_win.as_ref().map(|w| {
            json!({
                "hwnd": w.hwnd,
                "title": w.title,
                "processName": w.process_name,
                "pid": w.pid,
                "bounds": rect_json(w.rect),
            })
        });

        Ok(json!({
            "ok": true,
            "platform": "windows",
            "snapshotId": snap_id,
            "display": coord_display,
            "window": window_obj,
            "foregroundPackage": fg_pkg,
            "nodeCount": nodes_json.len(),
            "targetCount": targets_json.len(),
            "visited": visited,
            "truncated": truncated,
            "controlState": hub.status(),
            "windows": windows_json,
            "targets": targets_json,
            "nodes": nodes_json,
        }))
    }

    fn resolve_cached_index(&self, target: &str) -> Option<usize> {
        if self.cache.entries.is_empty() || self.cache.created_at.elapsed() > CACHE_TTL {
            return None;
        }
        let t = target.trim();
        if t.is_empty() {
            return None;
        }
        let prefix = format!("{}-n", self.cache.snapshot_id);
        let idx_str = if let Some(rest) = t.strip_prefix(&prefix) {
            rest
        } else if let Some(rest) = t.strip_prefix('n') {
            rest
        } else {
            return None;
        };
        let idx: usize = idx_str.parse().ok()?;
        (idx < self.cache.entries.len()).then_some(idx)
    }

    fn find_cached_by_automation_id(&self, aid: &str) -> Option<usize> {
        if self.cache.entries.is_empty() || self.cache.created_at.elapsed() > CACHE_TTL {
            return None;
        }
        self.cache
            .entries
            .iter()
            .position(|e| !e.meta.automation_id.is_empty() && e.meta.automation_id.eq_ignore_ascii_case(aid))
    }

    fn find_cached_by_text(&self, query: &str) -> Option<usize> {
        if self.cache.entries.is_empty() || self.cache.created_at.elapsed() > CACHE_TTL {
            return None;
        }
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return None;
        }
        // Pass 1: exact match on actionable element
        if let Some(i) = self.cache.entries.iter().position(|e| {
            (e.meta.clickable || e.meta.editable)
                && (e.meta.name.to_ascii_lowercase() == q || e.meta.value.to_ascii_lowercase() == q)
        }) {
            return Some(i);
        }
        // Pass 2: exact match on any element
        if let Some(i) = self.cache.entries.iter().position(|e| {
            e.meta.name.to_ascii_lowercase() == q || e.meta.value.to_ascii_lowercase() == q
        }) {
            return Some(i);
        }
        // Pass 3: substring match on actionable element
        if let Some(i) = self.cache.entries.iter().position(|e| {
            (e.meta.clickable || e.meta.editable)
                && (e.meta.name.to_ascii_lowercase().contains(&q)
                    || e.meta.value.to_ascii_lowercase().contains(&q))
        }) {
            return Some(i);
        }
        // Pass 4: substring match on any element
        self.cache.entries.iter().position(|e| {
            e.meta.name.to_ascii_lowercase().contains(&q)
                || e.meta.value.to_ascii_lowercase().contains(&q)
        })
    }

    fn ensure_fresh_cache_if_needed(&mut self, hub: &SharedDesktopHub, params: &Value) {
        if self.cache.entries.is_empty() || self.cache.created_at.elapsed() > CACHE_TTL {
            let _ = self.handle_snapshot(hub, &json!({ "display": params.get("display") }));
        }
    }

    fn handle_action(&mut self, hub: &SharedDesktopHub, params: &Value) -> Result<Value> {
        let human = params.get("human").and_then(Value::as_bool).unwrap_or(false);
        let force = params.get("force").and_then(Value::as_bool).unwrap_or(false) || human;
        desktop::authorize_desktop_mutation(hub, human, force)?;

        let op_raw = params
            .get("operation")
            .or_else(|| params.get("action"))
            .or_else(|| params.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("click")
            .trim()
            .to_ascii_lowercase();

        // Window activation / switching
        if matches!(
            op_raw.as_str(),
            "activate_window" | "focus_window" | "switch_window"
        ) {
            return self.activate_window(hub, params);
        }

        // Direct key / hotkey action
        if matches!(op_raw.as_str(), "key" | "hotkey") {
            let key = params
                .get("key")
                .or_else(|| params.get("text"))
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("ui.action key 缺少 key 参数"))?;
            let ok = desktop::send_key_authorized(key)?;
            if !ok {
                anyhow::bail!("SendInput 按键被拦截（前台可能为提权窗口）");
            }
            return Ok(json!({
                "ok": true,
                "operation": op_raw,
                "method": "send_input_scancode",
                "key": key,
                "controlState": hub.status(),
            }));
        }

        // Direct coordinate tap/click
        if matches!(
            op_raw.as_str(),
            "tap" | "click" | "double_click" | "right_click"
        ) && params.get("x").is_some()
            && params.get("y").is_some()
            && params.get("target").is_none()
            && params.get("text").is_none()
            && params.get("automationId").is_none()
        {
            let x = params
                .get("x")
                .and_then(Value::as_f64)
                .ok_or_else(|| anyhow!("无效坐标 x"))?
                .round() as i32;
            let y = params
                .get("y")
                .and_then(Value::as_f64)
                .ok_or_else(|| anyhow!("无效坐标 y"))?
                .round() as i32;
            let disp = desktop::resolve_display(hub, params.get("display").and_then(Value::as_str))?;
            let sx = disp.left.saturating_add(x);
            let sy = disp.top.saturating_add(y);
            let button = if op_raw == "right_click" {
                MouseButton::Right
            } else {
                MouseButton::Left
            };
            let double = op_raw == "double_click";
            let ok = desktop::click_screen_point_authorized(hub, sx, sy, button, double)?;
            if !ok {
                anyhow::bail!("SendInput 坐标点击被拦截");
            }
            return Ok(json!({
                "ok": true,
                "operation": op_raw,
                "method": "send_input_mouse",
                "x": x,
                "y": y,
                "controlState": hub.status(),
            }));
        }

        // Resolve target UI element (refreshing snapshot automatically for text/automationId lookups)
        let target_str = params
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let aid_str = params
            .get("automationId")
            .or_else(|| params.get("automation_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let match_text = if matches!(op_raw.as_str(), "type" | "set_text" | "settext" | "clear_text" | "cleartext") {
            params
                .get("name")
                .or_else(|| params.get("label"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
        } else {
            params
                .get("text")
                .or_else(|| params.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
        };

        let mut resolved_idx = self
            .resolve_cached_index(target_str)
            .or_else(|| (!aid_str.is_empty()).then(|| self.find_cached_by_automation_id(aid_str)).flatten())
            .or_else(|| (!match_text.is_empty()).then(|| self.find_cached_by_text(match_text)).flatten());

        if resolved_idx.is_none() && (!aid_str.is_empty() || !match_text.is_empty()) {
            let _ = self.handle_snapshot(hub, &json!({ "display": params.get("display") }));
            resolved_idx = (!aid_str.is_empty())
                .then(|| self.find_cached_by_automation_id(aid_str))
                .flatten()
                .or_else(|| (!match_text.is_empty()).then(|| self.find_cached_by_text(match_text)).flatten());
        } else if resolved_idx.is_none() && target_str.is_empty() {
            self.ensure_fresh_cache_if_needed(hub, params);
        }

        // Text input operations (`type` / `set_text` / `settext` / `clear_text`)
        if matches!(
            op_raw.as_str(),
            "type" | "set_text" | "settext" | "clear_text" | "cleartext"
        ) {
            let value = if matches!(op_raw.as_str(), "clear_text" | "cleartext") {
                ""
            } else {
                params.get("text").and_then(Value::as_str).unwrap_or("")
            };
            let clear = params
                .get("clear")
                .and_then(Value::as_bool)
                .unwrap_or(matches!(
                    op_raw.as_str(),
                    "set_text" | "settext" | "clear_text" | "cleartext"
                ));
            let submit = params
                .get("submit")
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let elem_and_meta = if let Some(idx) = resolved_idx {
                let entry = &self.cache.entries[idx];
                Some((entry.element.clone(), Some(entry.meta.clone())))
            } else {
                unsafe { self.automation.GetFocusedElement().ok().map(|e| (e, None)) }
            };

            if let Some((elem, meta_opt)) = elem_and_meta {
                // Fast semantic path: ValuePattern::SetValue (no mouse/IME required)
                if clear {
                    if let Ok(vp) = unsafe {
                        elem.GetCurrentPattern(UIA_ValuePatternId)
                            .and_then(|u| u.cast::<IUIAutomationValuePattern>())
                    } {
                        if unsafe { vp.SetValue(&BSTR::from(value)) }.is_ok() {
                            if submit {
                                let _ = unsafe { elem.SetFocus() };
                                let _ = desktop::send_key_authorized("Return");
                            }
                            return Ok(json!({
                                "ok": true,
                                "operation": op_raw,
                                "method": "uia_value_pattern",
                                "target": meta_opt.as_ref().map(|m| &m.id),
                                "controlState": hub.status(),
                            }));
                        }
                    }
                }
                // Fallback: focus/click the element, optionally Ctrl+A + BackSpace, then Unicode SendInput
                let focused = unsafe { elem.SetFocus() }.is_ok();
                if !focused {
                    if let Some(ref m) = meta_opt {
                        if m.screen_rect.right > m.screen_rect.left
                            && m.screen_rect.bottom > m.screen_rect.top
                        {
                            let cx = (m.screen_rect.left + m.screen_rect.right) / 2;
                            let cy = (m.screen_rect.top + m.screen_rect.bottom) / 2;
                            let _ = desktop::click_screen_point_authorized(
                                hub,
                                cx,
                                cy,
                                MouseButton::Left,
                                false,
                            );
                        }
                    }
                }
                if clear {
                    let _ = desktop::send_key_authorized("ctrl+a");
                    let _ = desktop::send_key_authorized("BackSpace");
                }
                let ok = desktop::type_unicode_authorized(value, submit)?;
                if !ok {
                    anyhow::bail!("SendInput 文本输入被系统拦截");
                }
                return Ok(json!({
                    "ok": true,
                    "operation": op_raw,
                    "method": "send_input_unicode",
                    "target": meta_opt.as_ref().map(|m| &m.id),
                    "controlState": hub.status(),
                }));
            }

            let ok = desktop::type_unicode_authorized(value, submit)?;
            if !ok {
                anyhow::bail!("SendInput 文本输入被系统拦截");
            }
            return Ok(json!({
                "ok": true,
                "operation": op_raw,
                "method": "send_input_unicode",
                "controlState": hub.status(),
            }));
        }

        // Scroll operations
        if matches!(
            op_raw.as_str(),
            "scroll" | "scroll_forward" | "scrollforward" | "scroll_backward" | "scrollbackward"
        ) {
            let dir = params
                .get("direction")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_else(|| {
                    if op_raw.contains("backward") {
                        "up".into()
                    } else {
                        "down".into()
                    }
                });
            let (horiz, vert, wheel_delta) = match dir.as_str() {
                "up" => (ScrollAmount_NoAmount, ScrollAmount_LargeDecrement, 360i16),
                "left" => (ScrollAmount_LargeDecrement, ScrollAmount_NoAmount, 360i16),
                "right" => (ScrollAmount_LargeIncrement, ScrollAmount_NoAmount, -360i16),
                _ => (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement, -360i16),
            };
            if let Some(idx) = resolved_idx {
                let entry = &self.cache.entries[idx];
                if let Ok(sp) = unsafe {
                    entry
                        .element
                        .GetCurrentPattern(UIA_ScrollPatternId)
                        .and_then(|u| u.cast::<IUIAutomationScrollPattern>())
                } {
                    if unsafe { sp.Scroll(horiz, vert) }.is_ok() {
                        return Ok(json!({
                            "ok": true,
                            "operation": op_raw,
                            "method": "uia_scroll_pattern",
                            "target": entry.meta.id,
                            "direction": dir,
                            "controlState": hub.status(),
                        }));
                    }
                }
                let r = entry.meta.screen_rect;
                let pt = (r.right > r.left && r.bottom > r.top)
                    .then_some(((r.left + r.right) / 2, (r.top + r.bottom) / 2));
                let ok = desktop::scroll_screen_point_authorized(hub, pt, wheel_delta)?;
                if !ok {
                    anyhow::bail!("SendInput 滚轮操作被系统拦截");
                }
                return Ok(json!({
                    "ok": true,
                    "operation": op_raw,
                    "method": "send_input_wheel",
                    "target": entry.meta.id,
                    "direction": dir,
                    "controlState": hub.status(),
                }));
            }
            let ok = desktop::scroll_screen_point_authorized(hub, None, wheel_delta)?;
            if !ok {
                anyhow::bail!("SendInput 滚轮操作被系统拦截");
            }
            return Ok(json!({
                "ok": true,
                "operation": op_raw,
                "method": "send_input_wheel",
                "direction": dir,
                "controlState": hub.status(),
            }));
        }

        // All remaining element-targeted semantic operations require a resolved element
        let Some(idx) = resolved_idx else {
            anyhow::bail!(
                "ui_node_missing: 未找到目标控件（target={:?}, automationId={:?}, text={:?}；请先调用 ui.snapshot 刷新）",
                target_str,
                aid_str,
                match_text
            );
        };
        let elem = self.cache.entries[idx].element.clone();
        let meta = self.cache.entries[idx].meta.clone();

        if op_raw == "focus" {
            unsafe { elem.SetFocus() }.context("UIA SetFocus 失败")?;
            return Ok(json!({
                "ok": true,
                "operation": "focus",
                "method": "uia_focus",
                "target": meta.id,
                "matched": meta.name,
                "controlState": hub.status(),
            }));
        }

        if op_raw == "toggle" {
            if let Ok(tp) = unsafe {
                elem.GetCurrentPattern(UIA_TogglePatternId)
                    .and_then(|u| u.cast::<IUIAutomationTogglePattern>())
            } {
                unsafe { tp.Toggle() }.context("UIA Toggle 失败")?;
                return Ok(json!({
                    "ok": true,
                    "operation": "toggle",
                    "method": "uia_toggle_pattern",
                    "target": meta.id,
                    "matched": meta.name,
                    "controlState": hub.status(),
                }));
            }
        }

        if op_raw == "select" {
            if let Ok(sp) = unsafe {
                elem.GetCurrentPattern(UIA_SelectionItemPatternId)
                    .and_then(|u| u.cast::<IUIAutomationSelectionItemPattern>())
            } {
                unsafe { sp.Select() }.context("UIA Select 失败")?;
                return Ok(json!({
                    "ok": true,
                    "operation": "select",
                    "method": "uia_selection_item_pattern",
                    "target": meta.id,
                    "matched": meta.name,
                    "controlState": hub.status(),
                }));
            }
        }

        if matches!(op_raw.as_str(), "expand" | "collapse") {
            if let Ok(ep) = unsafe {
                elem.GetCurrentPattern(UIA_ExpandCollapsePatternId)
                    .and_then(|u| u.cast::<IUIAutomationExpandCollapsePattern>())
            } {
                if op_raw == "expand" {
                    unsafe { ep.Expand() }.context("UIA Expand 失败")?;
                } else {
                    unsafe { ep.Collapse() }.context("UIA Collapse 失败")?;
                }
                return Ok(json!({
                    "ok": true,
                    "operation": op_raw,
                    "method": "uia_expand_collapse_pattern",
                    "target": meta.id,
                    "matched": meta.name,
                    "controlState": hub.status(),
                }));
            }
        }

        // Semantic click (`click` / `invoke` / `click_text` / `tap`) tries Control Patterns first
        // so the physical mouse cursor does not even need to move if the control supports UIA!
        if matches!(op_raw.as_str(), "click" | "invoke" | "click_text" | "tap") {
            if let Some(method) = unsafe { try_semantic_invoke(&elem) } {
                return Ok(json!({
                    "ok": true,
                    "operation": op_raw,
                    "method": method,
                    "target": meta.id,
                    "matched": meta.name,
                    "controlState": hub.status(),
                }));
            }
        }

        // Fallback (and explicit double_click / right_click): arbitrated SendInput at element center
        let r = unsafe { elem.CurrentBoundingRectangle().unwrap_or(meta.screen_rect) };
        if r.right <= r.left || r.bottom <= r.top {
            anyhow::bail!("目标控件「{}」当前没有可见屏幕坐标，无法执行点击回退", meta.name);
        }
        let cx = (r.left + r.right) / 2;
        let cy = (r.top + r.bottom) / 2;
        let button = if op_raw == "right_click" {
            MouseButton::Right
        } else {
            MouseButton::Left
        };
        let double = op_raw == "double_click";
        let ok = desktop::click_screen_point_authorized(hub, cx, cy, button, double)?;
        if !ok {
            anyhow::bail!("SendInput 点击控件「{}」被系统拦截（窗口可能为管理员提权）", meta.name);
        }
        Ok(json!({
            "ok": true,
            "operation": op_raw,
            "method": "send_input_fallback",
            "target": meta.id,
            "matched": meta.name,
            "center": { "x": meta.local_rect.center().0, "y": meta.local_rect.center().1 },
            "controlState": hub.status(),
        }))
    }

    fn activate_window(&self, hub: &SharedDesktopHub, params: &Value) -> Result<Value> {
        let displays = desktop::list_displays(hub).unwrap_or_default();
        let windows = enumerate_top_windows(&displays);
        let hwnd = if let Some(h) = params.get("hwnd").and_then(Value::as_i64) {
            Some(HWND(h as *mut _))
        } else {
            let title_q = params
                .get("title")
                .or_else(|| params.get("text"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            let proc_q = params
                .get("processName")
                .or_else(|| params.get("process"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            windows
                .iter()
                .find(|w| {
                    title_q
                        .as_ref()
                        .is_some_and(|q| w.title.to_ascii_lowercase().contains(q))
                        || proc_q
                            .as_ref()
                            .is_some_and(|q| w.process_name.to_ascii_lowercase().contains(q))
                })
                .map(|w| HWND(w.hwnd as *mut _))
        };
        let Some(hwnd) = hwnd else {
            anyhow::bail!("未找到匹配的桌面窗口");
        };
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(json!({
            "ok": true,
            "operation": "activate_window",
            "method": "win32_set_foreground",
            "hwnd": hwnd.0 as isize,
            "controlState": hub.status(),
        }))
    }
}

unsafe fn try_semantic_invoke(elem: &IUIAutomationElement) -> Option<&'static str> {
    if let Ok(inv) = elem
        .GetCurrentPattern(UIA_InvokePatternId)
        .and_then(|u| u.cast::<IUIAutomationInvokePattern>())
    {
        if inv.Invoke().is_ok() {
            return Some("uia_invoke_pattern");
        }
    }
    if let Ok(tog) = elem
        .GetCurrentPattern(UIA_TogglePatternId)
        .and_then(|u| u.cast::<IUIAutomationTogglePattern>())
    {
        if tog.Toggle().is_ok() {
            return Some("uia_toggle_pattern");
        }
    }
    if let Ok(sel) = elem
        .GetCurrentPattern(UIA_SelectionItemPatternId)
        .and_then(|u| u.cast::<IUIAutomationSelectionItemPattern>())
    {
        if sel.Select().is_ok() {
            return Some("uia_selection_item_pattern");
        }
    }
    if let Ok(exp) = elem
        .GetCurrentPattern(UIA_ExpandCollapsePatternId)
        .and_then(|u| u.cast::<IUIAutomationExpandCollapsePattern>())
    {
        if let Ok(state) = exp.CurrentExpandCollapseState() {
            let res = if state == ExpandCollapseState_Collapsed {
                exp.Expand()
            } else if state == ExpandCollapseState_Expanded {
                exp.Collapse()
            } else {
                exp.Expand()
            };
            if res.is_ok() {
                return Some("uia_expand_collapse_pattern");
            }
        }
    }
    None
}

#[allow(non_upper_case_globals)]
unsafe fn extract_cached_meta(
    elem: &IUIAutomationElement,
    display: &DisplayGeometry,
    include_offscreen: bool,
    is_root: bool,
) -> Option<CachedNodeMeta> {
    let offscreen = elem.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false);
    if offscreen && !include_offscreen && !is_root {
        return None;
    }
    let screen_rect = elem.CachedBoundingRectangle().unwrap_or_default();
    let local_rect = display.screen_rect_to_local(
        screen_rect.left,
        screen_rect.top,
        screen_rect.right,
        screen_rect.bottom,
    );
    let name = elem
        .CachedName()
        .map(|b| truncate_chars(&b.to_string(), 140))
        .unwrap_or_default();
    let automation_id = elem
        .CachedAutomationId()
        .map(|b| truncate_chars(&b.to_string(), 100))
        .unwrap_or_default();
    let class_name = elem
        .CachedClassName()
        .map(|b| truncate_chars(&b.to_string(), 80))
        .unwrap_or_default();
    let ctrl_type = elem
        .CachedControlType()
        .unwrap_or(UIA_CustomControlTypeId);
    let role = control_type_name(ctrl_type).to_string();
    let enabled = elem.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
    let focusable = elem
        .CachedIsKeyboardFocusable()
        .map(|b| b.as_bool())
        .unwrap_or(false);
    let focused = elem
        .CachedHasKeyboardFocus()
        .map(|b| b.as_bool())
        .unwrap_or(false);
    let value = variant_string(elem.GetCachedPropertyValue(UIA_ValueValuePropertyId));

    let has_invoke = variant_bool(elem.GetCachedPropertyValue(UIA_IsInvokePatternAvailablePropertyId));
    let has_value = variant_bool(elem.GetCachedPropertyValue(UIA_IsValuePatternAvailablePropertyId));
    let has_toggle = variant_bool(elem.GetCachedPropertyValue(UIA_IsTogglePatternAvailablePropertyId));
    let has_select =
        variant_bool(elem.GetCachedPropertyValue(UIA_IsSelectionItemPatternAvailablePropertyId));
    let has_expand =
        variant_bool(elem.GetCachedPropertyValue(UIA_IsExpandCollapsePatternAvailablePropertyId));
    let has_scroll = variant_bool(elem.GetCachedPropertyValue(UIA_IsScrollPatternAvailablePropertyId));
    let has_window = variant_bool(elem.GetCachedPropertyValue(UIA_IsWindowPatternAvailablePropertyId));

    let mut patterns = Vec::new();
    if has_invoke {
        patterns.push("invoke");
    }
    if has_value {
        patterns.push("value");
    }
    if has_toggle {
        patterns.push("toggle");
    }
    if has_select {
        patterns.push("select");
    }
    if has_expand {
        patterns.push("expand_collapse");
    }
    if has_scroll {
        patterns.push("scroll");
    }
    if has_window {
        patterns.push("window");
    }

    let editable = has_value
        || matches!(
            ctrl_type,
            UIA_EditControlTypeId | UIA_DocumentControlTypeId | UIA_ComboBoxControlTypeId
        );
    let clickable = has_invoke
        || has_toggle
        || has_select
        || has_expand
        || matches!(
            ctrl_type,
            UIA_ButtonControlTypeId
                | UIA_HyperlinkControlTypeId
                | UIA_CheckBoxControlTypeId
                | UIA_RadioButtonControlTypeId
                | UIA_MenuItemControlTypeId
                | UIA_TabItemControlTypeId
                | UIA_ListItemControlTypeId
                | UIA_TreeItemControlTypeId
                | UIA_SplitButtonControlTypeId
        );
    let scrollable = has_scroll;

    // Prune completely empty structural containers (Pane/Group/Custom with no label, no value, no actions).
    if !is_root
        && name.is_empty()
        && value.is_empty()
        && automation_id.is_empty()
        && !clickable
        && !editable
        && !scrollable
        && !focusable
    {
        return None;
    }

    Some(CachedNodeMeta {
        id: String::new(),
        short_id: String::new(),
        name,
        role,
        class_name,
        automation_id,
        value,
        screen_rect,
        local_rect,
        clickable,
        editable,
        scrollable,
        enabled,
        visible: !offscreen && !local_rect.is_empty(),
        focused,
        patterns,
    })
}

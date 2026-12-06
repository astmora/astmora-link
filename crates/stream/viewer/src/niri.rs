//! `niri` Wayland 合成器下手机串流妙享浮窗适配：首帧浮窗约束、右侧停靠与平铺切换。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const TOP_BAR_LOGICAL_PX: u32 = 28;
pub const DOCK_BAR_LOGICAL_PX: u32 = 44;
pub const PHONE_CHROME_LOGICAL_PX: u32 = TOP_BAR_LOGICAL_PX + DOCK_BAR_LOGICAL_PX;

#[derive(Clone, Copy, Debug)]
pub struct OutputLogical {
    pub width: u32,
    pub height: u32,
    #[allow(dead_code)]
    pub scale: f64,
}

#[derive(Clone)]
pub struct NiriFloatHandle(Arc<NiriInner>);

struct NiriInner {
    sock: Option<PathBuf>,
    window_id: Mutex<Option<u64>>,
    is_floating: AtomicBool,
    unlock_bounds: AtomicBool,
}

impl NiriFloatHandle {
    pub fn detect() -> Self {
        let sock = discover_socket();
        let enabled = sock.is_some();
        Self(Arc::new(NiriInner {
            sock,
            window_id: Mutex::new(None),
            is_floating: AtomicBool::new(enabled),
            unlock_bounds: AtomicBool::new(false),
        }))
    }

    pub fn is_enabled(&self) -> bool {
        self.0.sock.is_some()
    }

    pub fn is_floating(&self) -> bool {
        self.0.is_floating.load(Ordering::Acquire)
    }

    pub fn take_unlock_bounds(&self) -> bool {
        self.0.unlock_bounds.swap(false, Ordering::AcqRel)
    }

    pub fn query_focused_output(&self) -> Option<OutputLogical> {
        let sock = self.0.sock.as_deref()?;
        query_focused_output_on(sock)
    }

    /// 窗口映射后在后台通过 `niri msg` 将手机窗停靠到当前屏幕右侧并随后通知主循环解除固定尺寸锁。
    pub fn spawn_initial_placement(
        &self,
        pid: u32,
        target_logical: (u32, u32),
        proxy: winit::event_loop::EventLoopProxy<()>,
    ) {
        let Some(sock) = self.0.sock.clone() else {
            return;
        };
        let inner = Arc::clone(&self.0);
        let _ = std::thread::Builder::new()
            .name("niri-place".into())
            .spawn(move || {
                let mut found: Option<(u64, Option<u64>, bool)> = None;
                let mut latest_windows: Vec<serde_json::Value> = Vec::new();
                for _ in 0..50 {
                    if let Some(windows) = query_json(&sock, &["--json", "windows"]) {
                        if let Some(list) = windows.as_array() {
                            if let Some(win) = list
                                .iter()
                                .find(|w| w.get("pid").and_then(|v| v.as_u64()) == Some(u64::from(pid)))
                            {
                                if let Some(id) = win.get("id").and_then(|v| v.as_u64()) {
                                    let mapped = is_window_mapped(win);
                                    let is_flt = win
                                        .get("is_floating")
                                        .and_then(|v| v.as_bool())
                                        .unwrap_or(false);
                                    let has_pos = win
                                        .get("layout")
                                        .and_then(|l| l.get("tile_pos_in_workspace_view"))
                                        .is_some_and(|p| p.is_array());
                                    if !mapped || (is_flt && !has_pos) {
                                        std::thread::sleep(Duration::from_millis(20));
                                        continue;
                                    }
                                    let ws_id = win.get("workspace_id").and_then(|v| v.as_u64());
                                    latest_windows = list.clone();
                                    found = Some((id, ws_id, is_flt));
                                    break;
                                }
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }

                let Some((id, mut ws_id, mut is_flt)) = found else {
                    inner.unlock_bounds.store(true, Ordering::Release);
                    let _ = proxy.send_event(());
                    return;
                };
                *inner.window_id.lock().unwrap() = Some(id);

                let id_str = id.to_string();
                if let Some(wss_json) = query_json(&sock, &["--json", "workspaces"]) {
                    if let Some(wss) = wss_json.as_array() {
                        let cur_output = ws_id.and_then(|wid| find_workspace_output(wss, wid));
                        if let Some(pref_out) =
                            resolve_preferred_phone_output(&sock, &latest_windows, wss, id)
                        {
                            if cur_output.as_deref() != Some(pref_out.as_str())
                                && niri_action(
                                    &sock,
                                    &["move-window-to-monitor", "--id", &id_str, &pref_out],
                                )
                            {
                                std::thread::sleep(Duration::from_millis(25));
                                if let Some(windows) = query_json(&sock, &["--json", "windows"]) {
                                    if let Some(list) = windows.as_array() {
                                        if let Some(me) = list.iter().find(|w| {
                                            w.get("id").and_then(|v| v.as_u64()) == Some(id)
                                        }) {
                                            ws_id = me.get("workspace_id").and_then(|v| v.as_u64());
                                            is_flt = me
                                                .get("is_floating")
                                                .and_then(|v| v.as_bool())
                                                .unwrap_or(is_flt);
                                        }
                                        latest_windows = list.clone();
                                    }
                                }
                            }
                        }
                    }
                }

                if !is_flt {
                    is_flt = niri_action(&sock, &["move-window-to-floating", "--id", &id_str]);
                }
                inner.is_floating.store(is_flt, Ordering::Release);

                inner.unlock_bounds.store(true, Ordering::Release);
                let _ = proxy.send_event(());

                let (lw, lh) = target_logical;
                let _ = niri_action(&sock, &["set-window-width", "--id", &id_str, &lw.to_string()]);
                let _ = niri_action(
                    &sock,
                    &["set-window-height", "--id", &id_str, &lh.to_string()],
                );

                // 设置尺寸后再刷新一次同工作区窗口位置，计算无重叠停靠槽位。
                if let Some(windows) = query_json(&sock, &["--json", "windows"]) {
                    if let Some(list) = windows.as_array() {
                        if let Some(me) =
                            list.iter().find(|w| w.get("id").and_then(|v| v.as_u64()) == Some(id))
                        {
                            ws_id = me.get("workspace_id").and_then(|v| v.as_u64()).or(ws_id);
                        }
                        latest_windows = list.clone();
                    }
                }

                if let Some((out_w, out_h)) = resolve_workspace_output_size(&sock, ws_id) {
                    let mut peer_xs = Vec::new();
                    let mut unsettled_older_count = 0u32;
                    for other in &latest_windows {
                        let Some(other_id) = other.get("id").and_then(|v| v.as_u64()) else {
                            continue;
                        };
                        if other_id == id
                            || other.get("workspace_id").and_then(|v| v.as_u64()) != ws_id
                            || other.get("app_id").and_then(|v| v.as_str())
                                != Some("ai.astmora.moralink.phone")
                            || other.get("is_floating").and_then(|v| v.as_bool()) != Some(true)
                        {
                            continue;
                        }
                        if let Some(x) = other
                            .get("layout")
                            .and_then(|l| l.get("tile_pos_in_workspace_view"))
                            .and_then(|p| p.as_array())
                            .and_then(|a| a.first())
                            .and_then(|v| v.as_f64())
                        {
                            peer_xs.push(x);
                        } else if other_id < id {
                            unsettled_older_count = unsettled_older_count.saturating_add(1);
                        }
                    }

                    let slot = choose_dock_slot(
                        (lw, lh),
                        (out_w, out_h),
                        &peer_xs,
                        unsettled_older_count,
                    );
                    let (x, y) = compute_dock_right_xy((lw, lh), (out_w, out_h), slot);
                    let x_str = x.to_string();
                    let y_str = y.to_string();
                    let _ = niri_action(
                        &sock,
                        &[
                            "move-floating-window",
                            "--id",
                            &id_str,
                            "-x",
                            &x_str,
                            "-y",
                            &y_str,
                        ],
                    );
                    // 等待一个合成周期后复核位置与槽位，防止 niri 首帧开窗或并发兄弟窗竞争导致重叠。
                    std::thread::sleep(Duration::from_millis(100));
                    if let Some(windows) = query_json(&sock, &["--json", "windows"]) {
                        if let Some(list) = windows.as_array() {
                            if let Some(win) =
                                list.iter().find(|w| w.get("id").and_then(|v| v.as_u64()) == Some(id))
                            {
                                let ws_now = win.get("workspace_id").and_then(|v| v.as_u64()).or(ws_id);
                                let mut older_peer_xs = Vec::new();
                                for other in list {
                                    let Some(other_id) = other.get("id").and_then(|v| v.as_u64()) else {
                                        continue;
                                    };
                                    if other_id >= id
                                        || other.get("workspace_id").and_then(|v| v.as_u64()) != ws_now
                                        || other.get("app_id").and_then(|v| v.as_str())
                                            != Some("ai.astmora.moralink.phone")
                                        || other.get("is_floating").and_then(|v| v.as_bool())
                                            != Some(true)
                                        || !is_window_mapped(other)
                                    {
                                        continue;
                                    }
                                    if let Some(px) = other
                                        .get("layout")
                                        .and_then(|l| l.get("tile_pos_in_workspace_view"))
                                        .and_then(|p| p.as_array())
                                        .and_then(|a| a.first())
                                        .and_then(|v| v.as_f64())
                                    {
                                        older_peer_xs.push(px);
                                    }
                                }
                                let (expected_x, expected_y) = compute_dock_right_xy(
                                    (lw, lh),
                                    (out_w, out_h),
                                    choose_dock_slot((lw, lh), (out_w, out_h), &older_peer_xs, 0),
                                );
                                let cur_x = win
                                    .get("layout")
                                    .and_then(|l| l.get("tile_pos_in_workspace_view"))
                                    .and_then(|p| p.as_array())
                                    .and_then(|a| a.first())
                                    .and_then(|v| v.as_f64());
                                if expected_x != x
                                    || cur_x.is_none_or(|cx| {
                                        (cx - f64::from(expected_x)).abs() > 12.0
                                    })
                                {
                                    let _ = niri_action(
                                        &sock,
                                        &[
                                            "move-floating-window",
                                            "--id",
                                            &id_str,
                                            "-x",
                                            &expected_x.to_string(),
                                            "-y",
                                            &expected_y.to_string(),
                                        ],
                                    );
                                }
                            }
                        }
                    }
                }
            });
    }

    pub fn resize_floating(&self, video: (u16, u16), chrome_h: u32) -> Option<(u32, u32)> {
        let sock = self.0.sock.as_deref()?;
        if !self.is_floating() {
            return None;
        }
        let id = (*self.0.window_id.lock().unwrap())?;
        let out = query_focused_output_on(sock)?;
        let (lw, lh) = compute_phone_logical_size(video, (out.width, out.height), chrome_h);
        let sock_owned = sock.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("niri-resize".into())
            .spawn(move || {
                let id_str = id.to_string();
                let _ = niri_action(
                    &sock_owned,
                    &["set-window-width", "--id", &id_str, &lw.to_string()],
                );
                let _ = niri_action(
                    &sock_owned,
                    &["set-window-height", "--id", &id_str, &lh.to_string()],
                );
            });
        Some((lw, lh))
    }

    pub fn set_floating_mode(&self, floating: bool, video: (u16, u16), chrome_h: u32) {
        let Some(sock) = self.0.sock.clone() else {
            return;
        };
        let Some(id) = *self.0.window_id.lock().unwrap() else {
            return;
        };
        self.0.is_floating.store(floating, Ordering::Release);
        let _ = std::thread::Builder::new()
            .name("niri-float".into())
            .spawn(move || {
                let id_str = id.to_string();
                if floating {
                    let _ = niri_action(&sock, &["move-window-to-floating", "--id", &id_str]);
                    if let Some(out) = query_focused_output_on(&sock) {
                        let (lw, lh) =
                            compute_phone_logical_size(video, (out.width, out.height), chrome_h);
                        let _ = niri_action(
                            &sock,
                            &["set-window-width", "--id", &id_str, &lw.to_string()],
                        );
                        let _ = niri_action(
                            &sock,
                            &["set-window-height", "--id", &id_str, &lh.to_string()],
                        );
                        let (x, y) = compute_dock_right_xy((lw, lh), (out.width, out.height), 0);
                        let _ = niri_action(
                            &sock,
                            &[
                                "move-floating-window",
                                "--id",
                                &id_str,
                                "-x",
                                &x.to_string(),
                                "-y",
                                &y.to_string(),
                            ],
                        );
                    }
                } else {
                    let _ = niri_action(&sock, &["move-window-to-tiling", "--id", &id_str]);
                }
            });
    }
}

pub fn compute_phone_logical_size(
    video: (u16, u16),
    output: (u32, u32),
    chrome_h: u32,
) -> (u32, u32) {
    let portrait = video.1 > video.0;
    let frac = if portrait { 0.74 } else { 0.56 };
    let target_win_h = ((f64::from(output.1) * frac).round() as u32)
        .min(output.1.saturating_sub(48).max(chrome_h + 240))
        .max(chrome_h + 240);
    let avail_video_h = f64::from(target_win_h.saturating_sub(chrome_h).max(200));
    let max_video_w = if portrait {
        (f64::from(output.0) * 0.45).max(240.0)
    } else {
        (f64::from(output.0) * 0.65).max(320.0)
    };
    let vw = f64::from(video.0.max(1));
    let vh = f64::from(video.1.max(1));
    let scale = (avail_video_h / vh).min(max_video_w / vw);
    let lw = (vw * scale).round().max(240.0) as u32;
    let lh = ((vh * scale).round().max(180.0) as u32).saturating_add(chrome_h);
    (lw, lh)
}

pub fn compute_dock_right_xy(win: (u32, u32), output: (u32, u32), peer_count: u32) -> (u32, u32) {
    let step = win.0.saturating_add(18);
    let offset = win.0.saturating_add(28).saturating_add(peer_count.saturating_mul(step));
    let x = output.0.saturating_sub(offset).max(16);
    let y = output.1.saturating_sub(win.1) / 2;
    (x, y)
}

pub fn choose_dock_slot(
    win: (u32, u32),
    output: (u32, u32),
    peer_xs: &[f64],
    unsettled_older_count: u32,
) -> u32 {
    let min_gap = f64::from(win.0) * 0.55;
    let mut unsettled_to_skip = unsettled_older_count;
    for slot in 0..8u32 {
        let (cand_x, _) = compute_dock_right_xy(win, output, slot);
        if peer_xs
            .iter()
            .any(|&px| (px - f64::from(cand_x)).abs() < min_gap)
        {
            continue;
        }
        if unsettled_to_skip > 0 {
            unsettled_to_skip -= 1;
            continue;
        }
        return slot;
    }
    unsettled_older_count
}

pub fn discover_socket() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("NIRI_SOCKET") {
        let p = PathBuf::from(raw);
        if !p.as_os_str().is_empty() && p.exists() {
            return Some(p);
        }
    }
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let wayland_disp = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let mut fallback: Option<PathBuf> = None;
    let entries = std::fs::read_dir(runtime_dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("niri.") || !name_str.ends_with(".sock") {
            continue;
        }
        let path = entry.path();
        if !wayland_disp.is_empty() && name_str.contains(&wayland_disp) {
            return Some(path);
        }
        if fallback.is_none() {
            fallback = Some(path);
        }
    }
    fallback
}

fn niri_action(sock: &Path, args: &[&str]) -> bool {
    let Ok(out) = Command::new("niri")
        .arg("msg")
        .arg("action")
        .args(args)
        .env("NIRI_SOCKET", sock)
        .output()
    else {
        return false;
    };
    out.status.success()
}

fn query_json(sock: &Path, args: &[&str]) -> Option<serde_json::Value> {
    let out = Command::new("niri")
        .arg("msg")
        .args(args)
        .env("NIRI_SOCKET", sock)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn query_focused_output_on(sock: &Path) -> Option<OutputLogical> {
    let v = query_json(sock, &["--json", "focused-output"])?;
    parse_output_logical(&v)
}

fn parse_output_logical(v: &serde_json::Value) -> Option<OutputLogical> {
    let log = v.get("logical")?;
    let width = u32::try_from(log.get("width")?.as_u64()?).ok()?;
    let height = u32::try_from(log.get("height")?.as_u64()?).ok()?;
    let scale = log.get("scale").and_then(|s| s.as_f64()).unwrap_or(1.0);
    if width == 0 || height == 0 {
        return None;
    }
    Some(OutputLogical {
        width,
        height,
        scale,
    })
}

fn is_window_mapped(win: &serde_json::Value) -> bool {
    let Some(size) = win
        .get("layout")
        .and_then(|l| l.get("window_size"))
        .and_then(|s| s.as_array())
    else {
        return false;
    };
    let w = size.first().and_then(|v| v.as_u64()).unwrap_or(0);
    let h = size.get(1).and_then(|v| v.as_u64()).unwrap_or(0);
    w > 0 && h > 0
}

fn find_workspace_output(workspaces: &[serde_json::Value], ws_id: u64) -> Option<String> {
    workspaces
        .iter()
        .find(|w| w.get("id").and_then(|x| x.as_u64()) == Some(ws_id))
        .and_then(|w| w.get("output"))
        .and_then(|x| x.as_str())
        .map(str::to_string)
}

fn resolve_preferred_phone_output(
    sock: &Path,
    windows: &[serde_json::Value],
    workspaces: &[serde_json::Value],
    self_id: u64,
) -> Option<String> {
    if let Some(anchor) = windows
        .iter()
        .filter_map(|other| {
            let other_id = other.get("id").and_then(|v| v.as_u64())?;
            if other_id == self_id
                || other.get("app_id").and_then(|v| v.as_str()) != Some("ai.astmora.moralink.phone")
                || other.get("is_floating").and_then(|v| v.as_bool()) != Some(true)
                || !is_window_mapped(other)
            {
                return None;
            }
            Some((other_id, other))
        })
        .min_by_key(|(other_id, _)| *other_id)
        .map(|(_, w)| w)
    {
        if let Some(ws_id) = anchor.get("workspace_id").and_then(|v| v.as_u64()) {
            if let Some(out_name) = find_workspace_output(workspaces, ws_id) {
                if !out_name.starts_with("Virtual-") {
                    return Some(out_name);
                }
            }
        }
    }
    let focused = query_json(sock, &["--json", "focused-output"])?;
    let name = focused.get("name").and_then(|v| v.as_str())?;
    if name.starts_with("Virtual-") {
        None
    } else {
        Some(name.to_string())
    }
}

fn resolve_workspace_output_size(sock: &Path, ws_id: Option<u64>) -> Option<(u32, u32)> {
    if let Some(ws_id) = ws_id {
        if let (Some(wss), Some(outs)) = (
            query_json(sock, &["--json", "workspaces"]),
            query_json(sock, &["--json", "outputs"]),
        ) {
            if let Some(out_name) = wss
                .as_array()
                .and_then(|a| find_workspace_output(a, ws_id))
            {
                if let Some(out_val) = outs.get(&out_name) {
                    if let Some(l) = parse_output_logical(out_val) {
                        return Some((l.width, l.height));
                    }
                }
            }
        }
    }
    query_focused_output_on(sock).map(|o| (o.width, o.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_logical_size_keeps_aspect_and_chrome() {
        let (lw, lh) = compute_phone_logical_size((1088, 2400), (2194, 1234), PHONE_CHROME_LOGICAL_PX);
        assert_eq!((lw, lh), (381, 913));

        let (rot_w, rot_h) = compute_phone_logical_size((2400, 1088), (2194, 1234), PHONE_CHROME_LOGICAL_PX);
        assert!(rot_w > rot_h);
        assert_eq!(rot_h, ((f64::from(1234) * 0.56).round() as u32));
    }

    #[test]
    fn right_dock_offsets_multiple_phones() {
        assert_eq!(compute_dock_right_xy((381, 913), (2194, 1234), 0), (1785, 160));
        assert_eq!(compute_dock_right_xy((381, 913), (2194, 1234), 1), (1386, 160));
    }

    #[test]
    fn choose_dock_slot_avoids_occupied_and_orders_concurrent_peers() {
        let win = (378, 913);
        let output = (2194, 1234);
        // 槽位 0 和 1 都已存在浮动窗时应跳过到槽位 2。
        let (x0, _) = compute_dock_right_xy(win, output, 0);
        let (x1, _) = compute_dock_right_xy(win, output, 1);
        assert_eq!(
            choose_dock_slot(win, output, &[f64::from(x0), f64::from(x1)], 0),
            2
        );
        // 槽位 0 已占，且另有一个尚未定位的更早兄弟窗时应让出槽位 1 并选 2。
        assert_eq!(
            choose_dock_slot(win, output, &[f64::from(x0)], 1),
            2
        );
        // 槽位 0 空出（如主窗关闭或位于左侧）时可复用槽位 0。
        assert_eq!(
            choose_dock_slot(win, output, &[f64::from(x1)], 0),
            0
        );
    }
}

//! Linux Wayland 显示输出枚举与分辨率切换（zwlr_output_management_unstable_v1，回退 wl_output）。

use anyhow::{anyhow, Context, Result};
use session::control::VirtualDisplayMode;
use std::collections::HashSet;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

const WATCHDOG_FILE_PREFIX: &str = "moradesk-display-watchdog-";

pub fn runtime_dir() -> PathBuf {
    if let Some(val) = std::env::var_os("XDG_RUNTIME_DIR") {
        if !val.is_empty() {
            return PathBuf::from(val);
        }
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/run/user/{uid}"))
}

pub(crate) fn discover_wayland_socket() -> Option<(PathBuf, String)> {
    let dir = runtime_dir();
    if let Some(disp) = std::env::var_os("WAYLAND_DISPLAY") {
        let name = disp.to_string_lossy().into_owned();
        if !name.is_empty() {
            let p = if Path::new(&name).is_absolute() {
                PathBuf::from(&name)
            } else {
                dir.join(&name)
            };
            if UnixStream::connect(&p).is_ok() {
                return Some((dir, name));
            }
        }
    }
    for i in 0..10 {
        let name = format!("wayland-{i}");
        if UnixStream::connect(dir.join(&name)).is_ok() {
            return Some((dir, name));
        }
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
            .collect();
        names.sort();
        for name in names {
            if UnixStream::connect(dir.join(&name)).is_ok() {
                return Some((dir, name));
            }
        }
    }
    None
}

pub(crate) fn connect_wayland() -> Result<Connection> {
    if let Ok(conn) = Connection::connect_to_env() {
        return Ok(conn);
    }
    if let Some((dir, name)) = discover_wayland_socket() {
        let path = if Path::new(&name).is_absolute() {
            PathBuf::from(&name)
        } else {
            dir.join(&name)
        };
        if let Ok(stream) = UnixStream::connect(&path) {
            if let Ok(conn) = Connection::from_socket(stream) {
                return Ok(conn);
            }
        }
    }
    Err(anyhow!("连接 Wayland 失败（未找到有效的 WAYLAND_DISPLAY 套接字）"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureDisplay {
    pub name: String,
    pub description: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub hz: Option<u32>,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OriginalOutputMode {
    pub output_name: String,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: i32,
    pub scale: f64,
}

#[derive(Clone)]
struct ModeEntry {
    proxy: ZwlrOutputModeV1,
    width: i32,
    height: i32,
    refresh_mhz: i32,
}

struct HeadEntry {
    proxy: ZwlrOutputHeadV1,
    name: String,
    description: String,
    enabled: bool,
    x: i32,
    y: i32,
    scale: f64,
    modes: Vec<ModeEntry>,
    current_mode: Option<wayland_client::backend::ObjectId>,
    finished: bool,
}

struct WlOutputFallback {
    name: String,
    description: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    refresh_mhz: i32,
}

#[derive(Default)]
struct OutputState {
    manager: Option<ZwlrOutputManagerV1>,
    manager_version: u32,
    heads: Vec<HeadEntry>,
    wl_outputs: Vec<(WlOutput, WlOutputFallback)>,
    serial: u32,
    done: bool,
    config_cancelled: bool,
    config_result: Option<Result<(), String>>,
}

impl Dispatch<WlRegistry, ()> for OutputState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "zwlr_output_manager_v1" if state.manager.is_none() => {
                    let bound = version.min(4);
                    state.manager_version = bound;
                    state.manager = Some(registry.bind(name, bound, qh, ()));
                }
                "wl_output" => {
                    let proxy = registry.bind(name, version.min(4), qh, ());
                    state.wl_outputs.push((
                        proxy,
                        WlOutputFallback {
                            name: String::new(),
                            description: String::new(),
                            x: 0,
                            y: 0,
                            width: 0,
                            height: 0,
                            refresh_mhz: 0,
                        },
                    ));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, ()> for OutputState {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, entry)) = state
            .wl_outputs
            .iter_mut()
            .find(|(p, _)| p.id() == proxy.id())
        else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => entry.name = name,
            wl_output::Event::Description { description } => entry.description = description,
            wl_output::Event::Geometry { x, y, .. } => {
                entry.x = x;
                entry.y = y;
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                let is_current = match flags {
                    wayland_client::WEnum::Value(m) => m.contains(wl_output::Mode::Current),
                    wayland_client::WEnum::Unknown(v) => v & 1 != 0,
                };
                if is_current || entry.width == 0 {
                    entry.width = width;
                    entry.height = height;
                    entry.refresh_mhz = refresh;
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for OutputState {
    wayland_client::event_created_child!(OutputState, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);

    fn event(
        state: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                state.heads.push(HeadEntry {
                    proxy: head,
                    name: String::new(),
                    description: String::new(),
                    enabled: false,
                    x: 0,
                    y: 0,
                    scale: 1.0,
                    modes: Vec::new(),
                    current_mode: None,
                    finished: false,
                });
            }
            zwlr_output_manager_v1::Event::Done { serial } => {
                state.serial = serial;
                state.done = true;
            }
            zwlr_output_manager_v1::Event::Finished => {
                state.manager = None;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputHeadV1, ()> for OutputState {
    wayland_client::event_created_child!(OutputState, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);

    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(head) = state.heads.iter_mut().find(|h| h.proxy.id() == proxy.id()) else {
            return;
        };
        match event {
            zwlr_output_head_v1::Event::Name { name } => head.name = name,
            zwlr_output_head_v1::Event::Description { description } => {
                head.description = description;
            }
            zwlr_output_head_v1::Event::Enabled { enabled } => head.enabled = enabled != 0,
            zwlr_output_head_v1::Event::Position { x, y } => {
                head.x = x;
                head.y = y;
            }
            zwlr_output_head_v1::Event::Scale { scale } => {
                if scale > 0.05 {
                    head.scale = scale;
                }
            }
            zwlr_output_head_v1::Event::Mode { mode } => {
                head.modes.push(ModeEntry {
                    proxy: mode,
                    width: 0,
                    height: 0,
                    refresh_mhz: 0,
                });
            }
            zwlr_output_head_v1::Event::CurrentMode { mode } => {
                head.current_mode = Some(mode.id());
            }
            zwlr_output_head_v1::Event::Finished => {
                head.finished = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputModeV1, ()> for OutputState {
    fn event(
        state: &mut Self,
        proxy: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        for head in &mut state.heads {
            if let Some(mode) = head.modes.iter_mut().find(|m| m.proxy.id() == proxy.id()) {
                match event {
                    zwlr_output_mode_v1::Event::Size { width, height } => {
                        mode.width = width;
                        mode.height = height;
                    }
                    zwlr_output_mode_v1::Event::Refresh { refresh } => {
                        mode.refresh_mhz = refresh;
                    }
                    _ => {}
                }
                return;
            }
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for OutputState {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_configuration_v1::Event::Succeeded => {
                state.config_result = Some(Ok(()));
            }
            zwlr_output_configuration_v1::Event::Failed => {
                state.config_cancelled = false;
                state.config_result = Some(Err("合成器拒绝输出配置".into()));
            }
            zwlr_output_configuration_v1::Event::Cancelled => {
                state.config_cancelled = true;
                state.config_result = Some(Err("输出配置已取消（拓扑变化）".into()));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ()> for OutputState {
    fn event(
        _: &mut Self,
        _: &ZwlrOutputConfigurationHeadV1,
        _: wayland_protocols_wlr::output_management::v1::client::zwlr_output_configuration_head_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn connect_outputs() -> Result<(
    Connection,
    wayland_client::EventQueue<OutputState>,
    QueueHandle<OutputState>,
    OutputState,
)> {
    let conn = connect_wayland()?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut state = OutputState::default();
    queue
        .roundtrip(&mut state)
        .context("枚举 Wayland 全局对象")?;
    queue.roundtrip(&mut state).context("接收显示输出属性")?;
    if state.manager.is_some() && !state.done {
        queue
            .roundtrip(&mut state)
            .context("等待输出管理完成事件")?;
    }
    Ok((conn, queue, qh, state))
}

fn mark_primary(displays: &mut [CaptureDisplay]) {
    if displays.is_empty() {
        return;
    }
    if let Some(idx) = displays.iter().position(|d| d.x == 0 && d.y == 0) {
        displays[idx].primary = true;
    } else {
        displays[0].primary = true;
    }
}

fn head_to_display(head: &HeadEntry) -> Option<CaptureDisplay> {
    if head.finished || !head.enabled {
        return None;
    }
    let current = head
        .current_mode
        .as_ref()
        .and_then(|id| head.modes.iter().find(|m| m.proxy.id() == *id))?;
    if current.width <= 0 || current.height <= 0 {
        return None;
    }
    Some(CaptureDisplay {
        name: head.name.clone(),
        description: head.description.clone(),
        x: head.x,
        y: head.y,
        width: current.width as u32,
        height: current.height as u32,
        hz: (current.refresh_mhz > 0).then_some((current.refresh_mhz as u32 + 500) / 1000),
        primary: false,
    })
}

pub fn capture_displays() -> Result<Vec<CaptureDisplay>> {
    let mut displays = match connect_outputs() {
        Ok((_conn, _queue, _qh, state)) => {
            let list = if state.manager.is_some() {
                state
                    .heads
                    .iter()
                    .filter_map(head_to_display)
                    .collect::<Vec<_>>()
            } else {
                state
                    .wl_outputs
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (_, info))| {
                        if info.width <= 0 || info.height <= 0 {
                            return None;
                        }
                        let name = if info.name.is_empty() {
                            format!("output-{idx}")
                        } else {
                            info.name.clone()
                        };
                        Some(CaptureDisplay {
                            name,
                            description: info.description.clone(),
                            x: info.x,
                            y: info.y,
                            width: info.width as u32,
                            height: info.height as u32,
                            hz: (info.refresh_mhz > 0)
                                .then_some((info.refresh_mhz as u32 + 500) / 1000),
                            primary: false,
                        })
                    })
                    .collect::<Vec<_>>()
            };
            if let Some(manager) = state.manager {
                manager.stop();
            }
            list
        }
        Err(e) => {
            eprintln!("[display] Wayland 显示枚举不可用（{e:#}），尝试 DRM/KMS 回退");
            Vec::new()
        }
    };
    if displays.is_empty() {
        let drm = crate::drm_kms::list_drm_displays();
        if !drm.is_empty() {
            displays = drm;
        }
    }
    mark_primary(&mut displays);
    Ok(displays)
}

/// Pure mode selector shared across tests and live resolution switching.
pub(crate) fn select_best_mode(
    modes: &[(i32, i32, i32)],
    target_w: u16,
    target_h: u16,
    preferred_mhz: Option<i32>,
) -> Option<usize> {
    let tw = i32::from((target_w & !1).max(64));
    let th = i32::from((target_h & !1).max(64));
    modes
        .iter()
        .enumerate()
        .filter(|(_, (w, h, _))| *w >= 64 && *h >= 64 && w % 2 == 0 && h % 2 == 0)
        .min_by_key(|(_, (w, h, mhz))| {
            let dist = (*w - tw).abs() + (*h - th).abs();
            let refresh_penalty = match preferred_mhz {
                Some(pref) if (*mhz - pref).abs() <= 150 => 0,
                _ => 1,
            };
            (dist, refresh_penalty, std::cmp::Reverse(*mhz))
        })
        .map(|(idx, _)| idx)
}

fn select_target_head<'a>(
    heads: &'a [HeadEntry],
    output_name: Option<&str>,
) -> Result<&'a HeadEntry> {
    let enabled: Vec<&HeadEntry> = heads
        .iter()
        .filter(|h| !h.finished && h.enabled && h.current_mode.is_some())
        .collect();
    if let Some(name) = output_name {
        return enabled
            .into_iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| anyhow!("未找到活动 Wayland 输出 {name:?}"));
    }
    enabled
        .iter()
        .copied()
        .find(|h| h.x == 0 && h.y == 0)
        .or_else(|| {
            enabled.into_iter().max_by_key(|h| {
                h.current_mode
                    .as_ref()
                    .and_then(|id| h.modes.iter().find(|m| m.proxy.id() == *id))
                    .map_or(0i64, |m| i64::from(m.width) * i64::from(m.height))
            })
        })
        .ok_or_else(|| anyhow!("当前没有活动的 Wayland 输出"))
}

pub fn set_display_resolution(
    output_name: Option<&str>,
    target_w: u16,
    target_h: u16,
) -> Result<(CaptureDisplay, OriginalOutputMode)> {
    set_display_resolution_and_scale(output_name, target_w, target_h, None)
}

pub fn set_display_resolution_and_scale(
    output_name: Option<&str>,
    target_w: u16,
    target_h: u16,
    scale_percent: Option<u16>,
) -> Result<(CaptureDisplay, OriginalOutputMode)> {
    let req_scale = scale_percent.map(|p| f64::from(p.clamp(100, 350)) / 100.0);
    let mut orig_saved: Option<OriginalOutputMode> = None;

    for attempt in 0..4 {
        let (_conn, mut queue, qh, mut state) = connect_outputs()?;
        let Some(manager) = state.manager.clone() else {
            anyhow::bail!("当前 Wayland 合成器不支持 zwlr_output_manager_v1，无法动态调整分辨率");
        };
        let (target_id, target_name, orig, chosen_idx, target_scale) = {
            let head = select_target_head(&state.heads, output_name)?;
            let current = head
                .current_mode
                .as_ref()
                .and_then(|id| head.modes.iter().find(|m| m.proxy.id() == *id))
                .ok_or_else(|| anyhow!("输出 {} 缺少当前模式", head.name))?;
            let orig = OriginalOutputMode {
                output_name: head.name.clone(),
                width: current.width,
                height: current.height,
                refresh_mhz: current.refresh_mhz,
                scale: head.scale,
            };
            let raw_modes: Vec<(i32, i32, i32)> = head
                .modes
                .iter()
                .map(|m| (m.width, m.height, m.refresh_mhz))
                .collect();
            let chosen_idx = select_best_mode(
                &raw_modes,
                target_w,
                target_h,
                (current.refresh_mhz > 0).then_some(current.refresh_mhz),
            )
            .ok_or_else(|| anyhow!("输出 {} 没有可用显示模式", head.name))?;
            let target_scale = if state.manager_version >= 2 {
                req_scale.unwrap_or(head.scale)
            } else {
                head.scale
            };
            (head.proxy.id(), head.name.clone(), orig, chosen_idx, target_scale)
        };
        if orig_saved.is_none() {
            orig_saved = Some(orig.clone());
        }
        let chosen_mode = state
            .heads
            .iter()
            .find(|h| h.proxy.id() == target_id)
            .unwrap()
            .modes[chosen_idx]
            .clone();
        let mode_same = chosen_mode.width == orig.width
            && chosen_mode.height == orig.height
            && chosen_mode.refresh_mhz == orig.refresh_mhz;
        let scale_same = (target_scale - orig.scale).abs() < 0.01;
        if mode_same && scale_same {
            let mut display = CaptureDisplay {
                name: target_name,
                description: String::new(),
                x: 0,
                y: 0,
                width: chosen_mode.width as u32,
                height: chosen_mode.height as u32,
                hz: (chosen_mode.refresh_mhz > 0)
                    .then_some((chosen_mode.refresh_mhz as u32 + 500) / 1000),
                primary: true,
            };
            if let Some(h) = state.heads.iter().find(|h| h.proxy.id() == target_id) {
                if let Some(d) = head_to_display(h) {
                    display = d;
                }
            }
            manager.stop();
            return Ok((display, orig_saved.unwrap_or(orig)));
        }

        let cfg = manager.create_configuration(state.serial, &qh, ());
        for head in &state.heads {
            if head.finished {
                continue;
            }
            if !head.enabled {
                cfg.disable_head(&head.proxy);
                continue;
            }
            let chead = cfg.enable_head(&head.proxy, &qh, ());
            if head.proxy.id() == target_id {
                chead.set_mode(&chosen_mode.proxy);
                if state.manager_version >= 2 {
                    chead.set_scale(target_scale);
                }
            } else {
                if let Some(cur_id) = &head.current_mode {
                    if let Some(cur_mode) = head.modes.iter().find(|m| m.proxy.id() == *cur_id) {
                        chead.set_mode(&cur_mode.proxy);
                    }
                }
                if state.manager_version >= 2 {
                    chead.set_scale(head.scale);
                }
            }
            chead.set_position(head.x, head.y);
        }
        cfg.apply();
        while state.config_result.is_none() {
            queue
                .blocking_dispatch(&mut state)
                .context("等待输出模式应用结果")?;
        }
        cfg.destroy();
        manager.stop();
        match state.config_result.take() {
            Some(Ok(())) => {
                let saved = orig_saved.unwrap_or(orig);
                let display = capture_displays()?
                    .into_iter()
                    .find(|d| d.name.eq_ignore_ascii_case(&saved.output_name))
                    .unwrap_or(CaptureDisplay {
                        name: saved.output_name.clone(),
                        description: String::new(),
                        x: 0,
                        y: 0,
                        width: chosen_mode.width as u32,
                        height: chosen_mode.height as u32,
                        hz: (chosen_mode.refresh_mhz > 0)
                            .then_some((chosen_mode.refresh_mhz as u32 + 500) / 1000),
                        primary: true,
                    });
                return Ok((display, saved));
            }
            Some(Err(_)) if state.config_cancelled && attempt < 3 => {
                std::thread::sleep(Duration::from_millis(60));
                continue;
            }
            Some(Err(msg)) => anyhow::bail!("{msg}"),
            None => anyhow::bail!("Wayland 输出配置未返回结果"),
        }
    }
    anyhow::bail!("调整 Wayland 输出分辨率多次被拓扑变更取消")
}

pub fn restore_display_resolution(orig: &OriginalOutputMode) -> Result<()> {
    for attempt in 0..4 {
        let (_conn, mut queue, qh, mut state) = connect_outputs()?;
        let Some(manager) = state.manager.clone() else {
            return Ok(());
        };
        let Some(target) = state
            .heads
            .iter()
            .find(|h| !h.finished && h.enabled && h.name.eq_ignore_ascii_case(&orig.output_name))
        else {
            manager.stop();
            return Ok(());
        };
        let target_id = target.proxy.id();
        let raw_modes: Vec<(i32, i32, i32)> = target
            .modes
            .iter()
            .map(|m| (m.width, m.height, m.refresh_mhz))
            .collect();
        let Some(idx) = select_best_mode(
            &raw_modes,
            orig.width.max(64) as u16,
            orig.height.max(64) as u16,
            (orig.refresh_mhz > 0).then_some(orig.refresh_mhz),
        ) else {
            manager.stop();
            return Ok(());
        };
        let chosen_mode = target.modes[idx].clone();
        let mode_same = target
            .current_mode
            .as_ref()
            .is_some_and(|cur| *cur == chosen_mode.proxy.id());
        let scale_same = state.manager_version < 2 || (target.scale - orig.scale).abs() < 0.01;
        if mode_same && scale_same {
            manager.stop();
            return Ok(());
        }
        let cfg = manager.create_configuration(state.serial, &qh, ());
        for head in &state.heads {
            if head.finished {
                continue;
            }
            if !head.enabled {
                cfg.disable_head(&head.proxy);
                continue;
            }
            let chead = cfg.enable_head(&head.proxy, &qh, ());
            if head.proxy.id() == target_id {
                chead.set_mode(&chosen_mode.proxy);
                if state.manager_version >= 2 {
                    chead.set_scale(orig.scale.max(0.25));
                }
            } else {
                if let Some(cur_id) = &head.current_mode {
                    if let Some(cur_mode) = head.modes.iter().find(|m| m.proxy.id() == *cur_id) {
                        chead.set_mode(&cur_mode.proxy);
                    }
                }
                if state.manager_version >= 2 {
                    chead.set_scale(head.scale);
                }
            }
            chead.set_position(head.x, head.y);
        }
        cfg.apply();
        while state.config_result.is_none() {
            queue
                .blocking_dispatch(&mut state)
                .context("等待输出模式恢复结果")?;
        }
        cfg.destroy();
        manager.stop();
        match state.config_result.take() {
            Some(Ok(())) => return Ok(()),
            Some(Err(_)) if state.config_cancelled && attempt < 3 => {
                std::thread::sleep(Duration::from_millis(60));
                continue;
            }
            Some(Err(msg)) => anyhow::bail!("{msg}"),
            None => return Ok(()),
        }
    }
    Ok(())
}

fn is_virtual_output_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("virtual-") || lower.starts_with("headless-")
}

/// 生成标准 VESA EDID 1.4（128 字节），首选 `1920x1080@60Hz` 并附带 `2560x1440@60Hz` 与常用 16:9/16:10 时序。
pub(crate) fn build_virtual_edid_128(serial_idx: u32) -> [u8; 128] {
    let mut e = [0u8; 128];
    // Header
    e[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
    // Manufacturer "MRD", Product 0x0001, Serial
    e[8..12].copy_from_slice(&[0x36, 0x44, 0x01, 0x00]);
    e[12..16].copy_from_slice(&(0x4D52_0000u32.wrapping_add(serial_idx)).to_le_bytes());
    e[16] = 1; // Week 1
    e[17] = 36; // Year 2026 (1990 + 36)
    e[18] = 1; // EDID version 1
    e[19] = 4; // EDID revision 4
    e[20] = 0xA5; // Digital, 8-bit, DisplayPort
    e[21] = 60; // 60 cm
    e[22] = 34; // 34 cm
    e[23] = 120; // Gamma 2.2
    e[24] = 0x0A; // RGB 4:4:4, preferred timing mode in DTD1
    e[25..35].copy_from_slice(&[0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54]);
    // Established timings: 640x480@60, 800x600@60, 1024x768@60
    e[35..38].copy_from_slice(&[0x21, 0x08, 0x00]);
    // Standard timings: 1920x1080@60, 1600x900@60, 1280x720@60, 1920x1200@60
    e[38..54].copy_from_slice(&[
        0xD1, 0xC0, 0xA9, 0xC0, 0x81, 0xC0, 0xD1, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01,
    ]);
    // DTD 1: 1920x1080@60Hz (148.50 MHz, htotal=2200, vtotal=1125)
    e[54..72].copy_from_slice(&[
        0x02, 0x3A, 0x80, 0x18, 0x71, 0x38, 0x2D, 0x40, 0x58, 0x2C, 0x45, 0x00, 0x56, 0x50, 0x21,
        0x00, 0x00, 0x1E,
    ]);
    // DTD 2: 2560x1440@60Hz CVT-RB (241.50 MHz, htotal=2720, vtotal=1481)
    e[72..90].copy_from_slice(&[
        0x56, 0x5E, 0x00, 0xA0, 0xA0, 0xA0, 0x29, 0x50, 0x30, 0x20, 0x35, 0x00, 0x56, 0x50, 0x21,
        0x00, 0x00, 0x1A,
    ]);
    // Descriptor 3: Monitor Name "MoraDesk VDD\n"
    e[90..108].copy_from_slice(&[
        0x00, 0x00, 0x00, 0xFC, 0x00, b'M', b'o', b'r', b'a', b'D', b'e', b's', b'k', b' ', b'V',
        b'D', b'D', b'\n',
    ]);
    // Descriptor 4: Display Range Limits (48-120Hz, 30-180kHz, 300MHz)
    e[108..126].copy_from_slice(&[
        0x00, 0x00, 0x00, 0xFD, 0x00, 48, 120, 30, 180, 30, 0x00, 0x0A, 0x20, 0x20, 0x20, 0x20,
        0x20, 0x20,
    ]);
    e[126] = 0;
    let sum: u8 = e[..127].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    e[127] = 0u8.wrapping_sub(sum);
    e
}

fn run_cmd_bounded(
    prog: &str,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动命令 {prog} 失败"))?;
    if let Some(bytes) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes).context("写入命令标准输入失败")?;
        }
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child.wait_with_output()?;
                if out.status.success() {
                    return Ok(out.stdout);
                }
                let err_txt = String::from_utf8_lossy(&out.stderr);
                anyhow::bail!(
                    "{prog} {:?} 返回 {:?}: {}",
                    args,
                    out.status.code(),
                    err_txt.trim()
                );
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                anyhow::bail!("{prog} {:?} 执行超时", args);
            }
        }
    }
}

fn write_privileged_bytes(path: &Path, data: &[u8]) -> Result<()> {
    match std::fs::write(path, data) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let p_str = path.to_string_lossy();
            run_cmd_bounded("sudo", &["-n", "tee", p_str.as_ref()], Some(data), Duration::from_secs(3))
                .map(|_| ())
                .with_context(|| format!("写入系统显示接口 {} 需要 root/sudo 免密权限", p_str))
        }
        Err(e) => Err(e).with_context(|| format!("写入 {} 失败", path.display())),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CreatedOutput {
    Hyprland {
        name: String,
    },
    Sway {
        name: String,
    },
    Drm {
        head_name: String,
        card_conn: String,
        sysfs_status: PathBuf,
        edid_override: Option<PathBuf>,
        trigger_hotplug: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DrmCandidate {
    card_num: String,
    card_conn: String,
    head_name: String,
    has_render: bool,
    status_path: PathBuf,
}

fn parse_drm_connector_entry(entry_name: &str) -> Option<(String, String)> {
    let (card_part, conn_name) = entry_name.split_once('-')?;
    let card_num = card_part.strip_prefix("card")?;
    if card_num.is_empty() || !card_num.bytes().all(|b| b.is_ascii_digit()) || conn_name.is_empty()
    {
        return None;
    }
    Some((card_num.to_string(), conn_name.to_string()))
}

fn drm_connector_sort_key(cand: &DrmCandidate, preferred_heads: &HashSet<String>) -> (u8, u8, u8, std::cmp::Reverse<u32>, String) {
    let lower = cand.head_name.to_ascii_lowercase();
    let card_match = u8::from(!preferred_heads.contains(&cand.card_num));
    let render_prio = u8::from(!cand.has_render);
    let kind_prio = if lower.starts_with("dp-") {
        0
    } else if lower.starts_with("hdmi-") {
        1
    } else {
        2
    };
    let tail_num = cand
        .head_name
        .rsplit('-')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (
        card_match,
        render_prio,
        kind_prio,
        std::cmp::Reverse(tail_num),
        cand.card_conn.clone(),
    )
}

fn sort_drm_candidates(candidates: &mut [DrmCandidate], preferred_cards: &HashSet<String>) {
    candidates.sort_by_cached_key(|c| drm_connector_sort_key(c, preferred_cards));
}

fn is_suitable_virtual_drm_connector(head_name: &str) -> bool {
    let lower = head_name.to_ascii_lowercase();
    !lower.starts_with("writeback-")
        && !lower.starts_with("edp-")
        && !lower.starts_with("lvds-")
        && !lower.starts_with("dsi-")
        && !lower.starts_with("virtual-")
}

fn collect_drm_candidates(drm_root: &Path, active_names: &[String]) -> Vec<DrmCandidate> {
    let Ok(entries) = std::fs::read_dir(drm_root) else {
        return Vec::new();
    };
    let mut preferred_cards = HashSet::new();
    let mut raw = Vec::new();
    for entry in entries.flatten() {
        let Ok(entry_name) = entry.file_name().into_string() else {
            continue;
        };
        let Some((card_num, head_name)) = parse_drm_connector_entry(&entry_name) else {
            continue;
        };
        if !is_suitable_virtual_drm_connector(&head_name) {
            continue;
        }
        let status_path = entry.path().join("status");
        let Ok(status) = std::fs::read_to_string(&status_path) else {
            continue;
        };
        let st = status.trim().to_ascii_lowercase();
        if st == "connected" || active_names.iter().any(|a| a.eq_ignore_ascii_case(&head_name)) {
            preferred_cards.insert(card_num.clone());
        }
        if st != "disconnected" {
            continue;
        }
        let card_drm_dir = drm_root.join(format!("card{card_num}")).join("device").join("drm");
        let has_render = std::fs::read_dir(&card_drm_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|de| {
                de.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with("renderD"))
            });
        raw.push(DrmCandidate {
            card_num,
            card_conn: entry_name,
            head_name,
            has_render,
            status_path,
        });
    }
    sort_drm_candidates(&mut raw, &preferred_cards);
    raw
}

fn current_head_names() -> Vec<String> {
    let Ok((_conn, _queue, _qh, state)) = connect_outputs() else {
        return Vec::new();
    };
    if !state.heads.is_empty() {
        state
            .heads
            .iter()
            .filter(|h| !h.finished && !h.name.is_empty())
            .map(|h| h.name.clone())
            .collect()
    } else {
        state
            .wl_outputs
            .iter()
            .filter_map(|(_, o)| (!o.name.is_empty()).then(|| o.name.clone()))
            .collect()
    }
}

fn head_ready_with_modes(name: &str) -> bool {
    let Ok((_conn, _queue, _qh, state)) = connect_outputs() else {
        return false;
    };
    if let Some(h) = state
        .heads
        .iter()
        .find(|h| !h.finished && h.name.eq_ignore_ascii_case(name))
    {
        return !h.modes.is_empty();
    }
    state
        .wl_outputs
        .iter()
        .any(|(_, o)| o.name.eq_ignore_ascii_case(name) && o.width > 0)
}

fn wait_for_new_head_by_diff(before: &[String], timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for cur in current_head_names() {
            if !before.iter().any(|b| b.eq_ignore_ascii_case(&cur)) && head_ready_with_modes(&cur)
            {
                return Some(cur);
            }
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    None
}

fn destroy_created_virtual_outputs(created: &[CreatedOutput]) {
    for item in created.iter().rev() {
        match item {
            CreatedOutput::Hyprland { name } => {
                let _ = run_cmd_bounded(
                    "hyprctl",
                    &["output", "remove", name],
                    None,
                    Duration::from_secs(2),
                );
            }
            CreatedOutput::Sway { name } => {
                let cmd = format!("output {name} unplug");
                let _ = run_cmd_bounded("swaymsg", &[&cmd], None, Duration::from_secs(2));
            }
            CreatedOutput::Drm {
                head_name: _,
                card_conn: _,
                sysfs_status,
                edid_override,
                trigger_hotplug,
            } => {
                if let Some(edid_path) = edid_override {
                    let _ = write_privileged_bytes(edid_path, b"reset");
                }
                let _ = write_privileged_bytes(sysfs_status, b"detect\n");
                if let Some(trig) = trigger_hotplug {
                    let _ = write_privileged_bytes(trig, b"1\n");
                }
            }
        }
    }
    if !created.is_empty() {
        let drm_heads: Vec<&str> = created
            .iter()
            .filter_map(|c| match c {
                CreatedOutput::Drm { head_name, .. } => Some(head_name.as_str()),
                _ => None,
            })
            .collect();
        if !drm_heads.is_empty() {
            let deadline = Instant::now() + Duration::from_millis(2000);
            while Instant::now() < deadline {
                let cur = current_head_names();
                if drm_heads
                    .iter()
                    .all(|h| !cur.iter().any(|c| c.eq_ignore_ascii_case(h)))
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
        }
    }
}

#[derive(Clone, Debug)]
struct SavedHeadLayout {
    name: String,
    enabled: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    refresh_mhz: i32,
    scale: f64,
}

fn write_watchdog_flag(
    flag_path: &Path,
    wayland: Option<&(PathBuf, String)>,
    exclusive: bool,
    originals: &[SavedHeadLayout],
    created: &[CreatedOutput],
) {
    let mut body = String::new();
    body.push_str(&format!("exclusive={}\n", u8::from(exclusive)));
    if let Some((dir, disp)) = wayland {
        body.push_str(&format!("wayland={}\t{}\n", dir.display(), disp));
    }
    for h in originals {
        body.push_str(&format!(
            "head={}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.4}\n",
            h.name.replace('\t', "_"),
            u8::from(h.enabled),
            h.x,
            h.y,
            h.width,
            h.height,
            h.refresh_mhz,
            h.scale
        ));
    }
    for c in created {
        match c {
            CreatedOutput::Hyprland { name } => body.push_str(&format!("hypr={name}\n")),
            CreatedOutput::Sway { name } => body.push_str(&format!("sway={name}\n")),
            CreatedOutput::Drm {
                head_name,
                card_conn,
                sysfs_status,
                edid_override,
                trigger_hotplug,
            } => {
                let ed = edid_override
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let trig = trigger_hotplug
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                body.push_str(&format!(
                    "drm={head_name}\t{card_conn}\t{}\t{ed}\t{trig}\n",
                    sysfs_status.display()
                ));
            }
        }
    }
    let _ = std::fs::write(flag_path, body);
}

#[derive(Default)]
struct WatchdogFlag {
    exclusive: bool,
    wayland: Option<(PathBuf, String)>,
    originals: Vec<SavedHeadLayout>,
    created: Vec<CreatedOutput>,
}

fn parse_watchdog_flag(path: &Path) -> WatchdogFlag {
    let mut out = WatchdogFlag::default();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return out;
    };
    for line in raw.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "exclusive" => out.exclusive = v.trim() == "1",
            "wayland" => {
                let mut parts = v.split('\t');
                if let (Some(dir), Some(disp)) = (parts.next(), parts.next()) {
                    if !dir.is_empty() && !disp.is_empty() {
                        out.wayland = Some((PathBuf::from(dir), disp.to_string()));
                    }
                }
            }
            "head" => {
                let parts: Vec<&str> = v.split('\t').collect();
                if parts.len() >= 8 {
                    if let (Ok(x), Ok(y), Ok(w), Ok(h), Ok(mhz), Ok(scale)) = (
                        parts[2].parse::<i32>(),
                        parts[3].parse::<i32>(),
                        parts[4].parse::<i32>(),
                        parts[5].parse::<i32>(),
                        parts[6].parse::<i32>(),
                        parts[7].parse::<f64>(),
                    ) {
                        out.originals.push(SavedHeadLayout {
                            name: parts[0].to_string(),
                            enabled: parts[1] == "1",
                            x,
                            y,
                            width: w,
                            height: h,
                            refresh_mhz: mhz,
                            scale: if scale > 0.05 { scale } else { 1.0 },
                        });
                    }
                }
            }
            "hypr" if !v.trim().is_empty() => out.created.push(CreatedOutput::Hyprland {
                name: v.trim().to_string(),
            }),
            "sway" if !v.trim().is_empty() => out.created.push(CreatedOutput::Sway {
                name: v.trim().to_string(),
            }),
            "drm" => {
                let parts: Vec<&str> = v.split('\t').collect();
                if parts.len() >= 3 {
                    let edid_override = parts
                        .get(3)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from);
                    let trigger_hotplug = parts
                        .get(4)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from);
                    out.created.push(CreatedOutput::Drm {
                        head_name: parts[0].to_string(),
                        card_conn: parts[1].to_string(),
                        sysfs_status: PathBuf::from(parts[2]),
                        edid_override,
                        trigger_hotplug,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

fn restore_topology_and_destroy(
    originals: &[SavedHeadLayout],
    created: &[CreatedOutput],
) {
    let created_names: Vec<&str> = created
        .iter()
        .map(|c| match c {
            CreatedOutput::Hyprland { name }
            | CreatedOutput::Sway { name }
            | CreatedOutput::Drm { head_name: name, .. } => name.as_str(),
        })
        .collect();
    let has_physical_enabled = originals.iter().any(|o| {
        o.enabled
            && !created_names
                .iter()
                .any(|cn| cn.eq_ignore_ascii_case(&o.name))
    });
    if has_physical_enabled {
        if let Err(e) = restore_head_layouts(originals) {
            eprintln!("[virtual-display] 恢复 Wayland 物理输出失败: {e:#}");
        }
    }
    destroy_created_virtual_outputs(created);
    if has_physical_enabled {
        let _ = restore_head_layouts(originals);
    } else if !originals.is_empty() {
        let _ = restore_head_layouts(originals);
    }
}

fn spawn_display_watchdog(
    wayland: Option<&(PathBuf, String)>,
    exclusive: bool,
    originals: &[SavedHeadLayout],
) -> Option<(PathBuf, Child)> {
    let exe = std::env::current_exe().ok()?;
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let flag_path = std::env::temp_dir().join(format!("{WATCHDOG_FILE_PREFIX}{pid}-{ts}.flag"));
    write_watchdog_flag(&flag_path, wayland, exclusive, originals, &[]);
    if !flag_path.exists() {
        return None;
    }
    let mut cmd = Command::new(exe);
    cmd.arg("--internal-display-watchdog")
        .arg(pid.to_string())
        .arg(&flag_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if let Some((dir, disp)) = wayland {
        cmd.env("XDG_RUNTIME_DIR", dir).env("WAYLAND_DISPLAY", disp);
    }
    match cmd.spawn() {
        Ok(child) => Some((flag_path, child)),
        Err(_) => {
            let _ = std::fs::remove_file(&flag_path);
            None
        }
    }
}

fn restore_from_watchdog_flag(flag_path: &Path) {
    let cfg = parse_watchdog_flag(flag_path);
    if let Some((ref dir, ref disp)) = cfg.wayland {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            std::env::set_var("XDG_RUNTIME_DIR", dir);
            std::env::set_var("WAYLAND_DISPLAY", disp);
        }
    }
    let _ = cfg.exclusive;
    restore_topology_and_destroy(&cfg.originals, &cfg.created);
    let _ = std::fs::remove_file(flag_path);
}

fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// 隐藏守护子进程入口：等待父进程退出，若父进程未正常清理标记文件则立即恢复原显示拓扑并移除虚拟输出。
pub fn run_display_watchdog(parent_pid: u32, flag_path: &Path) -> Result<()> {
    while pid_is_alive(parent_pid) && flag_path.exists() {
        std::thread::sleep(Duration::from_millis(100));
    }
    if flag_path.exists() {
        restore_from_watchdog_flag(flag_path);
    }
    Ok(())
}

/// 启动被控服务时自检清理上次异常退出遗留的显示守护标记。
pub fn recover_stale_display_watchdogs() {
    let dir = std::env::temp_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(WATCHDOG_FILE_PREFIX) || !name_str.ends_with(".flag") {
            continue;
        }
        let rest = &name_str[WATCHDOG_FILE_PREFIX.len()..name_str.len() - 5];
        let Some(pid) = rest.split('-').next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if !pid_is_alive(pid) {
            eprintln!(
                "[display-watchdog] 检测到残留守护标记 {:?}，执行恢复",
                entry.path()
            );
            restore_from_watchdog_flag(&entry.path());
        }
    }
}

pub struct VirtualTopologyGuard {
    originals: Vec<SavedHeadLayout>,
    created: Vec<CreatedOutput>,
    watchdog_flag: Option<PathBuf>,
    watchdog_child: Option<Child>,
    restored: bool,
}

impl VirtualTopologyGuard {
    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        restore_topology_and_destroy(&self.originals, &self.created);
        if let Some(ref flag) = self.watchdog_flag {
            let _ = std::fs::remove_file(flag);
        }
        if let Some(mut child) = self.watchdog_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for VirtualTopologyGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

#[derive(Default)]
pub struct VirtualDisplaySession {
    pub assigned_displays: Vec<String>,
    pub created_virtual_displays: Vec<String>,
    pub guard: Option<VirtualTopologyGuard>,
}

fn restore_head_layouts(originals: &[SavedHeadLayout]) -> Result<()> {
    if originals.is_empty() {
        return Ok(());
    }
    for attempt in 0..4 {
        let (_conn, mut queue, qh, mut state) = connect_outputs()?;
        let Some(manager) = state.manager.clone() else {
            return Ok(());
        };
        let cfg = manager.create_configuration(state.serial, &qh, ());
        for head in &state.heads {
            if head.finished {
                continue;
            }
            let Some(orig) = originals
                .iter()
                .find(|o| o.name.eq_ignore_ascii_case(&head.name))
            else {
                if head.enabled {
                    let chead = cfg.enable_head(&head.proxy, &qh, ());
                    if let Some(cur_id) = &head.current_mode {
                        if let Some(m) = head.modes.iter().find(|m| m.proxy.id() == *cur_id) {
                            chead.set_mode(&m.proxy);
                        }
                    }
                    if state.manager_version >= 2 {
                        chead.set_scale(head.scale);
                    }
                    chead.set_position(head.x, head.y);
                } else {
                    cfg.disable_head(&head.proxy);
                }
                continue;
            };
            if !orig.enabled {
                cfg.disable_head(&head.proxy);
                continue;
            }
            let chead = cfg.enable_head(&head.proxy, &qh, ());
            let raw_modes: Vec<(i32, i32, i32)> = head
                .modes
                .iter()
                .map(|m| (m.width, m.height, m.refresh_mhz))
                .collect();
            if orig.width > 0 && orig.height > 0 {
                if let Some(idx) = select_best_mode(
                    &raw_modes,
                    orig.width.max(64) as u16,
                    orig.height.max(64) as u16,
                    (orig.refresh_mhz > 0).then_some(orig.refresh_mhz),
                ) {
                    chead.set_mode(&head.modes[idx].proxy);
                }
            }
            if state.manager_version >= 2 {
                chead.set_scale(orig.scale.max(0.25));
            }
            chead.set_position(orig.x, orig.y);
        }
        cfg.apply();
        while state.config_result.is_none() {
            queue
                .blocking_dispatch(&mut state)
                .context("等待 Wayland 输出拓扑恢复结果")?;
        }
        cfg.destroy();
        manager.stop();
        match state.config_result.take() {
            Some(Ok(())) => return Ok(()),
            Some(Err(_)) if state.config_cancelled && attempt < 3 => {
                std::thread::sleep(Duration::from_millis(60));
                continue;
            }
            Some(Err(msg)) => anyhow::bail!("{msg}"),
            None => return Ok(()),
        }
    }
    Ok(())
}

fn create_dynamic_virtual_outputs(
    need: usize,
    active_names: &[String],
    flag_path: Option<&Path>,
    wayland: Option<&(PathBuf, String)>,
    exclusive: bool,
    originals: &[SavedHeadLayout],
) -> Result<(Vec<String>, Vec<CreatedOutput>)> {
    let mut created_names = Vec::with_capacity(need);
    let mut created_handles = Vec::with_capacity(need);
    if need == 0 {
        return Ok((created_names, created_handles));
    }

    // 1. Hyprland IPC
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty()) {
        for _ in 0..need {
            let before = current_head_names();
            if run_cmd_bounded(
                "hyprctl",
                &["output", "create", "headless"],
                None,
                Duration::from_secs(3),
            )
            .is_ok()
            {
                if let Some(new_name) = wait_for_new_head_by_diff(&before, Duration::from_secs(3))
                {
                    created_handles.push(CreatedOutput::Hyprland {
                        name: new_name.clone(),
                    });
                    created_names.push(new_name);
                    if let Some(fp) = flag_path {
                        write_watchdog_flag(fp, wayland, exclusive, originals, &created_handles);
                    }
                    continue;
                }
            }
            break;
        }
        if created_names.len() == need {
            return Ok((created_names, created_handles));
        }
        destroy_created_virtual_outputs(&created_handles);
        created_handles.clear();
        created_names.clear();
    }

    // 2. Sway IPC
    if std::env::var_os("SWAYSOCK").is_some_and(|v| !v.is_empty()) {
        for _ in 0..need {
            let before = current_head_names();
            if run_cmd_bounded("swaymsg", &["create_output"], None, Duration::from_secs(3)).is_ok()
            {
                if let Some(new_name) = wait_for_new_head_by_diff(&before, Duration::from_secs(3))
                {
                    created_handles.push(CreatedOutput::Sway {
                        name: new_name.clone(),
                    });
                    created_names.push(new_name);
                    if let Some(fp) = flag_path {
                        write_watchdog_flag(fp, wayland, exclusive, originals, &created_handles);
                    }
                    continue;
                }
            }
            break;
        }
        if created_names.len() == need {
            return Ok((created_names, created_handles));
        }
        destroy_created_virtual_outputs(&created_handles);
        created_handles.clear();
        created_names.clear();
    }

    // 3. Kernel DRM connector hotplug (niri / kwin / mutter / wlroots KMS)
    let candidates = collect_drm_candidates(Path::new("/sys/class/drm"), active_names);
    if candidates.len() < need {
        anyhow::bail!(
            "当前 Wayland/DRM 仅找到 {} 个空闲显示连接器（需要 {need} 个虚拟屏幕）",
            candidates.len()
        );
    }

    for (idx, cand) in candidates.into_iter().take(need).enumerate() {
        let edid_bytes = build_virtual_edid_128((idx + 1) as u32);
        let debugfs_dir = PathBuf::from(format!(
            "/sys/kernel/debug/dri/{}/{}",
            cand.card_num, cand.head_name
        ));
        let edid_path = debugfs_dir.join("edid_override");
        let trig_path = debugfs_dir.join("trigger_hotplug");
        let edid_written = write_privileged_bytes(&edid_path, &edid_bytes).is_ok();
        if let Err(e) = write_privileged_bytes(&cand.status_path, b"on\n") {
            if edid_written {
                let _ = write_privileged_bytes(&edid_path, b"reset");
            }
            destroy_created_virtual_outputs(&created_handles);
            if let Some(fp) = flag_path {
                write_watchdog_flag(fp, wayland, exclusive, originals, &[]);
            }
            return Err(e.context(format!(
                "激活虚拟 DRM 输出 {} 失败",
                cand.card_conn
            )));
        }
        let mut trig_used = None;
        let record = CreatedOutput::Drm {
            head_name: cand.head_name.clone(),
            card_conn: cand.card_conn.clone(),
            sysfs_status: cand.status_path.clone(),
            edid_override: edid_written.then_some(edid_path),
            trigger_hotplug: None,
        };
        created_handles.push(record);
        if let Some(fp) = flag_path {
            write_watchdog_flag(fp, wayland, exclusive, originals, &created_handles);
        }

        let wait_start = Instant::now();
        let deadline = wait_start + Duration::from_millis(3500);
        let mut last_trig = wait_start;
        let mut ready = false;
        while Instant::now() < deadline {
            if head_ready_with_modes(&cand.head_name) {
                ready = true;
                break;
            }
            if last_trig.elapsed() >= Duration::from_millis(550) {
                if write_privileged_bytes(&trig_path, b"1\n").is_ok() {
                    trig_used = Some(trig_path.clone());
                }
                last_trig = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        if let Some(CreatedOutput::Drm {
            ref mut trigger_hotplug,
            ..
        }) = created_handles.last_mut()
        {
            *trigger_hotplug = trig_used;
            if let Some(fp) = flag_path {
                write_watchdog_flag(fp, wayland, exclusive, originals, &created_handles);
            }
        }
        if !ready {
            destroy_created_virtual_outputs(&created_handles);
            if let Some(fp) = flag_path {
                write_watchdog_flag(fp, wayland, exclusive, originals, &[]);
            }
            anyhow::bail!(
                "已触发虚拟 DRM 连接器 {}，但 Wayland 合成器未在 3.5 秒内曝露有效显示模式",
                cand.head_name
            );
        }
        created_names.push(cand.head_name);
    }

    Ok((created_names, created_handles))
}

fn apply_wlr_virtual_topology(
    enable_names: &[String],
    created_names: &[String],
    exclusive: bool,
) -> Result<()> {
    for attempt in 0..4 {
        let (_conn, mut queue, qh, mut state) = connect_outputs()?;
        let Some(manager) = state.manager.clone() else {
            anyhow::bail!("当前 Wayland 合成器不支持 zwlr_output_manager_v1，无法管理虚拟屏幕拓扑");
        };

        let mut next_x: i32 = if exclusive {
            0
        } else {
            state
                .heads
                .iter()
                .filter(|h| {
                    !h.finished
                        && h.enabled
                        && !created_names
                            .iter()
                            .any(|cn| cn.eq_ignore_ascii_case(&h.name))
                })
                .filter_map(|h| {
                    let cur = h
                        .current_mode
                        .as_ref()
                        .and_then(|id| h.modes.iter().find(|m| m.proxy.id() == *id));
                    let w = cur.map_or(0, |m| {
                        let scale = if h.scale > 0.05 { h.scale } else { 1.0 };
                        (f64::from(m.width) / scale).round() as i32
                    });
                    Some(h.x.saturating_add(w))
                })
                .max()
                .unwrap_or(0)
        };

        // Precompute horizontal coordinates in enable_names order for newly added virtual displays.
        let mut assigned_pos: Vec<(String, i32)> = Vec::new();
        for name in enable_names {
            let Some(head) = state
                .heads
                .iter()
                .find(|h| !h.finished && h.name.eq_ignore_ascii_case(name))
            else {
                continue;
            };
            let is_newly_added = created_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&head.name));
            if is_newly_added || exclusive {
                let raw_modes: Vec<(i32, i32, i32)> = head
                    .modes
                    .iter()
                    .map(|m| (m.width, m.height, m.refresh_mhz))
                    .collect();
                let mode_w = select_best_mode(&raw_modes, 1920, 1080, Some(60_000))
                    .or_else(|| {
                        head.current_mode
                            .as_ref()
                            .and_then(|id| head.modes.iter().position(|m| m.proxy.id() == *id))
                    })
                    .map_or(1920, |idx| head.modes[idx].width);
                assigned_pos.push((head.name.clone(), next_x));
                next_x = next_x.saturating_add(mode_w.max(640));
            }
        }

        let cfg = manager.create_configuration(state.serial, &qh, ());
        for head in &state.heads {
            if head.finished {
                continue;
            }
            let should_enable = enable_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&head.name));
            if !should_enable {
                cfg.disable_head(&head.proxy);
                continue;
            }
            let chead = cfg.enable_head(&head.proxy, &qh, ());
            let is_newly_added = created_names
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&head.name));
            if is_newly_added || exclusive {
                let raw_modes: Vec<(i32, i32, i32)> = head
                    .modes
                    .iter()
                    .map(|m| (m.width, m.height, m.refresh_mhz))
                    .collect();
                if let Some(idx) = select_best_mode(&raw_modes, 1920, 1080, Some(60_000))
                    .or_else(|| {
                        head.current_mode
                            .as_ref()
                            .and_then(|id| head.modes.iter().position(|m| m.proxy.id() == *id))
                    })
                {
                    chead.set_mode(&head.modes[idx].proxy);
                }
                if state.manager_version >= 2 {
                    chead.set_scale(1.0);
                }
                let px = assigned_pos
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&head.name))
                    .map_or(0, |(_, x)| *x);
                chead.set_position(px, 0);
            } else {
                if let Some(cur_id) = &head.current_mode {
                    if let Some(cur_mode) = head.modes.iter().find(|m| m.proxy.id() == *cur_id) {
                        chead.set_mode(&cur_mode.proxy);
                    }
                }
                if state.manager_version >= 2 {
                    chead.set_scale(head.scale.max(0.25));
                }
                chead.set_position(head.x, head.y);
            }
        }

        cfg.apply();
        while state.config_result.is_none() {
            queue
                .blocking_dispatch(&mut state)
                .context("等待 Wayland 虚拟屏拓扑应用结果")?;
        }
        cfg.destroy();
        manager.stop();
        match state.config_result.take() {
            Some(Ok(())) => return Ok(()),
            Some(Err(_)) if state.config_cancelled && attempt < 3 => {
                std::thread::sleep(Duration::from_millis(60));
                continue;
            }
            Some(Err(msg)) => anyhow::bail!("{msg}"),
            None => anyhow::bail!("Wayland 虚拟屏拓扑应用未返回结果"),
        }
    }
    anyhow::bail!("Wayland 虚拟屏拓扑应用多次被拓扑变更取消")
}

pub fn setup_virtual_display_session(
    mode: VirtualDisplayMode,
    requested_count: u8,
) -> Result<VirtualDisplaySession> {
    if mode == VirtualDisplayMode::Off {
        return Ok(VirtualDisplaySession::default());
    }
    let req = usize::from(requested_count.clamp(1, 4));
    let existing = capture_displays()?;
    if mode == VirtualDisplayMode::Extend && existing.len() >= req {
        let info: Vec<session::control::DisplayInfo> = existing
            .into_iter()
            .map(|d| session::control::DisplayInfo {
                name: d.name,
                width: d.width,
                height: d.height,
                hz: d.hz,
                primary: d.primary,
            })
            .collect();
        let assigned = session::control::ordered_displays(&info)
            .into_iter()
            .take(req)
            .map(|d| d.name.clone())
            .collect();
        return Ok(VirtualDisplaySession {
            assigned_displays: assigned,
            created_virtual_displays: Vec::new(),
            guard: None,
        });
    }

    let wayland_info = discover_wayland_socket();
    let (_conn, _queue, _qh, state) = connect_outputs()?;
    if state.manager.is_none() {
        anyhow::bail!("当前 Wayland 合成器不支持 zwlr_output_manager_v1，无法管理虚拟屏幕拓扑");
    }

    let originals: Vec<SavedHeadLayout> = state
        .heads
        .iter()
        .filter(|h| !h.finished)
        .map(|h| {
            let cur = h
                .current_mode
                .as_ref()
                .and_then(|id| h.modes.iter().find(|m| m.proxy.id() == *id));
            SavedHeadLayout {
                name: h.name.clone(),
                enabled: h.enabled,
                x: h.x,
                y: h.y,
                width: cur.map_or(0, |m| m.width),
                height: cur.map_or(0, |m| m.height),
                refresh_mhz: cur.map_or(0, |m| m.refresh_mhz),
                scale: h.scale,
            }
        })
        .collect();

    let pre_virtual_heads: Vec<String> = state
        .heads
        .iter()
        .filter(|h| !h.finished && is_virtual_output_name(&h.name))
        .map(|h| h.name.clone())
        .collect();
    let active_names: Vec<String> = state
        .heads
        .iter()
        .filter(|h| !h.finished && h.enabled)
        .map(|h| h.name.clone())
        .collect();
    if let Some(m) = state.manager {
        m.stop();
    }

    let (chosen_pre_virtual, base_enable, need_create) = match mode {
        VirtualDisplayMode::Off => unreachable!(),
        VirtualDisplayMode::Exclusive => {
            let chosen: Vec<String> = pre_virtual_heads.into_iter().take(req).collect();
            let need = req.saturating_sub(chosen.len());
            (chosen, Vec::new(), need)
        }
        VirtualDisplayMode::Extend => {
            let base = active_names.clone();
            let missing = req.saturating_sub(base.len());
            let chosen: Vec<String> = state
                .heads
                .iter()
                .filter(|h| !h.finished && !h.enabled && is_virtual_output_name(&h.name))
                .take(missing)
                .map(|h| h.name.clone())
                .collect();
            let need = missing.saturating_sub(chosen.len());
            (chosen, base, need)
        }
    };

    let watchdog = spawn_display_watchdog(
        wayland_info.as_ref(),
        mode == VirtualDisplayMode::Exclusive,
        &originals,
    );
    let mut guard = VirtualTopologyGuard {
        originals: originals.clone(),
        created: Vec::new(),
        watchdog_flag: watchdog.as_ref().map(|(p, _)| p.clone()),
        watchdog_child: watchdog.map(|(_, c)| c),
        restored: false,
    };

    let (dyn_names, dyn_handles) = match create_dynamic_virtual_outputs(
        need_create,
        &active_names,
        guard.watchdog_flag.as_deref(),
        wayland_info.as_ref(),
        mode == VirtualDisplayMode::Exclusive,
        &originals,
    ) {
        Ok(v) => v,
        Err(e) => {
            guard.restore();
            return Err(e);
        }
    };
    guard.created = dyn_handles;

    let mut created_names = chosen_pre_virtual.clone();
    created_names.extend(dyn_names.clone());

    let mut enable_names = base_enable;
    enable_names.extend(created_names.clone());

    if let Err(e) = apply_wlr_virtual_topology(
        &enable_names,
        &created_names,
        mode == VirtualDisplayMode::Exclusive,
    ) {
        guard.restore();
        return Err(e);
    }

    let wait_deadline = Instant::now() + Duration::from_millis(2500);
    let mut final_displays = Vec::new();
    while Instant::now() < wait_deadline {
        if let Ok(caps) = capture_displays() {
            let all_present = enable_names
                .iter()
                .all(|en| caps.iter().any(|c| c.name.eq_ignore_ascii_case(en)));
            let excl_ok = mode != VirtualDisplayMode::Exclusive || caps.len() == enable_names.len();
            if all_present && excl_ok {
                final_displays = caps;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    if final_displays.is_empty() {
        final_displays = capture_displays()?;
    }

    let mut sorted_created: Vec<_> = created_names
        .iter()
        .map(|name| {
            final_displays
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(name))
                .map_or((i32::MAX, i32::MAX, name.clone()), |d| {
                    (d.x, d.y, d.name.clone())
                })
        })
        .collect();
    sorted_created.sort();
    let created_virtual_displays: Vec<String> =
        sorted_created.into_iter().map(|(_, _, n)| n).collect();

    let assigned_displays = if mode == VirtualDisplayMode::Exclusive {
        created_virtual_displays.clone()
    } else {
        let info: Vec<session::control::DisplayInfo> = final_displays
            .iter()
            .map(|d| session::control::DisplayInfo {
                name: d.name.clone(),
                width: d.width,
                height: d.height,
                hz: d.hz,
                primary: d.primary,
            })
            .collect();
        let mut out: Vec<String> = session::control::ordered_displays(&info)
            .into_iter()
            .filter(|d| !created_virtual_displays.iter().any(|c| c.eq_ignore_ascii_case(&d.name)))
            .map(|d| d.name.clone())
            .collect();
        for c in &created_virtual_displays {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                out.push(c.clone());
            }
        }
        out.truncate(req);
        out
    };

    Ok(VirtualDisplaySession {
        assigned_displays,
        created_virtual_displays,
        guard: Some(guard),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_best_mode_prefers_exact_size_and_matching_refresh() {
        let modes = vec![
            (3840, 2160, 60_000),
            (1920, 1080, 50_000),
            (1920, 1080, 60_000),
            (1280, 720, 60_000),
        ];
        assert_eq!(select_best_mode(&modes, 1920, 1080, Some(60_000)), Some(2));
        assert_eq!(select_best_mode(&modes, 1920, 1080, None), Some(2));
        assert_eq!(select_best_mode(&modes, 1600, 900, Some(60_000)), Some(2));
    }

    #[test]
    fn virtual_edid_128_checksum_and_preferred_mode_are_valid() {
        for idx in [1u32, 2, 3, 4] {
            let edid = build_virtual_edid_128(idx);
            assert_eq!(&edid[0..8], &[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
            let sum: u8 = edid.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
            assert_eq!(sum, 0, "EDID checksum must be 0");
            let dtd = &edid[54..72];
            let h_active = ((u16::from(dtd[4]) & 0xF0) << 4) | u16::from(dtd[2]);
            let v_active = ((u16::from(dtd[7]) & 0xF0) << 4) | u16::from(dtd[5]);
            assert_eq!((h_active, v_active), (1920, 1080));
        }
    }

    #[test]
    fn drm_candidates_prefer_high_numbered_dp_and_skip_internal() {
        assert!(!is_suitable_virtual_drm_connector("eDP-1"));
        assert!(!is_suitable_virtual_drm_connector("LVDS-1"));
        assert!(!is_suitable_virtual_drm_connector("Writeback-1"));
        assert!(is_suitable_virtual_drm_connector("DP-8"));
        assert!(is_suitable_virtual_drm_connector("HDMI-A-1"));

        let mut list = vec![
            DrmCandidate {
                card_num: "1".into(),
                card_conn: "card1-HDMI-A-1".into(),
                head_name: "HDMI-A-1".into(),
                has_render: true,
                status_path: PathBuf::new(),
            },
            DrmCandidate {
                card_num: "1".into(),
                card_conn: "card1-DP-1".into(),
                head_name: "DP-1".into(),
                has_render: true,
                status_path: PathBuf::new(),
            },
            DrmCandidate {
                card_num: "1".into(),
                card_conn: "card1-DP-8".into(),
                head_name: "DP-8".into(),
                has_render: true,
                status_path: PathBuf::new(),
            },
            DrmCandidate {
                card_num: "1".into(),
                card_conn: "card1-DP-7".into(),
                head_name: "DP-7".into(),
                has_render: true,
                status_path: PathBuf::new(),
            },
        ];
        sort_drm_candidates(&mut list, &HashSet::new());
        let order: Vec<&str> = list.iter().map(|c| c.head_name.as_str()).collect();
        assert_eq!(order, vec!["DP-8", "DP-7", "DP-1", "HDMI-A-1"]);
    }
}

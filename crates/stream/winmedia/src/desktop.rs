//! Unified Windows desktop execution layer shared between `stream-host` (human 60fps remote
//! desktop) and `astmora-node-core` (AI Agent RPC actions).
//!
//! All keyboard/mouse injection routes through a single synchronized [`RemoteInput`] guarded
//! by [`SharedDesktopHub::arbiter`], guaranteeing:
//! - Human stream input immediately preempts the Agent and releases any Agent-held keys/buttons.
//! - Multi-monitor and `ZakoVDD` virtual display coordinates stay aligned with DPI awareness.

use crate::remote_input::RemoteInput;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use session::desktop_bridge::{
    parse_key_chord, DisplayGeometry, SharedDesktopHub,
};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use wire::input::{InputEvent, MouseButton};

static DPI_INIT: Once = Once::new();
static SHARED_INPUT: OnceLock<Mutex<RemoteInput>> = OnceLock::new();

fn shared_input() -> &'static Mutex<RemoteInput> {
    SHARED_INPUT.get_or_init(|| Mutex::new(RemoteInput::new()))
}

/// Switches the current process to Per-Monitor V2 DPI awareness (idempotent).
/// Must be called early so WGC/GDI screenshots, UIA `BoundingRectangle`, and `SendInput`
/// all share identical physical pixel coordinates across scaled monitors.
pub fn ensure_dpi_awareness() {
    DPI_INIT.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

/// Applies one human input event arriving over the live streaming session.
/// Human input always wins: if the Agent previously held control, all Agent-held keys and
/// buttons are released first so modifier state never sticks.
pub fn apply_human_stream_input(
    hub: &SharedDesktopHub,
    event: InputEvent,
    active_display: Option<String>,
) -> Result<bool> {
    ensure_dpi_awareness();
    let preempted_agent = if matches!(event, InputEvent::Reset) {
        false
    } else {
        hub.arbiter().on_human_input()
    };
    let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
    ri.set_active_display(active_display);
    if preempted_agent {
        let _ = ri.release_all();
    }
    ri.apply(event)
}

/// Immediately releases any held keys or mouse buttons on the shared Windows input sink.
pub fn release_all_inputs() -> Result<bool> {
    let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
    ri.release_all()
}

/// Enumerates active Windows displays with virtual-display tags from [`SharedDesktopHub`].
pub fn list_displays(hub: &SharedDesktopHub) -> Result<Vec<DisplayGeometry>> {
    ensure_dpi_awareness();
    let raw = crate::capture_displays()?;
    let virtuals = hub.virtual_displays();
    Ok(raw
        .into_iter()
        .map(|d| {
            let is_virtual = virtuals
                .iter()
                .any(|v| v.eq_ignore_ascii_case(&d.device_name));
            DisplayGeometry {
                name: d.device_name,
                left: d.left,
                top: d.top,
                width: d.width,
                height: d.height,
                primary: d.primary,
                is_virtual,
            }
        })
        .collect())
}

/// Resolves the target Windows display geometry for capture, UIA, or pointer injection.
pub fn resolve_display(
    hub: &SharedDesktopHub,
    explicit: Option<&str>,
) -> Result<DisplayGeometry> {
    let displays = list_displays(hub)?;
    if displays.is_empty() {
        anyhow::bail!("未检测到可用的 Windows 活动显示器");
    }
    let desired = hub.resolve_target_display(explicit);
    if let Some(name) = desired.as_deref() {
        if let Some(found) = displays
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
        {
            return Ok(found.clone());
        }
    }
    if let Some(primary) = displays.iter().find(|d| d.primary) {
        return Ok(primary.clone());
    }
    Ok(displays[0].clone())
}

/// Finds the display containing virtual desktop pixel `(vx, vy)`, falling back to resolved default.
pub fn display_for_screen_point(
    hub: &SharedDesktopHub,
    vx: i32,
    vy: i32,
    explicit: Option<&str>,
) -> Result<DisplayGeometry> {
    if let Ok(displays) = list_displays(hub) {
        if let Some(hit) = displays.iter().find(|d| d.contains_point(vx, vy)) {
            return Ok(hit.clone());
        }
    }
    resolve_display(hub, explicit)
}

fn parse_mouse_button(raw: Option<&str>) -> MouseButton {
    match raw.unwrap_or("left").trim().to_ascii_lowercase().as_str() {
        "right" | "secondary" => MouseButton::Right,
        "middle" | "wheel" => MouseButton::Middle,
        "back" | "x1" => MouseButton::Back,
        "forward" | "x2" => MouseButton::Forward,
        _ => MouseButton::Left,
    }
}

fn read_coord(params: &Value, key: &str) -> Option<i32> {
    params
        .get(key)
        .and_then(Value::as_f64)
        .or_else(|| params.get(key).and_then(Value::as_i64).map(|v| v as f64))
        .filter(|v| v.is_finite() && *v >= -32_000.0 && *v <= 32_000.0)
        .map(|v| v.round() as i32)
}

fn map_param_point_to_normalized(
    display: &DisplayGeometry,
    params: &Value,
    x: i32,
    y: i32,
) -> (u16, u16) {
    // Support callers scaling against a downscaled capture image (`image_width`/`image_height`)
    // or passing direct display-local pixels (default).
    let ref_w = params
        .get("image_width")
        .or_else(|| params.get("screen_width"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 1 && v <= 20_000)
        .map(|v| v as u32);
    let ref_h = params
        .get("image_height")
        .or_else(|| params.get("screen_height"))
        .and_then(Value::as_u64)
        .filter(|&v| v > 1 && v <= 20_000)
        .map(|v| v as u32);
    if let (Some(rw), Some(rh)) = (ref_w, ref_h) {
        let synthetic = DisplayGeometry {
            width: rw,
            height: rh,
            ..display.clone()
        };
        synthetic.local_to_normalized(x, y)
    } else {
        display.local_to_normalized(x, y)
    }
}

/// Clicks at virtual-desktop pixel `(vx, vy)` after caller has already authorized the mutation.
pub(crate) fn click_screen_point_authorized(
    hub: &SharedDesktopHub,
    vx: i32,
    vy: i32,
    button: MouseButton,
    double: bool,
) -> Result<bool> {
    ensure_dpi_awareness();
    let disp = display_for_screen_point(hub, vx, vy, None)?;
    let (nx, ny) = disp.screen_point_to_normalized(vx, vy);
    let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
    ri.set_active_display(Some(disp.name));
    ri.click_normalized(nx, ny, button, double)
}

/// Arbitrated Agent click at virtual-desktop absolute pixel `(vx, vy)`.
pub fn agent_click_screen_point(
    hub: &SharedDesktopHub,
    vx: i32,
    vy: i32,
    button: MouseButton,
    double: bool,
    force: bool,
) -> Result<bool> {
    ensure_dpi_awareness();
    hub.arbiter()
        .try_acquire_agent(force)
        .map_err(|blocked| anyhow!("{blocked}"))?;
    click_screen_point_authorized(hub, vx, vy, button, double)
}

/// Scrolls at optional virtual-desktop pixel `(vx, vy)` after caller has authorized the mutation.
pub(crate) fn scroll_screen_point_authorized(
    hub: &SharedDesktopHub,
    point: Option<(i32, i32)>,
    delta: i16,
) -> Result<bool> {
    ensure_dpi_awareness();
    let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
    let pos = if let Some((vx, vy)) = point {
        let disp = display_for_screen_point(hub, vx, vy, None)?;
        let norm = disp.screen_point_to_normalized(vx, vy);
        ri.set_active_display(Some(disp.name));
        Some(norm)
    } else {
        None
    };
    ri.wheel_at(pos, delta)
}

/// Arbitrated Agent scroll at optional virtual-desktop pixel `(vx, vy)`.
pub fn agent_scroll_screen_point(
    hub: &SharedDesktopHub,
    point: Option<(i32, i32)>,
    delta: i16,
    force: bool,
) -> Result<bool> {
    ensure_dpi_awareness();
    hub.arbiter()
        .try_acquire_agent(force)
        .map_err(|blocked| anyhow!("{blocked}"))?;
    scroll_screen_point_authorized(hub, point, delta)
}

/// Types Unicode text via `KEYEVENTF_UNICODE` after caller has authorized the mutation.
pub(crate) fn type_unicode_authorized(text: &str, submit: bool) -> Result<bool> {
    ensure_dpi_awareness();
    let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
    let mut ok = ri.send_unicode_text(text)?;
    if submit && ok {
        let enter = parse_key_chord("Return").map_err(|e| anyhow!("{e}"))?;
        ok &= ri.send_key_chord(&enter)?;
    }
    Ok(ok)
}

/// Arbitrated Agent Unicode text typing (IME-independent `KEYEVENTF_UNICODE`).
pub fn agent_type_unicode(
    hub: &SharedDesktopHub,
    text: &str,
    submit: bool,
    force: bool,
) -> Result<bool> {
    ensure_dpi_awareness();
    hub.arbiter()
        .try_acquire_agent(force)
        .map_err(|blocked| anyhow!("{blocked}"))?;
    type_unicode_authorized(text, submit)
}

/// Sends a single key or chord after caller has authorized the mutation.
pub(crate) fn send_key_authorized(key_expr: &str) -> Result<bool> {
    ensure_dpi_awareness();
    let chord = parse_key_chord(key_expr).map_err(|e| anyhow!("{e}"))?;
    let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
    ri.send_key_chord(&chord)
}

/// Arbitrated Agent key or chord injection (e.g. `"Return"`, `"ctrl+c"`, `"alt+f4"`).
pub fn agent_send_key(hub: &SharedDesktopHub, key_expr: &str, force: bool) -> Result<bool> {
    ensure_dpi_awareness();
    hub.arbiter()
        .try_acquire_agent(force)
        .map_err(|blocked| anyhow!("{blocked}"))?;
    send_key_authorized(key_expr)
}

/// Authorizes an input mutation against [`SharedDesktopHub::arbiter`].
/// If `human` is true (interactive human console click), records human activity and preempts
/// any active Agent session cleanly instead of blocking on `human_takeover`.
pub(crate) fn authorize_desktop_mutation(
    hub: &SharedDesktopHub,
    human: bool,
    force: bool,
) -> Result<()> {
    if human {
        if hub.arbiter().on_human_input() {
            let _ = release_all_inputs();
        }
        return Ok(());
    }
    hub.arbiter()
        .try_acquire_agent(force)
        .map_err(|blocked| anyhow!("{blocked}"))
}

/// Executes a unified `input.action` payload on Windows using native Win32 `SendInput`,
/// respecting [`SharedDesktopHub::arbiter`] and target display coordinates.
pub fn perform_agent_input(hub: &SharedDesktopHub, params: &Value) -> Result<Value> {
    ensure_dpi_awareness();
    let human = params.get("human").and_then(Value::as_bool).unwrap_or(false);
    let force = params.get("force").and_then(Value::as_bool).unwrap_or(false) || human;
    let kind = params
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("mouse")
        .trim()
        .to_ascii_lowercase();

    if kind == "reset" {
        let ok = release_all_inputs()?;
        return Ok(json!({ "ok": ok, "kind": "reset", "controlState": hub.status() }));
    }

    authorize_desktop_mutation(hub, human, force)?;

    let explicit_display = params.get("display").and_then(Value::as_str);

    match kind.as_str() {
        "text" => {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 8_000)
                .ok_or_else(|| anyhow!("missing text"))?;
            let submit = params
                .get("submit")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let applied = type_unicode_authorized(text, submit)?;
            if !applied {
                anyhow::bail!("SendInput 被系统拦截（前台窗口可能为管理员提权/UAC/安全桌面）");
            }
            Ok(json!({ "ok": true, "method": "send_input_unicode", "controlState": hub.status() }))
        }
        "key" | "hotkey" => {
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("missing key"))?;
            let applied = send_key_authorized(key)?;
            if !applied {
                anyhow::bail!("SendInput 按键被系统拦截（前台窗口可能为管理员提权/UAC）");
            }
            Ok(json!({ "ok": true, "method": "send_input_scancode", "key": key, "controlState": hub.status() }))
        }
        "button" => {
            let button = params
                .get("button")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let chord = match button.as_str() {
                "back" => "alt+left",
                "home" => "win+d",
                "recents" | "overview" => "win+tab",
                other => anyhow::bail!("unsupported button '{other}'"),
            };
            let applied = send_key_authorized(chord)?;
            if !applied {
                anyhow::bail!("SendInput 按键被系统拦截");
            }
            Ok(json!({ "ok": true, "method": "send_input_scancode", "mappedKey": chord, "controlState": hub.status() }))
        }
        "swipe" | "drag" => {
            let display = resolve_display(hub, explicit_display)?;
            let x1 = read_coord(params, "x")
                .or_else(|| read_coord(params, "x1"))
                .ok_or_else(|| anyhow!("missing x"))?;
            let y1 = read_coord(params, "y")
                .or_else(|| read_coord(params, "y1"))
                .ok_or_else(|| anyhow!("missing y"))?;
            let x2 = read_coord(params, "x2").ok_or_else(|| anyhow!("missing x2"))?;
            let y2 = read_coord(params, "y2").ok_or_else(|| anyhow!("missing y2"))?;
            let button = parse_mouse_button(params.get("button").and_then(Value::as_str));
            let duration_ms = params
                .get("duration_ms")
                .or_else(|| params.get("durationMs"))
                .and_then(Value::as_u64)
                .unwrap_or(240)
                .clamp(40, 2000);
            let steps = ((duration_ms / 16).clamp(4, 30)) as u32;
            let step_sleep = Duration::from_millis((duration_ms / u64::from(steps)).max(8));

            let (sx, sy) = map_param_point_to_normalized(&display, params, x1, y1);
            let (ex, ey) = map_param_point_to_normalized(&display, params, x2, y2);

            {
                let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
                ri.set_active_display(Some(display.name.clone()));
                if !ri.apply(InputEvent::Pointer { x: sx, y: sy })?
                    || !ri.apply(InputEvent::Button {
                        button,
                        pressed: true,
                    })?
                {
                    let _ = ri.release_all();
                    anyhow::bail!("SendInput 拖拽起点被拦截");
                }
            }

            for step in 1..=steps {
                std::thread::sleep(step_sleep);
                if !human {
                    if let Err(blocked) = hub.arbiter().try_acquire_agent(force) {
                        let _ = release_all_inputs();
                        anyhow::bail!("{blocked}");
                    }
                }
                let t = f64::from(step) / f64::from(steps);
                let mx = (f64::from(sx) + (f64::from(ex) - f64::from(sx)) * t)
                    .round()
                    .clamp(0.0, 65535.0) as u16;
                let my = (f64::from(sy) + (f64::from(ey) - f64::from(sy)) * t)
                    .round()
                    .clamp(0.0, 65535.0) as u16;
                let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
                ri.set_active_display(Some(display.name.clone()));
                let _ = ri.apply(InputEvent::Pointer { x: mx, y: my });
            }

            {
                let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
                ri.set_active_display(Some(display.name.clone()));
                let _ = ri.apply(InputEvent::Button {
                    button,
                    pressed: false,
                });
            }

            Ok(json!({
                "ok": true,
                "method": "send_input_drag",
                "display": display.name,
                "controlState": hub.status(),
            }))
        }
        "tap" | "mouse" => {
            let display = resolve_display(hub, explicit_display)?;
            let action = params
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("click")
                .trim()
                .to_ascii_lowercase();
            let button = parse_mouse_button(params.get("button").and_then(Value::as_str));
            let point = match (read_coord(params, "x"), read_coord(params, "y")) {
                (Some(x), Some(y)) => Some(map_param_point_to_normalized(&display, params, x, y)),
                _ => None,
            };

            let mut ri = shared_input().lock().unwrap_or_else(|e| e.into_inner());
            ri.set_active_display(Some(display.name.clone()));
            let applied = match action.as_str() {
                "move" => {
                    let (nx, ny) = point.ok_or_else(|| anyhow!("missing x/y"))?;
                    ri.apply(InputEvent::Pointer { x: nx, y: ny })?
                }
                "down" => {
                    if let Some((nx, ny)) = point {
                        let _ = ri.apply(InputEvent::Pointer { x: nx, y: ny })?;
                    }
                    ri.apply(InputEvent::Button {
                        button,
                        pressed: true,
                    })?
                }
                "up" => {
                    if let Some((nx, ny)) = point {
                        let _ = ri.apply(InputEvent::Pointer { x: nx, y: ny })?;
                    }
                    ri.apply(InputEvent::Button {
                        button,
                        pressed: false,
                    })?
                }
                "double" | "double_click" => {
                    let (nx, ny) = point.ok_or_else(|| anyhow!("missing x/y"))?;
                    ri.click_normalized(nx, ny, button, true)?
                }
                "scroll" | "wheel" => {
                    // Web console sends `dy: +1` for scroll-down (negative Win32 wheel delta)
                    // and `dy: -1` for scroll-up (positive Win32 wheel delta).
                    let delta = if let Some(raw_delta) = params.get("delta").and_then(Value::as_i64)
                    {
                        raw_delta.clamp(-2400, 2400) as i16
                    } else {
                        let dy = params.get("dy").and_then(Value::as_i64).unwrap_or(1);
                        let notches = dy.clamp(-20, 20) as i16;
                        -(notches.saturating_mul(120))
                    };
                    ri.wheel_at(point, delta)?
                }
                _ => {
                    let (nx, ny) = point.ok_or_else(|| anyhow!("missing x/y"))?;
                    ri.click_normalized(nx, ny, button, false)?
                }
            };
            if !applied {
                anyhow::bail!("SendInput 鼠标操作被系统拦截（前台窗口可能为管理员提权/UAC）");
            }
            Ok(json!({
                "ok": true,
                "method": "send_input_mouse",
                "display": display.name,
                "controlState": hub.status(),
            }))
        }
        other => anyhow::bail!("unsupported input kind '{other}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use session::desktop_bridge::ControlOwner;

    #[test]
    fn authorize_mutation_keeps_human_ownership_and_blocks_agent_during_takeover() {
        let hub = SharedDesktopHub::new();
        authorize_desktop_mutation(&hub, false, false).expect("idle allows agent");
        assert_eq!(hub.status().owner, ControlOwner::Agent);

        hub.arbiter().set_human_takeover(Some("人工输入密码".into()));
        let blocked = authorize_desktop_mutation(&hub, false, false).unwrap_err();
        assert!(blocked.to_string().starts_with("paused_by_human:"));

        // Interactive human console click must still succeed AND remain under human ownership
        authorize_desktop_mutation(&hub, true, true).expect("human click allowed");
        assert_eq!(hub.status().owner, ControlOwner::PausedByHuman);

        hub.arbiter().resume_agent();
        authorize_desktop_mutation(&hub, true, true).expect("human click sets human owner");
        assert_eq!(hub.status().owner, ControlOwner::Human);

        // Agent must now yield while inside passive hold window
        let passive = authorize_desktop_mutation(&hub, false, false).unwrap_err();
        assert!(passive.to_string().starts_with("paused_by_human:"));
    }
}

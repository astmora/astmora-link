//! Platform remote-control actions hosted by the node (the controlled endpoint).
//!
//! Desktop nodes capture the local session and inject input. Android and HarmonyOS
//! nodes hand the same actions to the platform executor through a short request queue.

use crate::actions::{ActionExecutor, ActionRegistry, BoxActionFuture};
use astmora_control_proto::{ActionInvokeRequest, ActionSpec, Platform};
use astmora_identity::Capability;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};
use session::desktop_bridge::SharedDesktopHub;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Initializes platform-specific desktop state early during node startup (e.g. Windows DPI awareness).
pub fn init_platform_desktop() {
    #[cfg(windows)]
    winmedia::ensure_dpi_awareness();
}

pub fn host_platform() -> Platform {
    #[cfg(target_env = "ohos")]
    {
        return Platform::Harmonyos;
    }
    #[cfg(target_os = "android")]
    {
        return Platform::Android;
    }
    match std::env::consts::OS {
        "windows" => Platform::Windows,
        "macos" => Platform::Macos,
        "android" => Platform::Android,
        _ => Platform::Linux,
    }
}

pub fn install(reg: &ActionRegistry) {
    install_for(reg, host_platform());
}

pub fn install_for(reg: &ActionRegistry, platform: Platform) {
    reg.register(Arc::new(ScreenCapture { platform }));
    reg.register(Arc::new(InputAction { platform }));
    reg.register(Arc::new(ClipboardGet { platform }));
    reg.register(Arc::new(ClipboardSet { platform }));
    if matches!(
        platform,
        Platform::Android | Platform::Harmonyos | Platform::Windows
    ) {
        reg.register(Arc::new(UiSnapshot { platform }));
        reg.register(Arc::new(UiAction { platform }));
    }
    if matches!(
        platform,
        Platform::Windows | Platform::Linux | Platform::Macos
    ) {
        reg.register(Arc::new(DesktopStatus { platform }));
        reg.register(Arc::new(DesktopControl { platform }));
    }
}

fn spec_with_schema(
    name: &str,
    description: &str,
    cap: Capability,
    dangerous: bool,
    params_schema: Value,
) -> ActionSpec {
    ActionSpec {
        name: name.into(),
        description: description.into(),
        params_schema,
        dangerous,
        required_cap: cap,
    }
}

fn spec(name: &str, description: &str, cap: Capability, dangerous: bool) -> ActionSpec {
    spec_with_schema(name, description, cap, dangerous, json!({ "type": "object" }))
}

struct ScreenCapture {
    platform: Platform,
}
struct InputAction {
    platform: Platform,
}
struct ClipboardGet {
    platform: Platform,
}
struct ClipboardSet {
    platform: Platform,
}
struct UiSnapshot {
    platform: Platform,
}
struct UiAction {
    platform: Platform,
}
struct DesktopStatus {
    platform: Platform,
}
struct DesktopControl {
    platform: Platform,
}

fn enrich_virtual_display_param(mut params: Value, virtual_display: Option<i32>) -> Value {
    if virtual_display.is_some()
        && let Some(obj) = params.as_object_mut()
        && !obj.contains_key("display")
    {
        obj.insert("display".into(), json!("@virtual"));
    }
    params
}

impl ActionExecutor for ScreenCapture {
    fn spec(&self) -> ActionSpec {
        spec_with_schema(
            "screen.capture",
            "Capture the node screen (taps live stream frame when streaming on Windows)",
            Capability::Observe,
            false,
            json!({
                "type": "object",
                "properties": {
                    "display": { "type": "string", "description": "Optional display name, 'auto', or '@virtual'" },
                    "max_long_edge": { "type": "integer", "minimum": 320, "maximum": 3840, "default": 1600 },
                    "quality": { "type": "integer", "minimum": 30, "maximum": 95, "default": 78 }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        let params = enrich_virtual_display_param(req.params.clone(), req.virtual_display);
        let timeout = Duration::from_millis(req.timeout_ms.clamp(500, 120_000));
        Box::pin(async move { capture(platform, &params, timeout).await })
    }
}

impl ActionExecutor for InputAction {
    fn spec(&self) -> ActionSpec {
        spec_with_schema(
            "input.action",
            "Inject a pointer, key, chord, or Unicode text event (respects human stream priority)",
            Capability::Control,
            true,
            json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["mouse", "tap", "swipe", "drag", "key", "hotkey", "text", "button", "reset"] },
                    "action": { "type": "string", "enum": ["click", "double", "move", "down", "up", "scroll"] },
                    "button": { "type": "string", "enum": ["left", "right", "middle", "back", "forward"] },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "x2": { "type": "number" },
                    "y2": { "type": "number" },
                    "dy": { "type": "integer" },
                    "key": { "type": "string", "description": "Single key or chord such as 'Return', 'ctrl+c', 'alt+f4'" },
                    "text": { "type": "string" },
                    "submit": { "type": "boolean" },
                    "display": { "type": "string" }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        let params = enrich_virtual_display_param(req.params.clone(), req.virtual_display);
        let timeout = Duration::from_millis(req.timeout_ms.clamp(500, 30_000));
        Box::pin(async move { input(platform, &params, timeout).await })
    }
}

impl ActionExecutor for ClipboardGet {
    fn spec(&self) -> ActionSpec {
        spec(
            "clipboard.get",
            "Read plain text from the node clipboard",
            Capability::Observe,
            false,
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        let timeout = Duration::from_millis(req.timeout_ms.clamp(500, 15_000));
        Box::pin(async move { clipboard_get(platform, timeout).await })
    }
}

impl ActionExecutor for ClipboardSet {
    fn spec(&self) -> ActionSpec {
        spec(
            "clipboard.set",
            "Write plain text to the node clipboard",
            Capability::Control,
            true,
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        let params = req.params.clone();
        let timeout = Duration::from_millis(req.timeout_ms.clamp(500, 15_000));
        Box::pin(async move { clipboard_set(platform, &params, timeout).await })
    }
}

impl ActionExecutor for UiSnapshot {
    fn spec(&self) -> ActionSpec {
        spec_with_schema(
            "ui.snapshot",
            "Read a compact accessibility tree (Android Accessibility / Windows UI Automation)",
            Capability::Observe,
            false,
            json!({
                "type": "object",
                "properties": {
                    "scope": { "type": "string", "enum": ["foreground", "display", "desktop", "window"], "default": "foreground" },
                    "display": { "type": "string" },
                    "title": { "type": "string" },
                    "processName": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "limit": { "type": "integer", "minimum": 10, "maximum": 300, "default": 120 },
                    "maxDepth": { "type": "integer", "minimum": 1, "maximum": 16, "default": 8 },
                    "includeOffscreen": { "type": "boolean", "default": false }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        let params = enrich_virtual_display_param(req.params.clone(), req.virtual_display);
        let timeout = Duration::from_millis(req.timeout_ms.clamp(500, 15_000));
        Box::pin(async move { ui_snapshot(platform, &params, timeout).await })
    }
}

impl ActionExecutor for UiAction {
    fn spec(&self) -> ActionSpec {
        spec_with_schema(
            "ui.action",
            "Run a semantic accessibility action (UIA Control Pattern / Android Accessibility with input fallback)",
            Capability::Control,
            true,
            json!({
                "type": "object",
                "properties": {
                    "operation": { "type": "string", "enum": ["click", "invoke", "click_text", "double_click", "right_click", "type", "set_text", "clear_text", "toggle", "select", "expand", "collapse", "scroll", "focus", "activate_window", "key", "hotkey"] },
                    "target": { "type": "string", "description": "Node id ('win-ui-1-n5') or shortId ('n5') from ui.snapshot" },
                    "automationId": { "type": "string" },
                    "text": { "type": "string" },
                    "clear": { "type": "boolean" },
                    "submit": { "type": "boolean" },
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "key": { "type": "string" },
                    "hwnd": { "type": "integer" },
                    "title": { "type": "string" },
                    "processName": { "type": "string" },
                    "display": { "type": "string" }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        let params = enrich_virtual_display_param(req.params.clone(), req.virtual_display);
        let timeout = Duration::from_millis(req.timeout_ms.clamp(500, 15_000));
        Box::pin(async move { ui_action(platform, &params, timeout).await })
    }
}

impl ActionExecutor for DesktopStatus {
    fn spec(&self) -> ActionSpec {
        spec_with_schema(
            "desktop.status",
            "Inspect desktop control ownership, live stream status, displays, and virtual displays",
            Capability::Observe,
            false,
            json!({ "type": "object", "properties": {} }),
        )
    }
    fn execute<'a>(&'a self, _req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        Box::pin(async move { desktop_status(platform).await })
    }
}

impl ActionExecutor for DesktopControl {
    fn spec(&self) -> ActionSpec {
        spec_with_schema(
            "desktop.control",
            "Coordinate human stream takeover, Agent resume, input release, and target display selection",
            Capability::Control,
            false,
            json!({
                "type": "object",
                "required": ["mode"],
                "properties": {
                    "mode": { "type": "string", "enum": ["status", "human_takeover", "resume_agent", "release_inputs", "select_display", "set_hold_window"] },
                    "reason": { "type": "string" },
                    "display": { "type": "string", "description": "'auto', '@virtual', or display device name" },
                    "hold_ms": { "type": "integer", "minimum": 0, "maximum": 60000 }
                }
            }),
        )
    }
    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let platform = self.platform;
        let params = req.params.clone();
        Box::pin(async move { desktop_control(platform, &params).await })
    }
}

async fn ui_snapshot(
    platform: Platform,
    params: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    match platform {
        Platform::Android | Platform::Harmonyos => {
            mobile_call(platform, "ui.snapshot", params, timeout).await
        }
        Platform::Windows => windows_ui_snapshot(params, timeout).await,
        _ => Err("ui.snapshot is supported on Windows, Android, and HarmonyOS".into()),
    }
}

async fn ui_action(
    platform: Platform,
    params: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    match platform {
        Platform::Android | Platform::Harmonyos => {
            mobile_call(platform, "ui.action", params, timeout).await
        }
        Platform::Windows => windows_ui_action(params, timeout).await,
        _ => Err("ui.action is supported on Windows, Android, and HarmonyOS".into()),
    }
}

async fn capture(platform: Platform, params: &Value, timeout: Duration) -> Result<Value, String> {
    match platform {
        Platform::Android | Platform::Harmonyos => {
            mobile_call(platform, "screen.capture", params, timeout).await
        }
        Platform::Windows => windows_capture(params).await,
        Platform::Macos => macos_capture().await,
        Platform::Linux | Platform::Openwrt => linux_capture().await,
    }
}

async fn input(platform: Platform, params: &Value, timeout: Duration) -> Result<Value, String> {
    match platform {
        Platform::Android | Platform::Harmonyos => {
            mobile_call(platform, "input.action", params, timeout).await
        }
        Platform::Windows => windows_input(params).await,
        Platform::Macos => macos_input(params).await,
        Platform::Linux | Platform::Openwrt => linux_input(params).await,
    }
}

async fn clipboard_get(platform: Platform, timeout: Duration) -> Result<Value, String> {
    match platform {
        Platform::Android | Platform::Harmonyos => {
            mobile_call(platform, "clipboard.get", &json!({}), timeout).await
        }
        Platform::Windows => windows_clip_get().await,
        Platform::Macos => macos_clip_get().await,
        Platform::Linux | Platform::Openwrt => linux_clip_get().await,
    }
}

async fn clipboard_set(
    platform: Platform,
    params: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let text = clipboard_text(params)?;
    match platform {
        Platform::Android | Platform::Harmonyos => {
            mobile_call(platform, "clipboard.set", &json!({ "text": text }), timeout).await
        }
        Platform::Windows => windows_clip_set(&text).await,
        Platform::Macos => macos_clip_set(&text).await,
        Platform::Linux | Platform::Openwrt => linux_clip_set(&text).await,
    }
}

async fn desktop_status(platform: Platform) -> Result<Value, String> {
    let hub = Arc::clone(SharedDesktopHub::global());
    let state = hub.status();
    #[cfg(windows)]
    let displays = if platform == Platform::Windows {
        let hub_bg = Arc::clone(&hub);
        tokio::task::spawn_blocking(move || winmedia::desktop::list_displays(&hub_bg).ok())
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    #[cfg(not(windows))]
    let displays: Vec<session::desktop_bridge::DisplayGeometry> = Vec::new();

    Ok(json!({
        "ok": true,
        "platform": format!("{platform:?}").to_ascii_lowercase(),
        "uiaSupported": platform == Platform::Windows,
        "streamBridgeEnabled": true,
        "controlState": state,
        "displays": displays,
    }))
}

async fn desktop_control(platform: Platform, params: &Value) -> Result<Value, String> {
    let hub = Arc::clone(SharedDesktopHub::global());
    let mode = params
        .get("mode")
        .or_else(|| params.get("action"))
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();

    match mode.as_str() {
        "status" => desktop_status(platform).await,
        "human_takeover" | "takeover" | "pause_agent" => {
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            let preempted = hub.arbiter().set_human_takeover(reason);
            #[cfg(windows)]
            if platform == Platform::Windows {
                let _ = tokio::task::spawn_blocking(winmedia::desktop::release_all_inputs).await;
            }
            Ok(json!({
                "ok": true,
                "mode": "human_takeover",
                "preemptedAgent": preempted,
                "controlState": hub.status(),
            }))
        }
        "resume_agent" | "release_takeover" | "hand_to_agent" => {
            hub.arbiter().resume_agent();
            Ok(json!({
                "ok": true,
                "mode": "resume_agent",
                "controlState": hub.status(),
            }))
        }
        "release_inputs" | "reset" => {
            #[cfg(windows)]
            let released = if platform == Platform::Windows {
                tokio::task::spawn_blocking(winmedia::desktop::release_all_inputs)
                    .await
                    .map_err(|e| format!("release_inputs join failed: {e}"))?
                    .map_err(|e| format!("{e:#}"))?
            } else {
                true
            };
            #[cfg(not(windows))]
            let released = {
                let _ = platform;
                true
            };
            Ok(json!({
                "ok": released,
                "mode": "release_inputs",
                "controlState": hub.status(),
            }))
        }
        "select_display" => {
            let disp = params
                .get("display")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
                .map(str::to_string);
            hub.set_agent_display(disp);
            Ok(json!({
                "ok": true,
                "mode": "select_display",
                "controlState": hub.status(),
            }))
        }
        "set_hold_window" => {
            let hold_ms = params
                .get("hold_ms")
                .or_else(|| params.get("holdMs"))
                .and_then(Value::as_u64)
                .ok_or_else(|| "missing hold_ms".to_string())?;
            hub.arbiter()
                .set_hold_window(Duration::from_millis(hold_ms.min(60_000)));
            Ok(json!({
                "ok": true,
                "mode": "set_hold_window",
                "controlState": hub.status(),
            }))
        }
        other => Err(format!("unsupported desktop.control mode '{other}'")),
    }
}

fn clipboard_text(params: &Value) -> Result<String, String> {
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing text".to_string())?;
    if text.len() > 8_000 {
        return Err("clipboard text is too long".into());
    }
    Ok(text.to_string())
}

fn image_value(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 32 {
        return Err("screenshot was empty".into());
    }
    if bytes.len() > 2_500_000 {
        return Err("screenshot is too large".into());
    }
    let (mime, width, height) = if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let (w, h) = jpeg_size(bytes).unwrap_or((0, 0));
        ("image/jpeg", w, h)
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (w, h) = png_size(bytes).unwrap_or((0, 0));
        ("image/png", w, h)
    } else {
        return Err("screenshot was not a PNG or JPEG".into());
    };
    Ok(json!({
        "mime": mime,
        "width": width,
        "height": height,
        "screen_width": width,
        "screen_height": height,
        "image_b64": B64.encode(bytes),
    }))
}

pub(crate) fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    Some((w, h))
}

pub(crate) fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 8 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        if marker == 0xC0 || marker == 0xC1 || marker == 0xC2 {
            let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
            return Some((w, h));
        }
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if len < 2 {
            return None;
        }
        i += 2 + len;
    }
    None
}

pub(crate) fn map_key_name(raw: &str) -> Result<String, String> {
    let key = raw.trim();
    if key.is_empty() || key.len() > 32 {
        return Err("unsupported key".into());
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '_' | '-'))
    {
        return Err("unsupported key".into());
    }
    Ok(key.to_string())
}

fn coord(params: &Value, name: &str) -> Result<i32, String> {
    let n = params
        .get(name)
        .and_then(Value::as_f64)
        .or_else(|| params.get(name).and_then(Value::as_i64).map(|v| v as f64))
        .ok_or_else(|| format!("missing {name}"))?;
    if !(0.0..=20_000.0).contains(&n) {
        return Err(format!("{name} is out of range"));
    }
    Ok(n.round() as i32)
}

async fn tool_exists(program: &str) -> bool {
    match tokio::process::Command::new(program)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
    {
        Ok(_) => true,
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

async fn command_bytes(program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = tokio::process::Command::new(program)
        .args(args)
        .output()
        .await
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                format!("{program} is not installed")
            } else {
                format!("failed to run {program}: {err}")
            }
        })?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{program} failed: {}", err.trim()));
    }
    Ok(output.stdout)
}

async fn linux_capture() -> Result<Value, String> {
    let attempts: &[(&str, &[&str])] = &[
        ("grim", &["-t", "jpeg", "-"]),
        ("grim", &["-t", "png", "-"]),
        ("import", &["-window", "root", "jpeg:-"]),
    ];
    let mut missing = Vec::new();
    for (program, args) in attempts {
        match command_bytes(program, args).await {
            Ok(bytes) if image_value(&bytes).is_ok() => return image_value(&bytes),
            Ok(_) => missing.push(format!("{program} did not return an image")),
            Err(err) if err.contains("not installed") => missing.push(err),
            Err(err) => missing.push(err),
        }
    }
    let tmp_path = std::env::temp_dir().join(format!("moralink-cap-{}.png", Uuid::now_v7().simple()));
    let tmp_str = tmp_path.to_string_lossy().into_owned();
    match command_bytes("spectacle", &["-b", "-n", "-o", &tmp_str]).await {
        Ok(_) => {
            let read_res = std::fs::read(&tmp_path);
            let _ = std::fs::remove_file(&tmp_path);
            match read_res {
                Ok(bytes) => match image_value(&bytes) {
                    Ok(val) => return Ok(val),
                    Err(err) => missing.push(format!("spectacle image invalid: {err}")),
                },
                Err(err) => missing.push(format!("spectacle output unreadable: {err}")),
            }
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            missing.push(err);
        }
    }
    Err(format!(
        "当前节点没有可用的图形会话。请在桌面会话中运行 node，并安装 grim（Wayland）、spectacle（KDE Wayland）或 ImageMagick 的 import（X11）。{}",
        missing.join("; ")
    ))
}

fn authorize_desktop_input(params: &Value) -> Result<(), String> {
    let hub = SharedDesktopHub::global();
    let human = params.get("human").and_then(Value::as_bool).unwrap_or(false);
    if human {
        hub.arbiter().on_human_input();
        return Ok(());
    }
    let force = params.get("force").and_then(Value::as_bool).unwrap_or(false);
    hub.arbiter()
        .try_acquire_agent(force)
        .map_err(|blocked| blocked.to_string())
}

async fn linux_input(params: &Value) -> Result<Value, String> {
    authorize_desktop_input(params)?;
    if tool_exists("xdotool").await {
        return xdotool_input(params).await;
    }
    if tool_exists("ydotool").await {
        return ydotool_input(params).await;
    }
    Err("需要 xdotool（X11）或 ydotool（Wayland，且 ydotoold 在运行）才能注入键鼠".into())
}

async fn xdotool_input(params: &Value) -> Result<Value, String> {
    let kind = params
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("mouse");
    match kind {
        "key" => {
            let key = map_key_name(params.get("key").and_then(Value::as_str).unwrap_or(""))?;
            command_bytes("xdotool", &["key", "--", &key]).await?;
        }
        "text" => {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 4_000)
                .ok_or_else(|| "missing text".to_string())?;
            command_bytes("xdotool", &["type", "--", text]).await?;
        }
        "tap" | "mouse" => {
            let action = params
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("click");
            let x = coord(params, "x").unwrap_or(0);
            let y = coord(params, "y").unwrap_or(0);
            let x_s = x.to_string();
            let y_s = y.to_string();
            if matches!(action, "move" | "click" | "down" | "up" | "double") || kind == "tap" {
                command_bytes("xdotool", &["mousemove", "--sync", &x_s, &y_s]).await?;
            }
            let button = match params
                .get("button")
                .and_then(Value::as_str)
                .unwrap_or("left")
            {
                "right" => "3",
                "middle" => "2",
                _ => "1",
            };
            match action {
                "move" => {}
                "down" => {
                    command_bytes("xdotool", &["mousedown", button]).await?;
                }
                "up" => {
                    command_bytes("xdotool", &["mouseup", button]).await?;
                }
                "double" => {
                    command_bytes("xdotool", &["click", "--repeat", "2", button]).await?;
                }
                "scroll" => {
                    let dy = params.get("dy").and_then(Value::as_i64).unwrap_or(-1);
                    let btn = if dy < 0 { "4" } else { "5" };
                    let times = dy.unsigned_abs().clamp(1, 6) as usize;
                    for _ in 0..times {
                        command_bytes("xdotool", &["click", btn]).await?;
                    }
                }
                _ => {
                    command_bytes("xdotool", &["click", button]).await?;
                }
            }
        }
        "swipe" => {
            let x = coord(params, "x")?;
            let y = coord(params, "y")?;
            let x2 = coord(params, "x2")?;
            let y2 = coord(params, "y2")?;
            let (xs, ys, x2s, y2s) = (x.to_string(), y.to_string(), x2.to_string(), y2.to_string());
            command_bytes("xdotool", &["mousemove", "--sync", &xs, &ys]).await?;
            command_bytes("xdotool", &["mousedown", "1"]).await?;
            command_bytes("xdotool", &["mousemove", "--sync", &x2s, &y2s]).await?;
            command_bytes("xdotool", &["mouseup", "1"]).await?;
        }
        other => return Err(format!("unsupported input kind '{other}'")),
    }
    Ok(json!({ "ok": true }))
}

async fn ydotool_input(params: &Value) -> Result<Value, String> {
    let kind = params
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("mouse");
    match kind {
        "key" => {
            let key = map_key_name(params.get("key").and_then(Value::as_str).unwrap_or(""))?;
            command_bytes("ydotool", &["key", &key]).await?;
        }
        "text" => {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 4_000)
                .ok_or_else(|| "missing text".to_string())?;
            command_bytes("ydotool", &["type", "--", text]).await?;
        }
        "tap" | "mouse" | "swipe" => {
            let x = coord(params, "x")?;
            let y = coord(params, "y")?;
            let xs = x.to_string();
            let ys = y.to_string();
            command_bytes("ydotool", &["mousemove", "-a", &xs, &ys]).await?;
            if kind == "swipe" {
                let x2 = coord(params, "x2")?.to_string();
                let y2 = coord(params, "y2")?.to_string();
                command_bytes("ydotool", &["click", "0x40"]).await?;
                command_bytes("ydotool", &["mousemove", "-a", &x2, &y2]).await?;
                command_bytes("ydotool", &["click", "0x80"]).await?;
            } else if params.get("action").and_then(Value::as_str) != Some("move") {
                let button = match params
                    .get("button")
                    .and_then(Value::as_str)
                    .unwrap_or("left")
                {
                    "right" => "0xC1",
                    "middle" => "0xC2",
                    _ => "0xC0",
                };
                command_bytes("ydotool", &["click", button]).await?;
            }
        }
        other => return Err(format!("unsupported input kind '{other}'")),
    }
    Ok(json!({ "ok": true }))
}

async fn linux_clip_get() -> Result<Value, String> {
    for (program, args) in [
        ("wl-paste", &["--no-newline"][..]),
        ("xclip", &["-selection", "clipboard", "-o"][..]),
        ("xsel", &["--clipboard", "--output"][..]),
    ] {
        if let Ok(bytes) = command_bytes(program, args).await {
            let text = String::from_utf8_lossy(&bytes).trim().to_string();
            return Ok(json!({ "text": text }));
        }
    }
    Err("需要 wl-paste、xclip 或 xsel 才能读取剪贴板".into())
}

async fn linux_clip_set(text: &str) -> Result<Value, String> {
    for program in ["wl-copy", "xclip", "xsel"] {
        let args: &[&str] = match program {
            "wl-copy" => &[],
            "xclip" => &["-selection", "clipboard"],
            _ => &["--clipboard", "--input"],
        };
        let mut child = match tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => continue,
        };
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(text.as_bytes()).await;
        }
        if child.wait().await.map(|s| s.success()).unwrap_or(false) {
            return Ok(json!({ "ok": true }));
        }
    }
    Err("需要 wl-copy、xclip 或 xsel 才能写入剪贴板".into())
}

async fn macos_capture() -> Result<Value, String> {
    let path = std::env::temp_dir().join(format!("astmora-screen-{}.jpg", Uuid::now_v7().simple()));
    let path_s = path.to_string_lossy().to_string();
    let result = command_bytes("screencapture", &["-t", "jpg", "-x", &path_s]).await;
    let bytes = std::fs::read(&path).map_err(|err| format!("screencapture: {err}"));
    let _ = std::fs::remove_file(&path);
    result?;
    image_value(&bytes?)
}

async fn macos_input(params: &Value) -> Result<Value, String> {
    authorize_desktop_input(params)?;
    let kind = params
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("mouse");
    let script = match kind {
        "text" => {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| s.len() <= 2_000)
                .ok_or_else(|| "missing text".to_string())?;
            format!(
                "tell application \"System Events\" to keystroke {}",
                osascript_string(text)
            )
        }
        "key" => {
            let key = map_key_name(params.get("key").and_then(Value::as_str).unwrap_or(""))?;
            format!(
                "tell application \"System Events\" to key code {}",
                macos_key_code(&key).ok_or_else(|| format!("unsupported key {key}"))?
            )
        }
        "tap" | "mouse" => {
            let x = coord(params, "x")?;
            let y = coord(params, "y")?;
            format!("tell application \"System Events\" to click at {{{x}, {y}}}")
        }
        other => return Err(format!("unsupported input kind '{other}'")),
    };
    command_bytes("osascript", &["-e", &script]).await?;
    Ok(json!({ "ok": true }))
}

fn osascript_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn macos_key_code(key: &str) -> Option<i32> {
    Some(match key {
        "Return" | "Enter" => 36,
        "Tab" => 48,
        "Escape" => 53,
        "BackSpace" => 51,
        "Delete" => 117,
        "Left" => 123,
        "Right" => 124,
        "Down" => 125,
        "Up" => 126,
        _ => return None,
    })
}

async fn macos_clip_get() -> Result<Value, String> {
    let bytes = command_bytes("pbpaste", &[]).await?;
    Ok(json!({ "text": String::from_utf8_lossy(&bytes).to_string() }))
}

async fn macos_clip_set(text: &str) -> Result<Value, String> {
    let mut child = tokio::process::Command::new("pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("pbcopy: {err}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        stdin
            .write_all(text.as_bytes())
            .await
            .map_err(|err| format!("pbcopy: {err}"))?;
    }
    child.wait().await.map_err(|err| format!("pbcopy: {err}"))?;
    Ok(json!({ "ok": true }))
}

async fn windows_capture(params: &Value) -> Result<Value, String> {
    #[cfg(windows)]
    {
        let display = params
            .get("display")
            .and_then(Value::as_str)
            .map(str::to_string);
        let max_edge = params
            .get("max_long_edge")
            .or_else(|| params.get("maxLongEdge"))
            .and_then(Value::as_u64)
            .unwrap_or(1600)
            .clamp(320, 3840) as u32;
        let quality = params
            .get("quality")
            .and_then(Value::as_u64)
            .unwrap_or(78)
            .clamp(30, 95) as u8;
        let hub = Arc::clone(SharedDesktopHub::global());
        let shot = tokio::task::spawn_blocking(move || {
            winmedia::snapshot::capture_display_jpeg(&hub, display.as_deref(), max_edge, quality)
        })
        .await
        .map_err(|err| format!("windows capture task failed: {err}"))?
        .map_err(|err| format!("{err:#}"))?;
        if shot.jpeg_bytes.len() > 2_500_000 {
            return Err("screenshot is too large".into());
        }
        Ok(json!({
            "ok": true,
            "mime": shot.mime,
            "width": shot.width,
            "height": shot.height,
            "screen_width": shot.screen_width,
            "screen_height": shot.screen_height,
            "image_b64": B64.encode(&shot.jpeg_bytes),
            "display": shot.display,
            "source": shot.source,
            "controlState": SharedDesktopHub::global().status(),
        }))
    }
    #[cfg(not(windows))]
    {
        let _ = params;
        Err("Windows remote control runs only on a Windows node".into())
    }
}

async fn windows_input(params: &Value) -> Result<Value, String> {
    #[cfg(windows)]
    {
        let params = params.clone();
        let hub = Arc::clone(SharedDesktopHub::global());
        tokio::task::spawn_blocking(move || winmedia::desktop::perform_agent_input(&hub, &params))
            .await
            .map_err(|err| format!("windows input task failed: {err}"))?
            .map_err(|err| format!("{err:#}"))
    }
    #[cfg(not(windows))]
    {
        let _ = params;
        Err("Windows remote control runs only on a Windows node".into())
    }
}

async fn windows_clip_get() -> Result<Value, String> {
    #[cfg(windows)]
    {
        let text = tokio::task::spawn_blocking(winmedia::get_clipboard_text)
            .await
            .map_err(|err| format!("windows clipboard task failed: {err}"))?
            .map_err(|err| format!("{err:#}"))?;
        Ok(json!({ "text": text }))
    }
    #[cfg(not(windows))]
    {
        Err("Windows remote control runs only on a Windows node".into())
    }
}

async fn windows_clip_set(text: &str) -> Result<Value, String> {
    #[cfg(windows)]
    {
        let owned = text.to_string();
        tokio::task::spawn_blocking(move || winmedia::set_clipboard_text(&owned))
            .await
            .map_err(|err| format!("windows clipboard task failed: {err}"))?
            .map_err(|err| format!("{err:#}"))?;
        Ok(json!({ "ok": true }))
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Err("Windows remote control runs only on a Windows node".into())
    }
}

async fn windows_ui_snapshot(params: &Value, timeout: Duration) -> Result<Value, String> {
    #[cfg(windows)]
    {
        let params = params.clone();
        let hub = Arc::clone(SharedDesktopHub::global());
        tokio::task::spawn_blocking(move || winmedia::uia::snapshot(hub, params, timeout))
            .await
            .map_err(|err| format!("windows uia snapshot task failed: {err}"))?
            .map_err(|err| format!("{err:#}"))
    }
    #[cfg(not(windows))]
    {
        let _ = (params, timeout);
        Err("Windows UI Automation runs only on a Windows node".into())
    }
}

async fn windows_ui_action(params: &Value, timeout: Duration) -> Result<Value, String> {
    #[cfg(windows)]
    {
        let params = params.clone();
        let hub = Arc::clone(SharedDesktopHub::global());
        tokio::task::spawn_blocking(move || winmedia::uia::action(hub, params, timeout))
            .await
            .map_err(|err| format!("windows uia action task failed: {err}"))?
            .map_err(|err| format!("{err:#}"))
    }
    #[cfg(not(windows))]
    {
        let _ = (params, timeout);
        Err("Windows UI Automation runs only on a Windows node".into())
    }
}

struct PendingRemote {
    request_id: String,
    action: String,
    params: Value,
}

struct RemoteQueue {
    queue: VecDeque<PendingRemote>,
    waiters: HashMap<String, std::sync::mpsc::SyncSender<Result<Value, String>>>,
}

static REMOTE_QUEUE: std::sync::LazyLock<Mutex<RemoteQueue>> = std::sync::LazyLock::new(|| {
    Mutex::new(RemoteQueue {
        queue: VecDeque::new(),
        waiters: HashMap::new(),
    })
});
static REMOTE_CV: Condvar = Condvar::new();

fn queue_lock() -> std::sync::MutexGuard<'static, RemoteQueue> {
    REMOTE_QUEUE.lock().unwrap_or_else(|err| err.into_inner())
}

async fn mobile_call(
    platform: Platform,
    action: &str,
    params: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let action = action.to_string();
    let params = params.clone();
    tokio::task::spawn_blocking(move || dispatch_mobile(platform, &action, &params, timeout))
        .await
        .map_err(|err| format!("remote executor task failed: {err}"))?
}

fn mobile_timeout_message(platform: Platform) -> String {
    match platform {
        Platform::Harmonyos => {
            "鸿蒙远程执行器没有在时限内完成。请确认本机已入网，且系统允许截屏。触控注入若被系统拒绝，主控台会显示具体原因。"
                .into()
        }
        _ => "Android 远程执行器没有响应。请在系统设置的无障碍里开启 MoraLink 远程控制。".into(),
    }
}

fn dispatch_mobile(
    platform: Platform,
    action: &str,
    params: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    let request_id = Uuid::now_v7().simple().to_string();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    {
        let mut guard = queue_lock();
        if guard.queue.len() >= 4 {
            return Err("remote executor is busy".into());
        }
        guard.waiters.insert(request_id.clone(), tx);
        guard.queue.push_back(PendingRemote {
            request_id: request_id.clone(),
            action: action.to_string(),
            params: params.clone(),
        });
    }
    REMOTE_CV.notify_one();
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => {
            queue_lock().waiters.remove(&request_id);
            Err(mobile_timeout_message(platform))
        }
    }
}

/// Blocks until the phone or HarmonyOS executor polls a request, or the wait expires.
pub fn take_remote(wait_ms: u64) -> Option<String> {
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut guard = queue_lock();
    loop {
        if let Some(req) = guard.queue.pop_front() {
            return serde_json::to_string(&json!({
                "request_id": req.request_id,
                "action": req.action,
                "params": req.params,
            }))
            .ok();
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let (next, timeout) = REMOTE_CV
            .wait_timeout(guard, deadline.saturating_duration_since(now))
            .unwrap_or_else(|err| err.into_inner());
        guard = next;
        if timeout.timed_out() && guard.queue.is_empty() {
            return None;
        }
    }
}

/// Completes a request previously returned by [`take_remote`].
///
/// `result_json` is either `{ "ok": true, "result": { ... } }` or `{ "ok": false, "error": "..." }`.
pub fn complete_remote(request_id: &str, result_json: &str) -> bool {
    let outcome = match serde_json::from_str::<Value>(result_json) {
        Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(false) => Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("remote executor failed")
            .to_string()),
        Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(true) => {
            Ok(value.get("result").cloned().unwrap_or(Value::Null))
        }
        Ok(value) => Ok(value),
        Err(err) => Err(format!("bad remote result: {err}")),
    };
    let Some(tx) = queue_lock().waiters.remove(request_id) else {
        return false;
    };
    tx.send(outcome).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_and_key_helpers() {
        let mut png = vec![0u8; 24];
        png[16..20].copy_from_slice(&1920u32.to_be_bytes());
        png[20..24].copy_from_slice(&1080u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((1920, 1080)));
        assert_eq!(map_key_name("ctrl+l").as_deref(), Ok("ctrl+l"));
        assert!(map_key_name("a;rm").is_err());
    }

    #[test]
    fn platform_registry_lists_remote_actions() {
        let reg = ActionRegistry::new();
        install_for(&reg, Platform::Linux);
        let names: Vec<_> = reg.specs().into_iter().map(|spec| spec.name).collect();
        assert!(names.iter().any(|name| name == "screen.capture"));
        assert!(names.iter().any(|name| name == "input.action"));
        assert!(names.iter().any(|name| name == "desktop.status"));
        assert!(names.iter().any(|name| name == "desktop.control"));
        assert!(!names.iter().any(|name| name == "ui.snapshot"));

        let win = ActionRegistry::new();
        install_for(&win, Platform::Windows);
        let win_names: Vec<_> = win.specs().into_iter().map(|spec| spec.name).collect();
        assert!(win_names.iter().any(|name| name == "ui.snapshot"));
        assert!(win_names.iter().any(|name| name == "ui.action"));
        assert!(win_names.iter().any(|name| name == "desktop.status"));
        assert!(win_names.iter().any(|name| name == "desktop.control"));

        let phone = ActionRegistry::new();
        install_for(&phone, Platform::Android);
        let phone_names: Vec<_> = phone.specs().into_iter().map(|spec| spec.name).collect();
        assert!(phone_names.iter().any(|name| name == "ui.action"));
        assert!(!phone_names.iter().any(|name| name == "desktop.control"));
        install_for(&ActionRegistry::new(), Platform::Harmonyos);
    }

    #[tokio::test]
    async fn desktop_control_human_takeover_pauses_agent_input_and_resumes() {
        use astmora_identity::{CapabilitySet, EffectivePermissions};

        let reg = ActionRegistry::new();
        install_for(&reg, Platform::Linux);
        let perms = EffectivePermissions {
            caps: CapabilitySet::from_iter([Capability::Observe, Capability::Control]),
            allowed_targets: Vec::new(),
            allowed_actions: None,
            virtual_display_only: false,
        };

        // Ensure clean start
        let resume_req = ActionInvokeRequest {
            request_id: "r0".into(),
            asset_id: "ast-1".into(),
            action: "desktop.control".into(),
            params: json!({ "mode": "resume_agent" }),
            virtual_display: None,
            timeout_ms: 5_000,
        };
        assert!(reg.invoke(&resume_req, &perms).await.ok);

        // Engage human takeover
        let takeover_req = ActionInvokeRequest {
            request_id: "r1".into(),
            asset_id: "ast-1".into(),
            action: "desktop.control".into(),
            params: json!({ "mode": "human_takeover", "reason": "处理登录" }),
            virtual_display: None,
            timeout_ms: 5_000,
        };
        let takeover_resp = reg.invoke(&takeover_req, &perms).await;
        assert!(takeover_resp.ok);
        assert_eq!(
            takeover_resp.result.as_ref().unwrap()["controlState"]["owner"],
            "paused_by_human"
        );

        // Agent input must be blocked with paused_by_human before touching OS input tools
        let agent_input = ActionInvokeRequest {
            request_id: "r2".into(),
            asset_id: "ast-1".into(),
            action: "input.action".into(),
            params: json!({ "kind": "key", "key": "Return" }),
            virtual_display: None,
            timeout_ms: 5_000,
        };
        let blocked = reg.invoke(&agent_input, &perms).await;
        assert!(!blocked.ok);
        assert!(
            blocked
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("paused_by_human:")),
            "unexpected error: {:?}",
            blocked.error
        );

        // desktop.status remains observable during takeover
        let status_req = ActionInvokeRequest {
            request_id: "r3".into(),
            asset_id: "ast-1".into(),
            action: "desktop.status".into(),
            params: json!({}),
            virtual_display: None,
            timeout_ms: 5_000,
        };
        let status_resp = reg.invoke(&status_req, &perms).await;
        assert!(status_resp.ok);
        assert_eq!(
            status_resp.result.as_ref().unwrap()["controlState"]["human_takeover"],
            true
        );

        // Select virtual display & hand control back to Agent
        let disp_req = ActionInvokeRequest {
            request_id: "r4".into(),
            asset_id: "ast-1".into(),
            action: "desktop.control".into(),
            params: json!({ "mode": "select_display", "display": "@virtual" }),
            virtual_display: None,
            timeout_ms: 5_000,
        };
        let disp_resp = reg.invoke(&disp_req, &perms).await;
        assert!(disp_resp.ok);
        assert_eq!(
            disp_resp.result.as_ref().unwrap()["controlState"]["agent_display"],
            "@virtual"
        );

        // Reset global hub back to clean idle state
        let _ = reg
            .invoke(
                &ActionInvokeRequest {
                    request_id: "r5".into(),
                    asset_id: "ast-1".into(),
                    action: "desktop.control".into(),
                    params: json!({ "mode": "select_display", "display": "auto" }),
                    virtual_display: None,
                    timeout_ms: 5_000,
                },
                &perms,
            )
            .await;
        let resumed = reg.invoke(&resume_req, &perms).await;
        assert!(resumed.ok);
        assert_eq!(
            resumed.result.as_ref().unwrap()["controlState"]["human_takeover"],
            false
        );
    }

    #[test]
    fn virtual_display_param_enrichment_preserves_explicit_display() {
        let auto_virtual = enrich_virtual_display_param(json!({"limit": 50}), Some(1));
        assert_eq!(auto_virtual["display"], "@virtual");
        assert_eq!(auto_virtual["limit"], 50);

        let keep_explicit =
            enrich_virtual_display_param(json!({"display": r"\\.\DISPLAY2"}), Some(1));
        assert_eq!(keep_explicit["display"], r"\\.\DISPLAY2");

        let no_virtual = enrich_virtual_display_param(json!({}), None);
        assert!(no_virtual.get("display").is_none());
    }

    #[test]
    fn mobile_executor_roundtrip() {
        let worker = std::thread::spawn(|| {
            let raw = take_remote(2_000).expect("request");
            let value: Value = serde_json::from_str(&raw).unwrap();
            let id = value["request_id"].as_str().unwrap().to_string();
            assert_eq!(value["action"], "screen.capture");
            assert!(complete_remote(
                &id,
                r#"{"ok":true,"result":{"mime":"image/jpeg","width":2,"height":3}}"#
            ));
        });
        let result = dispatch_mobile(
            Platform::Android,
            "screen.capture",
            &json!({}),
            Duration::from_secs(2),
        )
        .expect("completed");
        assert_eq!(result["width"], 2);
        worker.join().unwrap();
    }
}

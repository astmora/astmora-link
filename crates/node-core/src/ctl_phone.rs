//! Phone-focused CLI subcommands (`moralink phone ...`) for AI Agents, Skills, and power users.
//!
//! Talks over MoraLink's zero-trust control plane (`/api/v1/assets/{id}/invoke`) with
//! end-to-end dual-lock policy enforcement (`allow_ai_agent` & `agent_virtual_only`), supporting:
//! - Isolated TRUSTED VirtualDisplays (`virtual open --pip`, `virtual pip show/dock/hide/caption`)
//! - On-device ML Kit OCR + Accessibility tree alignment (`screen --save`, `snapshot`)
//! - Gesture-animated semantic/coordinate actions (`action click/tap/swipe/scroll/type/key`, `steps`)
//! - Automatic ShellHost privilege boost (on-device Shizuku/Root RPC + local ADB fallback)
//! - System quick controls (`apps`, `app open`, `url`, `clipboard`, `alarm`, `timer`, `torch`, etc.)

use crate::android_shell_boost::maybe_boost_android_shell_host_async;
use crate::client::HttpControlClient;
use crate::desktop_console::default_unified_state_dir;
use crate::local_console::response_needs_android_shell_boost;
use astmora_control_proto::{AssetKind, AssetSummary, Platform};
use base64::Engine;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Args, Debug)]
pub struct PhoneArgs {
    /// Target Android phone asset ID, name, or alias (env: ASTMORA_PHONE; auto-picks online Android phone if omitted).
    #[arg(short = 'd', long = "device", env = "ASTMORA_PHONE", global = true)]
    pub device: Option<String>,

    /// Mark call as AI automation (enforces phone's `allow_ai_agent` & `agent_virtual_only` guardrails; env: ASTMORA_AI).
    #[arg(long, env = "ASTMORA_AI", default_value_t = false, global = true)]
    pub ai: bool,

    /// Per-action execution timeout in milliseconds.
    #[arg(long, default_value_t = 25_000, global = true)]
    pub timeout_ms: u64,

    /// Disable automatic ShellHost privilege boost retry when `ShellHostMain` is stopped.
    #[arg(long, default_value_t = false, global = true)]
    pub no_boost: bool,

    #[command(subcommand)]
    pub cmd: PhoneSubCmd,
}

#[derive(Subcommand, Debug)]
pub enum PhoneSubCmd {
    /// List available phone/tablet assets in the current MoraLink domain.
    Devices,
    /// Inspect phone status (battery, network, foreground app, accessibility, ShellHost, virtualDisplays, PiP).
    Status,
    /// Activate the recording-prompt-free ShellHost engine (on-device Shizuku/Root first, then local ADB fallback).
    Boost,
    /// Read compact Accessibility UI tree with `shortId` (`n1..nN`) and clickable targets.
    Snapshot {
        #[arg(long)]
        display: Option<i32>,
        #[arg(long, default_value_t = 120)]
        limit: u32,
    },
    /// Capture screen + on-device Chinese ML Kit OCR + Accessibility target alignment.
    Screen {
        #[arg(long)]
        display: Option<i32>,
        /// Decode screenshot JPEG to this file and strip `imageBase64` from stdout to save context tokens.
        #[arg(long)]
        save: Option<PathBuf>,
        #[arg(long, default_value_t = 80)]
        line_limit: u32,
        #[arg(long, default_value_t = 960)]
        max_edge: u32,
        #[arg(long, default_value_t = 65)]
        quality: u32,
        /// Strip `imageBase64` from stdout even when `--save` is not passed.
        #[arg(long)]
        omit_image: bool,
    },
    /// Capture physical or virtual display screenshot (with optional Accessibility targets).
    Capture {
        #[arg(long)]
        display: Option<i32>,
        #[arg(long)]
        save: Option<PathBuf>,
        #[arg(long, default_value_t = 1080)]
        max_edge: u32,
        #[arg(long, default_value_t = 70)]
        quality: u32,
        #[arg(long)]
        omit_image: bool,
    },
    /// Execute a single UI action with gesture animations & PiP focus tracking.
    Action {
        #[command(subcommand)]
        kind: PhoneActionCmd,
    },
    /// Execute a batch of sequential UI actions (`JSON` array).
    Steps {
        /// JSON array string, e.g. `'[{"operation":"click","text":"搜索"},{"operation":"type","text":"咖啡","submit":true}]'`.
        #[arg(long)]
        json: String,
        #[arg(long)]
        display: Option<i32>,
    },
    /// Manage isolated TRUSTED virtual displays & phone-side floating PiP overlay.
    Virtual {
        #[command(subcommand)]
        kind: PhoneVirtualCmd,
    },
    /// Turn the physical phone screen off or on while streaming / running virtual displays.
    Power {
        #[arg(value_parser = ["off", "on"])]
        state: String,
    },
    /// List launchable installed Android apps.
    Apps,
    /// Open an app on the physical main screen.
    App {
        #[command(subcommand)]
        kind: PhoneAppCmd,
    },
    /// Open a URL or DeepLink on the phone.
    Url { url: String },
    /// Read or write the phone clipboard.
    Clipboard {
        #[command(subcommand)]
        kind: PhoneClipboardCmd,
    },
    /// Create a system alarm on the phone.
    Alarm {
        #[arg(long)]
        hour: u32,
        #[arg(long)]
        minute: u32,
        #[arg(long, default_value = "")]
        message: String,
    },
    /// Start a countdown timer on the phone.
    Timer {
        #[arg(long)]
        seconds: u32,
        #[arg(long, default_value = "")]
        message: String,
    },
    /// Create a reminder on the phone.
    Reminder {
        #[arg(long)]
        title: String,
        #[arg(long)]
        minutes: Option<u32>,
    },
    /// Set Android audio stream volume (0..=100).
    Volume {
        level: u32,
        #[arg(long, default_value = "music")]
        stream: String,
    },
    /// Set Android screen brightness (0..=100).
    Brightness { level: u32 },
    /// Toggle phone flashlight.
    Torch {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Post a system notification on the phone.
    Notify {
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
    },
    /// Get Web live takeover URL (for payment / financial confirmation or manual handoff).
    StreamUrl {
        /// Optional virtual-display stream UDP port (e.g. `16891`).
        #[arg(long)]
        port: Option<u16>,
    },
    /// Dispatch a raw MoraLink Android Shell/Agent JSON RPC command.
    Rpc {
        command: String,
        #[arg(long, default_value = "{}")]
        args: String,
        #[arg(long)]
        display: Option<i32>,
    },
}

#[derive(Subcommand, Debug)]
pub enum PhoneActionCmd {
    /// Tap or long-press screen coordinates.
    Tap {
        x: i32,
        y: i32,
        #[arg(long)]
        display: Option<i32>,
        #[arg(long)]
        long_press: bool,
    },
    /// Semantic click by `shortId` (`n12`) or visible text/content-description.
    Click {
        target: String,
        #[arg(long)]
        display: Option<i32>,
        #[arg(long)]
        long_press: bool,
    },
    /// Swipe from `(x1, y1)` to `(x2, y2)`.
    Swipe {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[arg(long, default_value_t = 280)]
        duration_ms: u32,
        #[arg(long)]
        display: Option<i32>,
    },
    /// Directional scroll gesture.
    Scroll {
        #[arg(value_parser = ["up", "down", "left", "right"])]
        direction: String,
        #[arg(long)]
        display: Option<i32>,
    },
    /// Type text into the focused or specified target field.
    Type {
        text: String,
        #[arg(long)]
        target: Option<String>,
        #[arg(long)]
        clear: bool,
        #[arg(long)]
        submit: bool,
        #[arg(long)]
        display: Option<i32>,
    },
    /// Press a global navigation or hardware key.
    Key {
        #[arg(value_parser = [
            "back", "home", "recents", "enter", "notifications",
            "quick-settings", "lock", "volume-up", "volume-down", "power"
        ])]
        name: String,
        #[arg(long)]
        display: Option<i32>,
    },
    /// Pass raw `ui.action` JSON parameters.
    Raw { json: String },
}

#[derive(Subcommand, Debug)]
pub enum PhoneVirtualCmd {
    /// Open or reuse an Android app inside an isolated TRUSTED virtual display (auto-shows floating PiP & mutes app audio by default).
    Open {
        app: String,
        /// Show the phone-side floating PiP overlay (default: on).
        #[arg(long)]
        pip: bool,
        /// Keep the virtual display hidden in background without showing the phone-side floating PiP overlay.
        #[arg(long)]
        no_pip: bool,
        /// Allow the virtual-display app to output audio on the phone speaker (default: muted).
        #[arg(long)]
        unmute: bool,
        /// Initial PiP overlay size (`small` / `medium` / `large`).
        #[arg(long, value_parser = ["small", "medium", "large"])]
        pip_size: Option<String>,
        /// Open PiP in watch-only mode (disables touch forwarding inside the floating window).
        #[arg(long)]
        watch_only: bool,
        /// Optional status caption shown on the floating PiP window.
        #[arg(long)]
        caption: Option<String>,
    },
    /// Mute or unmute audio for a running virtual-display app without affecting main-screen sound.
    Mute {
        #[arg(value_parser = ["on", "off"])]
        state: String,
        #[arg(long)]
        display: Option<i32>,
        #[arg(long)]
        app: Option<String>,
    },
    /// Control the phone-side floating PiP overlay (`VirtualDisplayPipOverlay`).
    Pip {
        #[command(subcommand)]
        kind: PhoneVirtualPipCmd,
    },
    /// Detach the current main-screen foreground app into an isolated virtual display.
    DetachTop,
    /// List active virtual-display app sessions.
    List,
    /// Bring a virtual-display app session back onto the physical main screen.
    Show {
        app: String,
        #[arg(long)]
        display: Option<i32>,
    },
    /// Close one (`<app>` or `--display <id>`) or `all` virtual-display app sessions.
    Close {
        app: Option<String>,
        #[arg(long)]
        display: Option<i32>,
    },
    /// Dynamically resize a running virtual display (triggers clean app reflow without stretching).
    Resize {
        width: i32,
        height: i32,
        #[arg(long)]
        display: Option<i32>,
        #[arg(long)]
        app: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum PhoneVirtualPipCmd {
    /// Show or update the floating PiP overlay on the phone screen.
    Show {
        #[arg(long)]
        display: Option<i32>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long, value_parser = ["small", "medium", "large"])]
        size: Option<String>,
        #[arg(long)]
        width_dp: Option<i32>,
        #[arg(long)]
        height_dp: Option<i32>,
        #[arg(long)]
        watch_only: bool,
        #[arg(long)]
        caption: Option<String>,
    },
    /// Hide the floating PiP overlay (the virtual display keeps running in background).
    Hide,
    /// Collapse the floating PiP overlay into an edge sidebar handle.
    Dock {
        #[arg(long, value_parser = ["left", "right"])]
        side: Option<String>,
    },
    /// Expand the floating PiP overlay from its docked edge sidebar.
    Undock,
    /// Toggle floating PiP visibility.
    Toggle {
        #[arg(long)]
        display: Option<i32>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long, value_parser = ["small", "medium", "large"])]
        size: Option<String>,
    },
    /// Query current floating PiP status.
    Status,
    /// Update the status caption pill shown on the floating PiP overlay.
    Caption { text: String },
}

#[derive(Subcommand, Debug)]
pub enum PhoneAppCmd {
    /// Open an app by package name or display label on the physical main screen.
    Open { app: String },
}

#[derive(Subcommand, Debug)]
pub enum PhoneClipboardCmd {
    /// Read phone clipboard text.
    Get,
    /// Write text to phone clipboard.
    Set { text: String },
}

fn is_phone_asset(a: &AssetSummary) -> bool {
    matches!(a.host_platform, Some(Platform::Android | Platform::Harmonyos))
        || matches!(a.kind, AssetKind::Phone | AssetKind::Tablet)
}

fn resolve_phone_asset(
    assets: &[AssetSummary],
    query: Option<&str>,
) -> Result<AssetSummary, String> {
    if let Some(raw_q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        let q = raw_q.to_ascii_lowercase();
        if let Some(exact) = assets.iter().find(|a| {
            a.id.eq_ignore_ascii_case(&q)
                || a.name.to_ascii_lowercase() == q
                || (!a.alias.is_empty() && a.alias.to_ascii_lowercase() == q)
                || a.virtual_ip.as_deref() == Some(raw_q)
        }) {
            return Ok(exact.clone());
        }
        if let Some(partial) = assets.iter().find(|a| {
            is_phone_asset(a)
                && (a.name.to_ascii_lowercase().contains(&q)
                    || a.alias.to_ascii_lowercase().contains(&q))
        }) {
            return Ok(partial.clone());
        }
        return Err(format!("未找到目标手机资产 '{raw_q}'"));
    }

    let phones: Vec<&AssetSummary> = assets.iter().filter(|a| is_phone_asset(a)).collect();
    if let Some(online_android) = phones
        .iter()
        .find(|a| a.online && matches!(a.host_platform, Some(Platform::Android)))
    {
        return Ok((*online_android).clone());
    }
    if let Some(online_phone) = phones.iter().find(|a| a.online) {
        return Ok((*online_phone).clone());
    }
    if let Some(any_phone) = phones.first() {
        return Ok((*any_phone).clone());
    }
    Err("当前账号下未找到任何手机资产，请先在手机端 MoraLink 完成入网".into())
}

fn build_action_args(kind: PhoneActionCmd) -> Result<(Value, Option<i32>), String> {
    let display_out: Option<i32>;
    let mut val = match kind {
        PhoneActionCmd::Tap {
            x,
            y,
            display,
            long_press,
        } => {
            display_out = display;
            let mut obj = json!({
                "operation": if long_press { "long_press" } else { "tap" },
                "x": x,
                "y": y,
            });
            if let Some(did) = display {
                obj["displayId"] = json!(did);
            }
            obj
        }
        PhoneActionCmd::Click {
            target,
            display,
            long_press,
        } => {
            display_out = display;
            let mut obj = json!({
                "operation": if long_press { "long_press" } else { "click" },
            });
            if target.starts_with('n')
                && target.len() > 1
                && target[1..].chars().all(|c| c.is_ascii_digit())
            {
                obj["target"] = json!(target);
            } else {
                obj["text"] = json!(target);
            }
            if let Some(did) = display {
                obj["displayId"] = json!(did);
            }
            obj
        }
        PhoneActionCmd::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
            display,
        } => {
            display_out = display;
            let mut obj = json!({
                "operation": "swipe",
                "x1": x1,
                "y1": y1,
                "x2": x2,
                "y2": y2,
                "durationMs": duration_ms,
            });
            if let Some(did) = display {
                obj["displayId"] = json!(did);
            }
            obj
        }
        PhoneActionCmd::Scroll { direction, display } => {
            display_out = display;
            let mut obj = json!({
                "operation": "scroll",
                "direction": direction,
            });
            if let Some(did) = display {
                obj["displayId"] = json!(did);
            }
            obj
        }
        PhoneActionCmd::Type {
            text,
            target,
            clear,
            submit,
            display,
        } => {
            display_out = display;
            let mut obj = json!({
                "operation": "type",
                "text": text,
                "clear": clear,
                "submit": submit,
            });
            if let Some(t) = target {
                obj["target"] = json!(t);
            }
            if let Some(did) = display {
                obj["displayId"] = json!(did);
            }
            obj
        }
        PhoneActionCmd::Key { name, display } => {
            display_out = display;
            let op = match name.as_str() {
                "quick-settings" => "quick_settings",
                "volume-up" => "volume_up",
                "volume-down" => "volume_down",
                other => other,
            };
            let mut obj = json!({ "operation": op });
            if let Some(did) = display {
                obj["displayId"] = json!(did);
            }
            obj
        }
        PhoneActionCmd::Raw { json: raw } => {
            let parsed: Value =
                serde_json::from_str(&raw).map_err(|e| format!("action JSON 解析失败: {e}"))?;
            display_out = parsed
                .get("displayId")
                .or_else(|| parsed.get("display_id"))
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok());
            parsed
        }
    };
    if !val.is_object() {
        return Err("action 参数必须是 JSON 对象".into());
    }
    if val.get("operation").is_none()
        && let Some(act) = val.get("action").cloned()
    {
        val["operation"] = act;
    }
    Ok((val, display_out))
}

fn extract_and_optionally_save_image(
    result: &mut Value,
    save_path: Option<&Path>,
    omit_image: bool,
) -> Result<(), String> {
    let Some(obj) = result.as_object_mut() else {
        return Ok(());
    };
    let raw_b64 = obj
        .get("imageBase64")
        .or_else(|| obj.get("image_b64"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            obj.get("dataUrl")
                .and_then(Value::as_str)
                .and_then(|s| s.split_once(',').map(|(_, b64)| b64.to_string()))
        });

    if let Some(path) = save_path {
        if let Some(b64) = raw_b64.as_deref() {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .map_err(|e| format!("解码截图 base64 失败: {e}"))?;
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建截图目录失败: {e}"))?;
            }
            std::fs::write(path, &bytes)
                .map_err(|e| format!("写入截图文件失败 ({}): {e}", path.display()))?;
            let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            obj.insert(
                "savedPath".to_string(),
                Value::String(resolved.to_string_lossy().into_owned()),
            );
            obj.insert("savedBytes".to_string(), json!(bytes.len()));
            obj.remove("imageBase64");
            obj.remove("image_b64");
            obj.remove("dataUrl");
        }
    } else if omit_image {
        obj.remove("imageBase64");
        obj.remove("image_b64");
        obj.remove("dataUrl");
    }
    Ok(())
}

async fn try_boost_phone(
    http: &HttpControlClient,
    access_key: &str,
    asset: &AssetSummary,
    ai: bool,
) -> Value {
    // 1) First ask the phone itself to self-boost via Shizuku or Root (zero ADB / cross-WAN capable).
    if let Ok(resp) = http
        .invoke_asset(
            access_key,
            &asset.id,
            "android.shell.boost",
            json!({}),
            None,
            8_000,
            ai,
        )
        .await
        && resp.ok
        && let Some(res) = resp.result
        && (res.get("running").and_then(Value::as_bool) == Some(true)
            || res.get("ok").and_then(Value::as_bool) == Some(true))
    {
        return json!({
            "ok": true,
            "via": "on_device",
            "result": res,
        });
    }

    // 2) Fallback: opportunistic local USB/wireless ADB boost.
    let mut hosts = Vec::new();
    if let Some(vip) = asset.virtual_ip.as_deref() {
        hosts.push(vip.to_string());
    }
    let report = maybe_boost_android_shell_host_async(
        asset.id.clone(),
        hosts,
        Some(asset.name.clone()),
        false,
        Duration::from_secs(6),
    )
    .await;
    json!({
        "ok": report.is_ready(),
        "via": "local_adb",
        "report": report,
    })
}

#[allow(clippy::too_many_arguments)]
async fn invoke_with_optional_boost(
    http: &HttpControlClient,
    access_key: &str,
    asset: &AssetSummary,
    action: &str,
    params: Value,
    virtual_display: Option<i32>,
    timeout_ms: u64,
    ai: bool,
    allow_boost: bool,
) -> Result<astmora_control_proto::ActionInvokeResponse, Box<dyn std::error::Error>> {
    let resp = http
        .invoke_asset(
            access_key,
            &asset.id,
            action,
            params.clone(),
            virtual_display,
            timeout_ms,
            ai,
        )
        .await?;
    if !resp.ok
        && allow_boost
        && let Some(err_str) = resp.error.as_deref()
        && response_needs_android_shell_boost(err_str.as_bytes())
    {
        let boost = try_boost_phone(http, access_key, asset, ai).await;
        if boost.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(http
                .invoke_asset(
                    access_key,
                    &asset.id,
                    action,
                    params,
                    virtual_display,
                    timeout_ms,
                    ai,
                )
                .await?);
        }
    }
    Ok(resp)
}

fn detect_local_console_url() -> Option<String> {
    let mut candidates = vec![default_unified_state_dir()];
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let h = PathBuf::from(home);
        candidates.push(h.join(".local/share/astmora-link/node"));
        candidates.push(h.join(".local/share/astmora-link"));
    }
    for dir in candidates {
        let path = dir.join("local_console.json");
        if let Ok(bytes) = std::fs::read(&path)
            && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
            && let Some(url) = val.get("url").and_then(Value::as_str)
            && !url.trim().is_empty()
        {
            return Some(url.trim_end_matches('/').to_string());
        }
    }
    None
}

const PHONE_ASSETS_CACHE_TTL_SECS: u64 = 300;

#[derive(serde::Serialize, serde::Deserialize)]
struct PhoneAssetsCache {
    server_url: String,
    fetched_at: u64,
    assets: Vec<AssetSummary>,
}

fn phone_assets_cache_path() -> Option<PathBuf> {
    let base = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .map(|h| h.join(".moralink"))
        .unwrap_or_else(default_unified_state_dir);
    Some(base.join("phone_assets_cache.json"))
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load_cached_phone_assets(server_url: &str) -> Option<Vec<AssetSummary>> {
    let path = phone_assets_cache_path()?;
    let bytes = std::fs::read(&path).ok()?;
    let cache: PhoneAssetsCache = serde_json::from_slice(&bytes).ok()?;
    if cache.server_url.trim_end_matches('/') != server_url.trim_end_matches('/') {
        return None;
    }
    if now_unix_secs().saturating_sub(cache.fetched_at) > PHONE_ASSETS_CACHE_TTL_SECS {
        return None;
    }
    if cache.assets.is_empty() {
        return None;
    }
    Some(cache.assets)
}

fn save_cached_phone_assets(server_url: &str, assets: &[AssetSummary]) {
    let Some(path) = phone_assets_cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let phones: Vec<AssetSummary> = assets
        .iter()
        .filter(|a| is_phone_asset(a))
        .cloned()
        .collect();
    let payload = PhoneAssetsCache {
        server_url: server_url.trim_end_matches('/').to_string(),
        fetched_at: now_unix_secs(),
        assets: phones,
    };
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = std::fs::write(&path, bytes);
    }
}

pub async fn run_phone_command(
    http: &HttpControlClient,
    access_key: &str,
    args: PhoneArgs,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let server_url = http.base_url().to_string();

    if matches!(args.cmd, PhoneSubCmd::Devices) {
        let assets = http.list_assets(access_key).await?;
        save_cached_phone_assets(&server_url, &assets);
        let phones: Vec<Value> = assets
            .iter()
            .filter(|a| is_phone_asset(a))
            .map(|a| {
                json!({
                    "id": a.id,
                    "name": a.name,
                    "alias": a.alias,
                    "online": a.online,
                    "platform": a.host_platform,
                    "virtual_ip": a.virtual_ip,
                    "host_node_id": a.host_node_id,
                })
            })
            .collect();
        print_value(&json!({ "ok": true, "devices": phones }), pretty);
        return Ok(());
    }

    let (asset, used_cache) = if let Some(cached) = load_cached_phone_assets(&server_url)
        && let Ok(found) = resolve_phone_asset(&cached, args.device.as_deref())
    {
        (found, true)
    } else {
        let assets = http.list_assets(access_key).await?;
        save_cached_phone_assets(&server_url, &assets);
        let found = resolve_phone_asset(&assets, args.device.as_deref())
            .map_err(std::io::Error::other)?;
        (found, false)
    };
    let ai = args.ai;
    let timeout_ms = args.timeout_ms.clamp(1_000, 120_000);
    let allow_boost = !args.no_boost;

    match args.cmd {
        PhoneSubCmd::Devices => unreachable!(),
        PhoneSubCmd::Boost => {
            let out = try_boost_phone(http, access_key, &asset, ai).await;
            print_value(
                &json!({
                    "ok": out.get("ok").and_then(Value::as_bool).unwrap_or(false),
                    "device": asset.name,
                    "asset_id": asset.id,
                    "boost": out,
                }),
                pretty,
            );
            return Ok(());
        }
        PhoneSubCmd::StreamUrl { port } => {
            let server_base = http.base_url().trim_end_matches('/');
            let local_base = detect_local_console_url();
            let port_q = port
                .map(|p| format!("&stream_port={p}"))
                .unwrap_or_default();
            let remote_url = format!("{server_base}/?open_asset={}{port_q}", asset.id);
            let local_url = local_base
                .as_deref()
                .map(|b| format!("{b}/?open_asset={}{port_q}", asset.id));
            print_value(
                &json!({
                    "ok": true,
                    "device": asset.name,
                    "asset_id": asset.id,
                    "port": port.unwrap_or(astmora_control_proto::DEFAULT_STREAM_UDP_PORT),
                    "url": local_url.clone().unwrap_or_else(|| remote_url.clone()),
                    "local_url": local_url,
                    "remote_url": remote_url,
                }),
                pretty,
            );
            return Ok(());
        }
        PhoneSubCmd::Virtual {
            kind:
                PhoneVirtualCmd::Open {
                    app,
                    pip,
                    no_pip,
                    unmute,
                    pip_size,
                    watch_only,
                    caption,
                },
        } => {
            let show_pip = !no_pip;
            let mute_audio = !unmute;
            let mut open_resp = invoke_with_optional_boost(
                http,
                access_key,
                &asset,
                "virtual.open",
                json!({ "app": app, "pip": show_pip, "mute": mute_audio }),
                None,
                timeout_ms,
                ai,
                allow_boost,
            )
            .await?;

            // ShellHostMain auto-shows PiP when `pip: true`; only send an explicit `virtual.pip` RPC
            // if custom PiP options were passed (or `--pip` was explicitly requested to wait for status).
            let need_pip_rpc = show_pip
                && (pip || pip_size.is_some() || watch_only || caption.is_some());
            if need_pip_rpc && open_resp.ok {
                let (did, port, pkg, label, width, height) = open_resp
                    .result
                    .as_ref()
                    .map(|r| {
                        (
                            r.get("displayId")
                                .or_else(|| r.get("display_id"))
                                .and_then(Value::as_i64),
                            r.get("port").and_then(Value::as_i64),
                            r.get("pkg").and_then(Value::as_str).map(str::to_string),
                            r.get("label").and_then(Value::as_str).map(str::to_string),
                            r.get("width").and_then(Value::as_i64),
                            r.get("height").and_then(Value::as_i64),
                        )
                    })
                    .unwrap_or((None, None, None, None, None, None));

                let mut pip_args = json!({
                    "action": "show",
                    "interactive": !watch_only,
                });
                if let Some(d) = did {
                    pip_args["displayId"] = json!(d);
                }
                if let Some(p) = port {
                    pip_args["port"] = json!(p);
                }
                if let Some(p) = pkg {
                    pip_args["pkg"] = json!(p);
                }
                if let Some(l) = label {
                    pip_args["label"] = json!(l);
                }
                if let Some(w) = width {
                    pip_args["width"] = json!(w);
                }
                if let Some(h) = height {
                    pip_args["height"] = json!(h);
                }
                if let Some(sz) = pip_size {
                    pip_args["size"] = json!(sz);
                }
                if let Some(c) = caption {
                    pip_args["caption"] = json!(c);
                }

                let vdid = did.and_then(|d| i32::try_from(d).ok());
                if let Ok(pip_resp) = http
                    .invoke_asset(
                        access_key,
                        &asset.id,
                        "virtual.pip",
                        pip_args,
                        vdid,
                        timeout_ms,
                        ai,
                    )
                    .await
                    && let Some(inner) = open_resp.result.as_mut().and_then(Value::as_object_mut)
                {
                    inner.insert(
                        "pip".to_string(),
                        pip_resp
                            .result
                            .unwrap_or_else(|| json!({ "ok": pip_resp.ok, "error": pip_resp.error })),
                    );
                }
            }

            print_value(
                &json!({
                    "ok": open_resp.ok,
                    "device": asset.name,
                    "asset_id": asset.id,
                    "result": open_resp.result,
                    "error": open_resp.error,
                    "duration_ms": open_resp.duration_ms,
                }),
                pretty,
            );
            return Ok(());
        }
        other => {
            let mut save_path: Option<PathBuf> = None;
            let mut omit_image = false;
            let (action, params, vdisplay): (&str, Value, Option<i32>) = match other {
                PhoneSubCmd::Status => ("device.status", json!({}), None),
                PhoneSubCmd::Snapshot { display, limit } => {
                    let mut p = json!({ "limit": limit });
                    if let Some(d) = display {
                        p["displayId"] = json!(d);
                    }
                    ("ui.snapshot", p, display)
                }
                PhoneSubCmd::Screen {
                    display,
                    save,
                    line_limit,
                    max_edge,
                    quality,
                    omit_image: omit,
                } => {
                    save_path = save;
                    omit_image = omit;
                    let mut p = json!({
                        "lineLimit": line_limit,
                        "maxLongEdge": max_edge,
                        "quality": quality,
                    });
                    if omit && save_path.is_none() {
                        p["omitImage"] = json!(true);
                    }
                    if let Some(d) = display {
                        p["displayId"] = json!(d);
                    }
                    ("ui.screen", p, display)
                }
                PhoneSubCmd::Capture {
                    display,
                    save,
                    max_edge,
                    quality,
                    omit_image: omit,
                } => {
                    save_path = save;
                    omit_image = omit;
                    let mut p = json!({
                        "maxLongEdge": max_edge,
                        "quality": quality,
                    });
                    if omit && save_path.is_none() {
                        p["omitImage"] = json!(true);
                    }
                    if let Some(d) = display {
                        p["displayId"] = json!(d);
                    }
                    ("ui.capture", p, display)
                }
                PhoneSubCmd::Action { kind } => {
                    let (p, did) = build_action_args(kind).map_err(std::io::Error::other)?;
                    ("ui.action", p, did)
                }
                PhoneSubCmd::Steps { json: raw, display } => {
                    let parsed: Value = serde_json::from_str(&raw)?;
                    let mut p = if parsed.is_array() {
                        json!({ "steps": parsed })
                    } else if parsed.is_object() {
                        parsed
                    } else {
                        return Err("steps 必须是 JSON 数组或对象".into());
                    };
                    if let Some(d) = display {
                        p["displayId"] = json!(d);
                    }
                    ("ui.steps", p, display)
                }
                PhoneSubCmd::Virtual { kind } => match kind {
                    PhoneVirtualCmd::Open { .. } => unreachable!(),
                    PhoneVirtualCmd::Mute {
                        state,
                        display,
                        app,
                    } => {
                        let mut p = json!({ "muted": state == "on" });
                        if let Some(d) = display {
                            p["displayId"] = json!(d);
                        }
                        if let Some(a) = app {
                            p["app"] = json!(a);
                        }
                        ("android.rpc", json!({ "cmd": "virtual.mute", "arguments": p }), display)
                    }
                    PhoneVirtualCmd::Pip { kind: pip_kind } => {
                        let (p, did) = match pip_kind {
                            PhoneVirtualPipCmd::Show {
                                display,
                                app,
                                size,
                                width_dp,
                                height_dp,
                                watch_only,
                                caption,
                            } => {
                                let mut obj = json!({
                                    "action": "show",
                                    "interactive": !watch_only,
                                });
                                if let Some(d) = display {
                                    obj["displayId"] = json!(d);
                                }
                                if let Some(a) = app {
                                    obj["app"] = json!(a);
                                }
                                if let Some(s) = size {
                                    obj["size"] = json!(s);
                                }
                                if let Some(w) = width_dp {
                                    obj["widthDp"] = json!(w);
                                }
                                if let Some(h) = height_dp {
                                    obj["heightDp"] = json!(h);
                                }
                                if let Some(c) = caption {
                                    obj["caption"] = json!(c);
                                }
                                (obj, display)
                            }
                            PhoneVirtualPipCmd::Hide => (json!({ "action": "hide" }), None),
                            PhoneVirtualPipCmd::Dock { side } => {
                                let mut obj = json!({ "action": "dock" });
                                if let Some(s) = side {
                                    obj["side"] = json!(s);
                                }
                                (obj, None)
                            }
                            PhoneVirtualPipCmd::Undock => (json!({ "action": "undock" }), None),
                            PhoneVirtualPipCmd::Toggle { display, app, size } => {
                                let mut obj = json!({ "action": "toggle" });
                                if let Some(d) = display {
                                    obj["displayId"] = json!(d);
                                }
                                if let Some(a) = app {
                                    obj["app"] = json!(a);
                                }
                                if let Some(s) = size {
                                    obj["size"] = json!(s);
                                }
                                (obj, display)
                            }
                            PhoneVirtualPipCmd::Status => (json!({ "action": "status" }), None),
                            PhoneVirtualPipCmd::Caption { text } => {
                                (json!({ "action": "caption", "caption": text }), None)
                            }
                        };
                        ("virtual.pip", p, did)
                    }
                    PhoneVirtualCmd::DetachTop => {
                        ("android.open_app", json!({ "detach_top": true }), None)
                    }
                    PhoneVirtualCmd::List => ("virtual.list", json!({}), None),
                    PhoneVirtualCmd::Show { app, display } => {
                        let mut p = json!({ "app": app });
                        if let Some(d) = display {
                            p["displayId"] = json!(d);
                        }
                        ("virtual.show", p, display)
                    }
                    PhoneVirtualCmd::Close { app, display } => {
                        let app_str = app.unwrap_or_default();
                        if app_str.trim().is_empty() && display.is_none() {
                            return Err("virtual close 需要提供 <APP>（或 `all`）或 `--display <ID>`".into());
                        }
                        let mut p = json!({ "app": app_str });
                        if let Some(d) = display {
                            p["displayId"] = json!(d);
                        }
                        ("virtual.close", p, display)
                    }
                    PhoneVirtualCmd::Resize {
                        width,
                        height,
                        display,
                        app,
                    } => {
                        let mut p = json!({ "width": width, "height": height });
                        if let Some(d) = display {
                            p["displayId"] = json!(d);
                        }
                        if let Some(a) = app {
                            p["app"] = json!(a);
                        }
                        ("virtual.resize", p, display)
                    }
                },
                PhoneSubCmd::Power { state } => {
                    ("android.display.power", json!({ "on": state == "on" }), None)
                }
                PhoneSubCmd::Apps => ("android.apps", json!({}), None),
                PhoneSubCmd::App { kind } => match kind {
                    PhoneAppCmd::Open { app } => {
                        let mut p = json!({});
                        if app.contains('.') && !app.contains(' ') {
                            p["package"] = json!(app);
                        } else {
                            p["label"] = json!(app);
                        }
                        ("app.open", p, None)
                    }
                },
                PhoneSubCmd::Url { url } => ("url.open", json!({ "url": url }), None),
                PhoneSubCmd::Clipboard { kind } => match kind {
                    PhoneClipboardCmd::Get => ("clipboard.get", json!({}), None),
                    PhoneClipboardCmd::Set { text } => {
                        ("clipboard.set", json!({ "text": text }), None)
                    }
                },
                PhoneSubCmd::Alarm {
                    hour,
                    minute,
                    message,
                } => (
                    "alarm.set",
                    json!({ "hour": hour, "minute": minute, "message": message }),
                    None,
                ),
                PhoneSubCmd::Timer { seconds, message } => (
                    "timer.set",
                    json!({ "seconds": seconds, "message": message }),
                    None,
                ),
                PhoneSubCmd::Reminder { title, minutes } => {
                    let mut p = json!({ "title": title });
                    if let Some(m) = minutes {
                        p["minutes"] = json!(m);
                    }
                    ("reminder.set", p, None)
                }
                PhoneSubCmd::Volume { level, stream } => (
                    "volume.set",
                    json!({ "level": level.min(100), "stream": stream }),
                    None,
                ),
                PhoneSubCmd::Brightness { level } => {
                    ("brightness.set", json!({ "level": level.min(100) }), None)
                }
                PhoneSubCmd::Torch { state } => {
                    ("torch.set", json!({ "enabled": state == "on" }), None)
                }
                PhoneSubCmd::Notify { title, body } => (
                    "notification.post",
                    json!({ "title": title, "body": body }),
                    None,
                ),
                PhoneSubCmd::Rpc {
                    command,
                    args: raw,
                    display,
                } => {
                    let mut parsed: Value = serde_json::from_str(&raw)?;
                    if let Some(d) = display
                        && let Some(obj) = parsed.as_object_mut()
                    {
                        obj.entry("displayId".to_string()).or_insert_with(|| json!(d));
                    }
                    (
                        "android.rpc",
                        json!({ "cmd": command, "arguments": parsed }),
                        display,
                    )
                }
                PhoneSubCmd::Devices | PhoneSubCmd::Boost | PhoneSubCmd::StreamUrl { .. } => {
                    unreachable!()
                }
            };

            let mut active_asset = asset;
            let mut resp = match invoke_with_optional_boost(
                http,
                access_key,
                &active_asset,
                action,
                params.clone(),
                vdisplay,
                timeout_ms,
                ai,
                allow_boost,
            )
            .await
            {
                Ok(r) => r,
                Err(first_err) if used_cache => {
                    // Refresh stale phone cache once on transport/404 failure and retry.
                    let fresh_assets = http.list_assets(access_key).await?;
                    save_cached_phone_assets(&server_url, &fresh_assets);
                    let refreshed = resolve_phone_asset(&fresh_assets, args.device.as_deref())
                        .map_err(|_| first_err)?;
                    active_asset = refreshed;
                    invoke_with_optional_boost(
                        http,
                        access_key,
                        &active_asset,
                        action,
                        params,
                        vdisplay,
                        timeout_ms,
                        ai,
                        allow_boost,
                    )
                    .await?
                }
                Err(e) => return Err(e),
            };

            if (save_path.is_some() || omit_image)
                && let Some(res) = resp.result.as_mut()
            {
                extract_and_optionally_save_image(res, save_path.as_deref(), omit_image)
                    .map_err(std::io::Error::other)?;
            }

            print_value(
                &json!({
                    "ok": resp.ok,
                    "device": active_asset.name,
                    "asset_id": active_asset.id,
                    "result": resp.result,
                    "error": resp.error,
                    "duration_ms": resp.duration_ms,
                }),
                pretty,
            );
        }
    }

    Ok(())
}

fn print_value(val: &Value, pretty: bool) {
    let text = if pretty {
        serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
    } else {
        val.to_string()
    };
    println!("{text}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_distinguishes_short_id_from_text() {
        let (node, did) = build_action_args(PhoneActionCmd::Click {
            target: "n12".into(),
            display: Some(3),
            long_press: false,
        })
        .unwrap();
        assert_eq!(did, Some(3));
        assert_eq!(node["target"], "n12");
        assert_eq!(node["displayId"], 3);
        assert!(node.get("text").is_none());

        let (txt, did2) = build_action_args(PhoneActionCmd::Click {
            target: "发送".into(),
            display: None,
            long_press: true,
        })
        .unwrap();
        assert_eq!(did2, None);
        assert_eq!(txt["operation"], "long_press");
        assert_eq!(txt["text"], "发送");
        assert!(txt.get("target").is_none());
    }

    #[test]
    fn screen_save_strips_base64() {
        let tmp = std::env::temp_dir().join("moralink_phone_test_shot.jpg");
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xfftest");
        let mut val = json!({
            "ok": true,
            "imageBase64": b64,
            "ocrText": "hello"
        });
        extract_and_optionally_save_image(&mut val, Some(&tmp), false).unwrap();
        assert!(val.get("imageBase64").is_none());
        assert_eq!(val["savedBytes"], 7);
        assert!(tmp.is_file());
        let _ = std::fs::remove_file(tmp);
    }
}

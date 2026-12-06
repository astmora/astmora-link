//! Desktop GUI control CLI subcommands (`moralink desktop ...`) for Linux & Windows nodes.
//!
//! Wraps the declarative control-plane actions (`desktop.status`, `screen.capture`, `ui.snapshot`,
//! `ui.action`, `input.action`, `clipboard.get`, `clipboard.set`) into typed, AI- and human-friendly
//! subcommands without manual JSON quoting.

use crate::client::HttpControlClient;
use astmora_control_proto::{AssetKind, AssetSummary};
use base64::Engine;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Args, Debug)]
pub struct DesktopArgs {
    /// Target desktop/server asset ID, name, or alias (env: ASTMORA_DESKTOP; auto-picks if only 1 online desktop exists).
    #[arg(short = 'd', long = "device", env = "ASTMORA_DESKTOP", global = true)]
    pub device: Option<String>,

    /// Mark call as AI automation (enforces target node's `--allow-ai` & human-takeover guardrails; env: ASTMORA_AI).
    #[arg(long, env = "ASTMORA_AI", default_value_t = false, global = true)]
    pub ai: bool,

    /// Per-action execution timeout in milliseconds.
    #[arg(long, default_value_t = 25_000, global = true)]
    pub timeout_ms: u64,

    #[command(subcommand)]
    pub cmd: DesktopSubCmd,
}

#[derive(Subcommand, Debug)]
pub enum DesktopSubCmd {
    /// Inspect desktop display geometry, node health, and human-takeover lock status.
    Status,
    /// Capture desktop screenshot (optionally saving to a local file and omitting base64 from stdout).
    Screen {
        #[arg(long)]
        save: Option<PathBuf>,
        #[arg(long, default_value_t = 1280)]
        max_edge: u32,
        #[arg(long, default_value_t = 78)]
        quality: u32,
        #[arg(long)]
        omit_image: bool,
    },
    /// Inspect or click semantic UI Automation elements (Windows UIA).
    Ui {
        #[command(subcommand)]
        sub: DesktopUiCmd,
    },
    /// Inject text, hotkeys, or mouse pointer clicks.
    Input {
        #[command(subcommand)]
        sub: DesktopInputCmd,
    },
    /// Read or write remote desktop clipboard.
    Clipboard {
        #[command(subcommand)]
        sub: DesktopClipboardCmd,
    },
}

#[derive(Subcommand, Debug)]
pub enum DesktopUiCmd {
    /// Read UI Automation semantic tree.
    Snapshot,
    /// Click a UI element by target ID or visible name.
    Click {
        target: String,
    },
    /// Invoke a custom UI Automation operation (`click`, `focus`, `set_value`, etc.).
    Action {
        operation: String,
        target: String,
        #[arg(long)]
        value: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum DesktopInputCmd {
    /// Type Unicode text (optionally pressing Enter afterwards).
    Text {
        text: String,
        #[arg(long)]
        submit: bool,
    },
    /// Send a keyboard hotkey chord (e.g. `ctrl+s`, `alt+tab`, `enter`).
    Hotkey {
        key: String,
    },
    /// Click at absolute screen pixel coordinates `(x, y)`.
    Click {
        x: i32,
        y: i32,
        #[arg(long, default_value = "left")]
        button: String,
        #[arg(long)]
        double: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum DesktopClipboardCmd {
    /// Read current remote clipboard text.
    Get,
    /// Write text to remote clipboard.
    Set {
        text: String,
    },
}

fn is_desktop_like(a: &AssetSummary) -> bool {
    a.is_primary_node
        && matches!(
            a.kind,
            AssetKind::Desktop | AssetKind::Server | AssetKind::Edge
        )
}

fn resolve_desktop_asset<'a>(
    assets: &'a [AssetSummary],
    query: Option<&str>,
) -> Result<&'a AssetSummary, String> {
    if let Some(raw) = query.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = assets.iter().find(|a| a.id == raw) {
            return Ok(found);
        }
        let matches: Vec<&AssetSummary> = assets
            .iter()
            .filter(|a| {
                a.name.eq_ignore_ascii_case(raw)
                    || (!a.alias.is_empty() && a.alias.eq_ignore_ascii_case(raw))
            })
            .collect();
        return match matches.len() {
            1 => Ok(matches[0]),
            0 => Err(format!("未找到桌面/节点资产 `{raw}`")),
            _ => Err(format!(
                "桌面资产 `{raw}` 存在多个匹配：{}，请用资产 ID 精确指定",
                matches
                    .iter()
                    .map(|a| format!("{}({})", a.name, a.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        };
    }

    let online_desktops: Vec<&AssetSummary> = assets
        .iter()
        .filter(|a| a.online && is_desktop_like(a))
        .collect();
    match online_desktops.len() {
        1 => Ok(online_desktops[0]),
        0 => Err("当前没有在线的桌面/节点资产，请使用 `-d <asset>` 指定目标".to_owned()),
        _ => Err(format!(
            "检测到多台在线桌面/节点（{}），请通过 `-d <asset>` 或位置参数指定目标",
            online_desktops
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

pub async fn run_desktop_command(
    http: &HttpControlClient,
    access_key: &str,
    args: DesktopArgs,
    pretty: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let assets = http.list_assets(access_key).await?;
    let target = resolve_desktop_asset(&assets, args.device.as_deref())
        .map_err(std::io::Error::other)?;

    let (action, params, save_path, omit_image): (&str, Value, Option<PathBuf>, bool) =
        match args.cmd {
            DesktopSubCmd::Status => ("desktop.status", json!({}), None, false),
            DesktopSubCmd::Screen {
                save,
                max_edge,
                quality,
                omit_image,
            } => (
                "screen.capture",
                json!({
                    "max_long_edge": max_edge,
                    "quality": quality,
                }),
                save,
                omit_image,
            ),
            DesktopSubCmd::Ui { sub } => match sub {
                DesktopUiCmd::Snapshot => ("ui.snapshot", json!({}), None, false),
                DesktopUiCmd::Click { target } => (
                    "ui.action",
                    json!({ "operation": "click", "target": target }),
                    None,
                    false,
                ),
                DesktopUiCmd::Action {
                    operation,
                    target,
                    value,
                } => {
                    let mut obj = json!({ "operation": operation, "target": target });
                    if let Some(v) = value {
                        obj["value"] = Value::String(v);
                    }
                    ("ui.action", obj, None, false)
                }
            },
            DesktopSubCmd::Input { sub } => match sub {
                DesktopInputCmd::Text { text, submit } => (
                    "input.action",
                    json!({ "kind": "text", "text": text, "submit": submit }),
                    None,
                    false,
                ),
                DesktopInputCmd::Hotkey { key } => (
                    "input.action",
                    json!({ "kind": "hotkey", "key": key }),
                    None,
                    false,
                ),
                DesktopInputCmd::Click {
                    x,
                    y,
                    button,
                    double,
                } => (
                    "input.action",
                    json!({
                        "kind": if double { "double_click" } else { "click" },
                        "x": x,
                        "y": y,
                        "button": button,
                    }),
                    None,
                    false,
                ),
            },
            DesktopSubCmd::Clipboard { sub } => match sub {
                DesktopClipboardCmd::Get => ("clipboard.get", json!({}), None, false),
                DesktopClipboardCmd::Set { text } => {
                    ("clipboard.set", json!({ "text": text }), None, false)
                }
            },
        };

    let mut resp = http
        .invoke_asset(
            access_key,
            &target.id,
            action,
            params,
            None,
            args.timeout_ms,
            args.ai,
        )
        .await?;

    if save_path.is_some() || omit_image {
        let mut saved_to: Option<String> = None;
        if let Some(obj) = resp.result.as_mut().and_then(Value::as_object_mut) {
            let b64_key = [
                "image_b64",
                "image_base64",
                "jpeg_base64",
                "png_base64",
                "screenshot_base64",
                "image",
            ]
            .into_iter()
            .find(|k| obj.get(*k).and_then(Value::as_str).is_some());

            if let Some(k) = b64_key {
                if let Some(path) = &save_path
                    && let Some(raw_b64) = obj.get(k).and_then(Value::as_str)
                {
                    let stripped = raw_b64
                        .split_once("base64,")
                        .map(|(_, rest)| rest)
                        .unwrap_or(raw_b64);
                    let bytes = base64::engine::general_purpose::STANDARD.decode(stripped)?;
                    if let Some(parent) = path.parent()
                        && !parent.as_os_str().is_empty()
                    {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(path, bytes)?;
                    saved_to = Some(path.to_string_lossy().to_string());
                }
                obj.remove(k);
                if let Some(s) = saved_to {
                    obj.insert("saved_path".to_owned(), Value::String(s));
                }
            }
        }
    }

    let rendered = if pretty {
        serde_json::to_string_pretty(&resp)?
    } else {
        serde_json::to_string(&resp)?
    };
    println!("{rendered}");
    Ok(())
}

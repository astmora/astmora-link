//! Unified panic-safe C-ABI bridge for Android (`ai.astmora.moralink` JNI, `full`/`console`/`node`
//! flavors) and HarmonyOS NEXT (`ai.astmora.moralink` C++ N-API, `EntryAbility` + `VpnExtensionAbility`).

pub mod stream;

use astmora_control_proto::{
    ActionInvokeRequest, ActionSpec, AssetKind, EndpointKind, JoinNodeRequest, LoginRequest,
    Platform, releases_signing_pubkey,
};
use astmora_identity::{
    APP_BUNDLE_ID, Capability, CapabilitySet, HostFingerprint, InboundMode, LocalSovereigntyPolicy,
    NodeId, NodeKeypair, PortProtocol, TargetRule, load_or_create_identity,
};
use astmora_node_core::actions::BoxActionFuture;
use astmora_node_core::remote::host_platform;
use astmora_node_core::{
    ActionExecutor, ActionRegistry, ControllerSession, ExitNetworkConfig, ExitNetworkStatus,
    ExitNetworkUpdate, HttpControlClient, LocalCh1UdpTunnel, NodeConfig, NodeRuntime,
    NodeTunDialer, complete_remote, constant_time_eq, enforce_loopback_guard, parse_bypass_rules,
    proxy_control_plane_api_simple, proxy_ws_asset_acp_to, proxy_ws_ops_to, take_remote,
    validate_proxy_subpath,
};
use astmora_p2p::{ConnectConfig, PeerLink, PeerPathKind};
use astmora_tun::{
    ExitBypassPolicy, PeerTunEntry, RoutePlanRequest, TunRouter, TunRouterConfig, plan_routes,
};
use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get, post};
use axum::serve::ListenerExt;
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use uuid::Uuid;

static BUNDLE_ID_CSTR: &[u8] = b"ai.astmora.moralink\0";
pub use astmora_control_proto::DEFAULT_STREAM_UDP_PORT as ANDROID_STREAM_PORT;

struct AndroidRpcAction {
    spec: ActionSpec,
    cmd: Option<&'static str>,
}

fn inject_virtual_display_arg(params: &Value, virtual_display: Option<i32>) -> Value {
    let mut out = if params.is_object() {
        params.clone()
    } else {
        json!({})
    };
    if let Some(did) = virtual_display
        && let Some(obj) = out.as_object_mut()
        && !obj.contains_key("displayId")
        && !obj.contains_key("display_id")
    {
        obj.insert("displayId".into(), json!(did));
    }
    out
}

fn translate_input_action_to_ui_action(params: &Value, virtual_display: Option<i32>) -> Value {
    let mut out = inject_virtual_display_arg(params, virtual_display);
    let Some(obj) = out.as_object_mut() else {
        return out;
    };
    if obj.contains_key("operation") {
        return out;
    }
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("tap")
        .trim()
        .to_ascii_lowercase();
    match kind.as_str() {
        "button" => {
            let btn = obj
                .get("button")
                .and_then(Value::as_str)
                .unwrap_or("back")
                .trim()
                .to_ascii_lowercase();
            obj.insert("operation".into(), Value::String(btn));
        }
        "text" => {
            obj.insert("operation".into(), Value::String("type".into()));
        }
        "key" => {
            let key = obj
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let op = match key.as_str() {
                "return" | "enter" => "enter",
                "back" | "escape" => "back",
                "home" => "home",
                "recents" => "recents",
                _ => "type",
            };
            obj.insert("operation".into(), Value::String(op.into()));
            if op == "type" && !obj.contains_key("text") {
                if let Some(raw_k) = obj.get("key").and_then(Value::as_str).map(str::to_string) {
                    obj.insert("text".into(), Value::String(raw_k));
                }
            }
        }
        "swipe" | "drag" => {
            obj.insert("operation".into(), Value::String("swipe".into()));
            if !obj.contains_key("x1") {
                if let Some(x) = obj.get("x").cloned() {
                    obj.insert("x1".into(), x);
                }
            }
            if !obj.contains_key("y1") {
                if let Some(y) = obj.get("y").cloned() {
                    obj.insert("y1".into(), y);
                }
            }
        }
        "mouse" => {
            let act = obj
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("click")
                .trim()
                .to_ascii_lowercase();
            if act == "scroll" {
                obj.insert("operation".into(), Value::String("scroll".into()));
                if !obj.contains_key("direction") {
                    let dy = obj.get("dy").and_then(Value::as_i64).unwrap_or(-120);
                    let dir = if dy > 0 { "up" } else { "down" };
                    obj.insert("direction".into(), Value::String(dir.into()));
                }
            } else {
                obj.insert("operation".into(), Value::String("tap".into()));
            }
        }
        _ => {
            obj.insert("operation".into(), Value::String("tap".into()));
        }
    }
    out
}

fn add_compat_fields(fixed_cmd: Option<&str>, parsed: &mut Value) {
    let Some(obj) = parsed.as_object_mut() else {
        return;
    };
    match fixed_cmd {
        Some("screen.capture_compat") => {
            if !obj.contains_key("image_b64") {
                if let Some(b64) = obj.get("imageBase64").cloned() {
                    obj.insert("image_b64".into(), b64);
                }
            }
            if !obj.contains_key("width") {
                if let Some(w) = obj.get("imageWidth").cloned() {
                    obj.insert("width".into(), w);
                }
            }
            if !obj.contains_key("height") {
                if let Some(h) = obj.get("imageHeight").cloned() {
                    obj.insert("height".into(), h);
                }
            }
            if !obj.contains_key("screen_width") {
                if let Some(w) = obj.get("screenWidth").cloned() {
                    obj.insert("screen_width".into(), w);
                }
            }
            if !obj.contains_key("screen_height") {
                if let Some(h) = obj.get("screenHeight").cloned() {
                    obj.insert("screen_height".into(), h);
                }
            }
        }
        Some("ui.snapshot") => {
            if !obj.contains_key("nodes") {
                if let Some(targets) = obj.get("targets").cloned() {
                    obj.insert("nodes".into(), targets);
                }
            }
        }
        _ => {}
    }
}

impl ActionExecutor for AndroidRpcAction {
    fn spec(&self) -> ActionSpec {
        self.spec.clone()
    }

    fn execute<'a>(&'a self, req: &'a ActionInvokeRequest) -> BoxActionFuture<'a> {
        let fixed_cmd = self.cmd;
        let params = req.params.clone();
        let virtual_display = req.virtual_display;
        Box::pin(async move {
            let rpc_body = match fixed_cmd {
                Some("open_app_or_detach") => {
                    if params.get("detach_top").and_then(Value::as_bool) == Some(true) {
                        json!({ "cmd": "detach_top_app" })
                    } else if let Some(pkg) = params
                        .get("pkg")
                        .or_else(|| params.get("app"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        json!({ "cmd": "open_app", "pkg": pkg })
                    } else {
                        return Err("请指定应用包名 pkg 或 detach_top=true".into());
                    }
                }
                Some("screen.capture_compat") => {
                    let mut args = inject_virtual_display_arg(&params, virtual_display);
                    if let Some(obj) = args.as_object_mut()
                        && let Some(edge) = obj.get("max_long_edge").cloned()
                        && !obj.contains_key("maxLongEdge")
                    {
                        obj.insert("maxLongEdge".into(), edge);
                    }
                    json!({ "cmd": "ui.capture", "arguments": args })
                }
                Some("input.action_compat") => {
                    let args = translate_input_action_to_ui_action(&params, virtual_display);
                    json!({ "cmd": "ui.action", "arguments": args })
                }
                Some(cmd) => {
                    let args = inject_virtual_display_arg(&params, virtual_display);
                    json!({ "cmd": cmd, "arguments": args })
                }
                None => {
                    let Some(cmd) = params
                        .get("cmd")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return Err("缺少 RPC 命令字段 cmd".into());
                    };
                    let mut obj = params.clone();
                    if let Some(m) = obj.as_object_mut() {
                        m.insert("cmd".into(), Value::String(cmd.to_string()));
                        if let Some(did) = virtual_display {
                            if let Some(args) = m.get_mut("arguments").and_then(Value::as_object_mut)
                            {
                                if !args.contains_key("displayId") && !args.contains_key("display_id")
                                {
                                    args.insert("displayId".into(), json!(did));
                                }
                            } else if !m.contains_key("displayId") && !m.contains_key("display_id") {
                                m.insert("displayId".into(), json!(did));
                            }
                        }
                    }
                    obj
                }
            };
            let req_line = serde_json::to_string(&rpc_body)
                .map_err(|e| format!("序列化 Android RPC 失败: {e}"))?;
            let raw = tokio::task::spawn_blocking(move || {
                stream::host_session::dispatch_android_rpc(&req_line)
            })
            .await
            .map_err(|e| format!("执行 Android RPC 线程异常: {e}"))??;
            let mut parsed: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("解析 Android RPC 响应 JSON 失败: {e}"))?;
            if parsed.get("ok").and_then(Value::as_bool) == Some(false) {
                let err = parsed
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Android 引擎执行失败");
                return Err(err.to_string());
            }
            add_compat_fields(fixed_cmd, &mut parsed);
            Ok(parsed)
        })
    }
}

fn register_android_actions(actions: &ActionRegistry) {
    if host_platform() == Platform::Harmonyos {
        return;
    }
    let entries: &[(&str, Option<&'static str>, &str, Capability)] = &[
        // Unified Android Agent perception & execution routed through MoraDeviceAgentExecutor
        // (supports isolated VirtualDisplays, floating PiP overlay, gesture animations, ML Kit OCR)
        (
            "device.status",
            Some("device.status"),
            "Inspect Android battery, network, foreground app, accessibility, ShellHost, virtual displays, and PiP status",
            Capability::Observe,
        ),
        (
            "ui.snapshot",
            Some("ui.snapshot"),
            "Read compact Android Accessibility UI tree with shortIds and actionCenter (supports virtual displayId)",
            Capability::Observe,
        ),
        (
            "ui.screen",
            Some("ui.screen"),
            "Capture Android screen + offline Chinese ML Kit OCR + Accessibility clickable target alignment (supports displayId)",
            Capability::Observe,
        ),
        (
            "ui.capture",
            Some("ui.capture"),
            "Capture Android physical or virtual display screenshot with optional Accessibility targets",
            Capability::Observe,
        ),
        (
            "ui.action",
            Some("ui.action"),
            "Execute semantic/coordinate UI action with gesture animations & PiP focus tracking (supports virtual displayId)",
            Capability::Control,
        ),
        (
            "ui.steps",
            Some("ui.steps"),
            "Execute a batch of sequential Android UI actions with gesture visuals (supports virtual displayId)",
            Capability::Control,
        ),
        (
            "screen.capture",
            Some("screen.capture_compat"),
            "Capture Android physical or virtual display screenshot (compatible with Web RemoteControl & Agents)",
            Capability::Observe,
        ),
        (
            "input.action",
            Some("input.action_compat"),
            "Inject Android tap, swipe, key, or text input via MoraDeviceAgentExecutor with gesture animations",
            Capability::Control,
        ),
        (
            "clipboard.get",
            Some("clipboard.get"),
            "Read plain text from Android clipboard",
            Capability::Observe,
        ),
        (
            "clipboard.set",
            Some("clipboard.set"),
            "Write plain text to Android clipboard",
            Capability::Control,
        ),
        (
            "app.open",
            Some("app.open"),
            "Launch an Android app by package or display name on the main screen",
            Capability::Control,
        ),
        (
            "url.open",
            Some("url.open"),
            "Open a URL or DeepLink on the Android device",
            Capability::Control,
        ),
        (
            "volume.set",
            Some("volume.set"),
            "Adjust Android volume stream level (0..100)",
            Capability::Control,
        ),
        (
            "brightness.set",
            Some("brightness.set"),
            "Adjust Android screen brightness (0..100)",
            Capability::Control,
        ),
        (
            "torch.set",
            Some("torch.set"),
            "Toggle Android camera flashlight on or off",
            Capability::Control,
        ),
        (
            "alarm.set",
            Some("alarm.set"),
            "Create a system alarm on the Android device",
            Capability::Control,
        ),
        (
            "timer.set",
            Some("timer.set"),
            "Start a countdown timer on the Android device",
            Capability::Control,
        ),
        (
            "reminder.set",
            Some("reminder.set"),
            "Create a calendar/reminder notification on the Android device",
            Capability::Control,
        ),
        (
            "notification.post",
            Some("notification.post"),
            "Post a system notification on the Android device",
            Capability::Control,
        ),
        // Virtual display & PiP aliases (both `virtual.*` and `android.*`)
        (
            "virtual.list",
            Some("virtual.list"),
            "List active Android virtual-display parallel app sessions",
            Capability::Observe,
        ),
        (
            "virtual.open",
            Some("virtual.open"),
            "Open an Android app by name or package inside an isolated virtual display",
            Capability::Control,
        ),
        (
            "virtual.show",
            Some("virtual.show"),
            "Move a virtual-display app session back to the physical main screen",
            Capability::Control,
        ),
        (
            "virtual.close",
            Some("virtual.close"),
            "Close one or all Android virtual-display app sessions",
            Capability::Control,
        ),
        (
            "virtual.resize",
            Some("virtual.resize"),
            "Resize an active Android virtual-display app session",
            Capability::Control,
        ),
        (
            "virtual.pip",
            Some("virtual.pip"),
            "Show, hide, dock, undock, caption, or query the phone-side VirtualDisplay floating PiP overlay",
            Capability::Control,
        ),
        (
            "headless.run",
            Some("headless.run"),
            "Start an app inside an isolated virtual display (alias for virtual.open)",
            Capability::Control,
        ),
        (
            "headless.show",
            Some("headless.show"),
            "Bring an isolated virtual display app to the main screen",
            Capability::Control,
        ),
        (
            "headless.stop",
            Some("headless.stop"),
            "Stop one or all isolated virtual display sessions",
            Capability::Control,
        ),
        (
            "android.apps",
            Some("list_apps"),
            "List launchable Android apps on this phone for parallel virtual-display app windows",
            Capability::Observe,
        ),
        (
            "android.open_app",
            Some("open_app_or_detach"),
            "Open an app (or detach current foreground app) into an independent virtual-display stream window",
            Capability::Control,
        ),
        (
            "android.virtual.list",
            Some("virtual.list"),
            "List active Android virtual-display parallel app sessions",
            Capability::Observe,
        ),
        (
            "android.virtual.open",
            Some("virtual.open"),
            "Open an Android app by name or package inside a virtual display",
            Capability::Control,
        ),
        (
            "android.virtual.show",
            Some("virtual.show"),
            "Move a virtual-display app session back to the physical main screen",
            Capability::Control,
        ),
        (
            "android.virtual.close",
            Some("virtual.close"),
            "Close one or all Android virtual-display app sessions",
            Capability::Control,
        ),
        (
            "android.virtual.resize",
            Some("virtual.resize"),
            "Resize an active Android virtual-display app session",
            Capability::Control,
        ),
        (
            "android.pip",
            Some("virtual.pip"),
            "Show, hide, dock, undock, or query the phone-side VirtualDisplay floating PiP overlay",
            Capability::Control,
        ),
        (
            "android.display.power",
            Some("display.power"),
            "Turn the physical phone display off or on while streaming (screen-off control)",
            Capability::Control,
        ),
        (
            "android.shell.status",
            Some("shell.status"),
            "Inspect Android Shell privileged engine status (streaming, virtual displays, blanked screen)",
            Capability::Observe,
        ),
        (
            "android.shell.boost",
            Some("shell.boost"),
            "Attempt on-device auto-start of Android Shell privileged engine via Shizuku or Root",
            Capability::Control,
        ),
        (
            "android.rpc",
            None,
            "Dispatch a raw MoraLink Android Shell/Agent JSON RPC command",
            Capability::Control,
        ),
    ];
    for &(name, cmd, desc, required_cap) in entries {
        actions.register(Arc::new(AndroidRpcAction {
            spec: ActionSpec {
                name: name.into(),
                description: desc.into(),
                params_schema: json!({ "type": "object" }),
                dangerous: false,
                required_cap,
            },
            cmd,
        }));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MobileFlavorMode {
    Full,
    Console,
    Node,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MobileStartConfig {
    pub state_dir: PathBuf,
    #[serde(default = "default_mode")]
    pub mode: MobileFlavorMode,
    #[serde(default)]
    pub server_url: Option<String>,
    #[serde(default)]
    pub access_key: Option<String>,
    #[serde(default = "default_node_name")]
    pub node_name: String,
    #[serde(default)]
    pub device_kind: Option<String>,
    #[serde(default)]
    pub host_id_hint: Option<String>,
    #[serde(default)]
    pub inbound_mode: InboundMode,
    #[serde(default)]
    pub allow_ai_agent: bool,
    #[serde(default = "default_true")]
    pub agent_virtual_only: bool,
    #[serde(default)]
    pub start_node_runtime: bool,
}

fn default_mode() -> MobileFlavorMode {
    MobileFlavorMode::Full
}
fn default_node_name() -> String {
    "mobile-node".into()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct VpnFdStartConfig {
    pub local_vip: Ipv4Addr,
    #[serde(default)]
    pub peers: Vec<VpnPeerDto>,
    #[serde(default)]
    pub exit_node: Option<NodeId>,
    #[serde(default)]
    pub bypass: ExitBypassPolicy,
    /// Optional pre-resolved SD-WAN remote subnet routes (`{ cidr, node_id }`) seeded into
    /// `TunRouter` immediately (critical for HarmonyOS isolated VpnExtensionAbility startup).
    #[serde(default)]
    pub subnet_routes: Vec<VpnSubnetRouteDto>,
    /// Canonical IPv4 CIDRs currently installed in the OS VpnService / VpnExtensionAbility tunnel.
    #[serde(default)]
    pub installed_subnet_cidrs: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VpnSubnetRouteDto {
    pub cidr: astmora_tun::Ipv4Cidr,
    pub node_id: NodeId,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VpnPeerDto {
    pub node_id: NodeId,
    pub virtual_ip: Ipv4Addr,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedMobileState {
    #[serde(default)]
    server_url: Option<String>,
    #[serde(default)]
    access_key: Option<String>,
    #[serde(default)]
    node_name: Option<String>,
    #[serde(default)]
    device_kind: Option<String>,
    #[serde(default)]
    virtual_ip: Option<String>,
    #[serde(default)]
    joined: bool,
    #[serde(default)]
    allow_ai_agent: Option<bool>,
    #[serde(default)]
    agent_virtual_only: Option<bool>,
}

struct ActiveCh1Tunnel {
    tunnel: LocalCh1UdpTunnel,
    /// Keeps an on-demand `ControllerSession` (and its `PeerLinkEndpoint` UDP demux task)
    /// alive for the full lifetime of the loopback Ch1 UDP tunnel.
    _session: Option<ControllerSession>,
}

struct SharedMobileState {
    state_dir: PathBuf,
    mode: MobileFlavorMode,
    inbound_mode: InboundMode,
    keys: Arc<NodeKeypair>,
    /// Separate keypair for pre-join `ControllerSession` calls so logging in and controlling
    /// remote hosts before joining does not auto-create a `"controller"` row in `nodes` under
    /// `keys.node_id()` on older Control Servers.
    controller_keys: Arc<NodeKeypair>,
    node_name: RwLock<String>,
    device_kind: RwLock<Option<String>>,
    virtual_ip: RwLock<Option<String>>,
    allow_ai_agent: AtomicBool,
    agent_virtual_only: AtomicBool,
    server_url: RwLock<Option<String>>,
    access_key: RwLock<Option<String>>,
    joined: RwLock<bool>,
    console_token: String,
    console_addr: SocketAddr,
    http_client: std::panic::AssertUnwindSafe<reqwest::Client>,
    node_runtime: RwLock<Option<Arc<NodeRuntime>>>,
    tun_router: Mutex<Option<Arc<TunRouter>>>,
    vpn_exit_routes_installed: AtomicBool,
    vpn_installed_subnets: Mutex<Vec<String>>,
    active_ch1_tunnels: Mutex<std::collections::HashMap<String, ActiveCh1Tunnel>>,
    stopped: Arc<AtomicBool>,
    node_supervisor_started: AtomicBool,
    reconnect_notify: Arc<tokio::sync::Notify>,
    netcap: std::panic::AssertUnwindSafe<Arc<astmora_netcap::NetcapManager>>,
}

/// Reconnect-resilient `TunDialer` backed by the currently active `NodeRuntime`,
/// so keeping the Android `VpnService` TUN fd alive across network roams never leaves
/// `TunRouter` holding a stale `ControlClient`.
struct DynamicMobileTunDialer {
    state: Arc<SharedMobileState>,
    requested_caps: CapabilitySet,
}

impl astmora_tun::TunDialer for DynamicMobileTunDialer {
    fn dial_tun_peer<'a>(
        &'a self,
        dst_node_id: NodeId,
        dst_vip: Ipv4Addr,
    ) -> astmora_tun::router::BoxDialFuture<'a> {
        let state = self.state.clone();
        let caps = self.requested_caps.clone();
        Box::pin(async move {
            let Some(nr) = state.node_runtime.read().unwrap().clone() else {
                return Err("MoraLink 节点正在重连控制面，请稍候".to_string());
            };
            let dialer = NodeTunDialer::new(
                nr.control().clone(),
                nr.endpoint().clone(),
                state.keys.clone(),
                caps,
            )
            .with_exit_manager(nr.exit_manager().clone());
            dialer.dial_tun_peer(dst_node_id, dst_vip).await
        })
    }
}

fn resolve_mobile_proxy_bind() -> Option<SocketAddr> {
    for port in astmora_control_proto::DEFAULT_PROXY_PORT_START
        ..=astmora_control_proto::DEFAULT_PROXY_PORT_END
    {
        let candidate = SocketAddr::from(([127, 0, 0, 1], port));
        if std::net::TcpListener::bind(candidate).is_ok() {
            return Some(candidate);
        }
    }
    Some(SocketAddr::from(([127, 0, 0, 1], 0)))
}

fn spawn_mobile_node_supervisor(
    handle: &tokio::runtime::Handle,
    bg_state: Arc<SharedMobileState>,
    server_url: String,
    node_name: String,
    inbound_mode: InboundMode,
) {
    if bg_state
        .node_supervisor_started
        .swap(true, Ordering::AcqRel)
    {
        return;
    }
    handle.spawn(async move {
        let mut backoff_secs = 2u64;
        while !bg_state.stopped.load(Ordering::Acquire) {
            // If `local_join` already started a live `NodeRuntime`, supervise it first
            // instead of spawning a duplicate control connection.
            let existing_opt = bg_state.node_runtime.read().unwrap().clone();
            if let Some(existing_rt) = existing_opt {
                existing_rt.wait_disconnected().await;
                let mut guard = bg_state.node_runtime.write().unwrap();
                if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &existing_rt)) {
                    *guard = None;
                }
                drop(guard);
                if let Ok(rt) = Arc::try_unwrap(existing_rt) {
                    rt.shutdown();
                }
                if bg_state.stopped.load(Ordering::Acquire) {
                    break;
                }
                backoff_secs = 2;
            }
            let eff_url = bg_state
                .server_url
                .read()
                .unwrap()
                .clone()
                .unwrap_or_else(|| server_url.clone());
            let eff_name = bg_state.node_name.read().unwrap().clone();
            let eff_name = if eff_name.trim().is_empty() {
                node_name.clone()
            } else {
                eff_name
            };
            let policy = mobile_control_policy(
                inbound_mode,
                bg_state.allow_ai_agent.load(Ordering::Acquire),
                bg_state.agent_virtual_only.load(Ordering::Acquire),
            );
            let actions = ActionRegistry::with_defaults(
                bg_state.keys.node_id(),
                eff_name.clone(),
            );
            register_android_actions(&actions);
            let node_cfg = NodeConfig {
                server_url: eff_url,
                node_name: eff_name,
                udp_bind: "0.0.0.0:0".parse().unwrap(),
                local_api_bind: Some("127.0.0.1:0".parse().unwrap()),
                proxy_bind: resolve_mobile_proxy_bind(),
                stream_port: Some(ANDROID_STREAM_PORT),
                native_viewer_supported: false,
                policy,
                heartbeat_secs: 25,
                udp_socket: None,
                system_dns: false,
            };
            match NodeRuntime::start_with_servers_and_extras(
                node_cfg,
                vec![],
                bg_state.keys.clone(),
                actions,
                None,
                None,
                astmora_node_core::runtime::NodeRuntimeExtras {
                    acp_runtime: None,
                    state_dir: Some(bg_state.state_dir.clone()),
                    shared_updater: None,
                    shared_netcap: Some(bg_state.netcap.0.clone()),
                },
            )
            .await
            {
                Ok(runtime) => {
                    backoff_secs = 2;
                    runtime
                        .exit_manager()
                        .attach_store_and_restore(bg_state.state_dir.join("exit_network.json"), None);
                    if let Some(vip) = runtime.control().virtual_ip() {
                        let mut changed = false;
                        {
                            let mut guard = bg_state.virtual_ip.write().unwrap();
                            if guard.as_deref() != Some(vip) {
                                *guard = Some(vip.to_string());
                                changed = true;
                            }
                        }
                        if changed {
                            bg_state.save_persisted();
                        }
                    }
                    if let Some(live_vip) = runtime
                        .control()
                        .virtual_ip()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let changed = {
                            let mut guard = bg_state.virtual_ip.write().unwrap();
                            if guard.as_deref() != Some(live_vip) {
                                *guard = Some(live_vip.to_string());
                                true
                            } else {
                                false
                            }
                        };
                        if changed {
                            bg_state.save_persisted();
                        }
                    }
                    let rt_arc = Arc::new(runtime);
                    if let Some(router) = bg_state.tun_router.lock().unwrap().clone() {
                        rt_arc.attach_tun_router(router);
                    }
                    *bg_state.node_runtime.write().unwrap() = Some(rt_arc.clone());
                    rt_arc.wait_disconnected().await;
                    *bg_state.node_runtime.write().unwrap() = None;
                    if let Ok(rt) = Arc::try_unwrap(rt_arc) {
                        rt.shutdown();
                    }
                }
                Err(_) => {
                    backoff_secs = (backoff_secs + 1).min(8);
                }
            }
            if bg_state.stopped.load(Ordering::Acquire) {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                () = bg_state.reconnect_notify.notified() => {
                    backoff_secs = 1;
                }
            }
        }
        bg_state
            .node_supervisor_started
            .store(false, Ordering::Release);
    });
}

impl SharedMobileState {
    fn save_persisted(&self) {
        let data = PersistedMobileState {
            server_url: self.server_url.read().unwrap().clone(),
            access_key: self.access_key.read().unwrap().clone(),
            node_name: Some(self.node_name.read().unwrap().clone()),
            device_kind: self.device_kind.read().unwrap().clone(),
            virtual_ip: self.virtual_ip.read().unwrap().clone(),
            joined: *self.joined.read().unwrap(),
            allow_ai_agent: Some(self.allow_ai_agent.load(Ordering::Acquire)),
            agent_virtual_only: Some(self.agent_virtual_only.load(Ordering::Acquire)),
        };
        if let Ok(bytes) = serde_json::to_vec_pretty(&data) {
            let _ = std::fs::write(self.state_dir.join("mobile.json"), bytes);
        }
    }

    fn apply_ai_policy(&self, allow_ai: bool, virtual_only: bool) {
        self.allow_ai_agent.store(allow_ai, Ordering::Release);
        self.agent_virtual_only.store(virtual_only, Ordering::Release);
        if let Some(nr) = self.node_runtime.read().unwrap().clone() {
            let policy = mobile_control_policy(self.inbound_mode, allow_ai, virtual_only);
            nr.update_policy(policy);
        }
        self.save_persisted();
    }

    fn current_virtual_ip(&self) -> Option<String> {
        if let Some(nr) = self.node_runtime.read().unwrap().clone()
            && let Some(vip) = nr.control().virtual_ip()
        {
            return Some(vip.to_string());
        }
        self.virtual_ip.read().unwrap().clone()
    }

    fn current_overlay_cidr(&self) -> String {
        if let Some(nr) = self.node_runtime.read().unwrap().clone() {
            return nr.control().overlay_cidr().to_string();
        }
        let (net, pfx) = astmora_p2p::link::overlay_cidr();
        format!("{net}/{pfx}")
    }
}

/// Opaque handle returned across C-ABI to Android JNI / HarmonyOS N-API.
pub struct AstmoraMobileHandle {
    rt: Runtime,
    state: Arc<SharedMobileState>,
    http_task: JoinHandle<()>,
}

#[unsafe(no_mangle)]
pub extern "C" fn astmora_bundle_id() -> *const c_char {
    BUNDLE_ID_CSTR.as_ptr().cast()
}

/// Registers an optional synchronous platform DoH fallback callback for TUN Split DNS
/// (used by Android `ExitDns.exchange` when direct UDP/53 to `223.5.5.5` is blocked).
#[unsafe(no_mangle)]
pub extern "C" fn astmora_set_exit_dns_doh_cb(cb: Option<astmora_tun::DomesticDohCallback>) {
    astmora_tun::set_domestic_doh_callback(cb);
}

/// Verifies a Release Center `LatestReleaseManifest` JSON payload's Ed25519 signature against the
/// pinned `RELEASES_SIGNING_PUBKEY` and validates that `sha256` is a 64-char hex digest.
///
/// # Safety
/// `manifest_json` must be either null or a valid null-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_verify_release_manifest(
    manifest_json: *const c_char,
) -> *mut c_char {
    let result = std::panic::catch_unwind(|| {
        let raw = unsafe { cstr_to_str(manifest_json) }
            .ok_or_else(|| "更新清单 JSON 为空或非有效 UTF-8".to_string())?;
        let manifest: astmora_node_core::LatestReleaseManifest =
            serde_json::from_str(raw).map_err(|e| format!("解析更新清单 JSON 失败: {e}"))?;
        let sha = manifest.sha256.trim();
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("更新清单缺少有效的 64 位 SHA-256 校验值，已拒绝安装".to_string());
        }
        if manifest.signature.trim().is_empty() {
            return Err("更新清单缺少 Ed25519 数字签名，已拒绝安装".to_string());
        }
        astmora_node_core::updater::verify_manifest_signature(
            &manifest,
            releases_signing_pubkey(),
        )?;
        Ok::<Value, String>(json!({
            "ok": true,
            "sha256": sha.to_ascii_lowercase(),
            "version_code": manifest.version_code,
            "version_name": manifest.version_name,
        }))
    });
    json_result_to_cstr(result)
}

/// Plans canonical TUN routes across Desktop / Android / HarmonyOS platform budgets.
///
/// # Safety
/// `req_json` must be either null or a valid null-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_plan_routes_json(req_json: *const c_char) -> *mut c_char {
    let result = std::panic::catch_unwind(|| {
        let raw = unsafe { cstr_to_str(req_json) }
            .ok_or_else(|| "null or invalid UTF-8 route plan request".to_string())?;
        let req: RoutePlanRequest =
            serde_json::from_str(raw).map_err(|e| format!("invalid RoutePlanRequest JSON: {e}"))?;
        let plan = plan_routes(&req).map_err(|e| e.to_string())?;
        Ok::<Value, String>(json!({ "ok": true, "plan": plan }))
    });
    json_result_to_cstr(result)
}

/// Starts the mobile core runtime and local loopback HTTP console server.
///
/// # Safety
/// `cfg_json` must be either null or a valid null-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_start(cfg_json: *const c_char) -> *mut AstmoraMobileHandle {
    let res = std::panic::catch_unwind(|| -> Result<Box<AstmoraMobileHandle>, String> {
        let raw = unsafe { cstr_to_str(cfg_json) }
            .ok_or_else(|| "null or invalid UTF-8 MobileStartConfig".to_string())?;
        let cfg: MobileStartConfig =
            serde_json::from_str(raw).map_err(|e| format!("bad config JSON: {e}"))?;

        std::fs::create_dir_all(&cfg.state_dir).map_err(|e| e.to_string())?;
        let fp = cfg
            .host_id_hint
            .as_deref()
            .and_then(HostFingerprint::from_raw_hint)
            .or_else(HostFingerprint::detect_current);
        let id_path = cfg.state_dir.join("identity.key");
        let loaded = load_or_create_identity(&id_path, fp.as_ref()).map_err(|e| e.to_string())?;
        let keys = Arc::new(loaded.keypair);
        let ctrl_id_path = cfg.state_dir.join("controller_identity.key");
        let controller_keys = Arc::new(
            load_or_create_identity(&ctrl_id_path, fp.as_ref())
                .map(|id| id.keypair)
                .unwrap_or_else(|_| NodeKeypair::generate()),
        );

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;

        let console_token = format!("mob_{}", Uuid::now_v7().simple());

        let (console_addr, listener) = rt.block_on(async {
            let l = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| e.to_string())?;
            let addr = l.local_addr().map_err(|e| e.to_string())?;
            Ok::<_, String>((addr, l))
        })?;

        let persisted: PersistedMobileState = std::fs::read(cfg.state_dir.join("mobile.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();

        let eff_server_url = cfg.server_url.clone().or(persisted.server_url);
        let eff_access_key = cfg.access_key.clone().or(persisted.access_key);
        let eff_node_name = persisted
            .node_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| cfg.node_name.clone());
        let eff_device_kind = cfg
            .device_kind
            .as_deref()
            .and_then(AssetKind::parse)
            .or_else(|| persisted.device_kind.as_deref().and_then(AssetKind::parse))
            .map(|k| k.as_str().to_string());
        let eff_virtual_ip = persisted.virtual_ip.filter(|s| !s.trim().is_empty());
        let eff_joined = persisted.joined || cfg.start_node_runtime;
        let eff_allow_ai = persisted.allow_ai_agent.unwrap_or(cfg.allow_ai_agent);
        let eff_virtual_only = persisted
            .agent_virtual_only
            .unwrap_or(cfg.agent_virtual_only);

        let netcap = astmora_netcap::NetcapManager::new(Some(cfg.state_dir.join("netcap")))
            .or_else(|_| astmora_netcap::NetcapManager::new(None))
            .map_err(|e| format!("netcap init failed: {e}"))?;

        let state = Arc::new(SharedMobileState {
            state_dir: cfg.state_dir.clone(),
            mode: cfg.mode,
            inbound_mode: cfg.inbound_mode,
            keys: keys.clone(),
            controller_keys,
            node_name: RwLock::new(eff_node_name.clone()),
            device_kind: RwLock::new(eff_device_kind),
            virtual_ip: RwLock::new(eff_virtual_ip),
            allow_ai_agent: AtomicBool::new(eff_allow_ai),
            agent_virtual_only: AtomicBool::new(eff_virtual_only),
            server_url: RwLock::new(eff_server_url.clone()),
            access_key: RwLock::new(eff_access_key.clone()),
            joined: RwLock::new(eff_joined),
            console_token,
            console_addr,
            http_client: build_mobile_http_client(),
            node_runtime: RwLock::new(None),
            tun_router: Mutex::new(None),
            vpn_exit_routes_installed: AtomicBool::new(false),
            vpn_installed_subnets: Mutex::new(Vec::new()),
            active_ch1_tunnels: Mutex::new(std::collections::HashMap::new()),
            stopped: Arc::new(AtomicBool::new(false)),
            node_supervisor_started: AtomicBool::new(false),
            reconnect_notify: Arc::new(tokio::sync::Notify::new()),
            netcap: std::panic::AssertUnwindSafe(netcap),
        });

        // Auto-reconnect persisted node runtime in background with resilient supervisor loop.
        if eff_joined
            && cfg.mode != MobileFlavorMode::Console
            && let Some(server_url) = eff_server_url
        {
            spawn_mobile_node_supervisor(
                rt.handle(),
                state.clone(),
                server_url,
                eff_node_name,
                cfg.inbound_mode,
            );
        }

        let router = build_mobile_console_router(state.clone());
        let http_task = rt.spawn(async move {
            let listener = listener.tap_io(|stream| {
                let _ = stream.set_nodelay(true);
            });
            let _ = axum::serve(listener, router).await;
        });

        Ok(Box::new(AstmoraMobileHandle {
            rt,
            state,
            http_task,
        }))
    });

    match res {
        Ok(Ok(boxed)) => Box::into_raw(boxed),
        _ => std::ptr::null_mut(),
    }
}

/// Returns live runtime status JSON including the local loopback console URL and token.
///
/// # Safety
/// `handle` must be either null or a live pointer returned by `astmora_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_status_json(handle: *const AstmoraMobileHandle) -> *mut c_char {
    let result = std::panic::catch_unwind(|| {
        let Some(h) = (unsafe { handle.as_ref() }) else {
            return Err("null handle".to_string());
        };
        let vpn_active = h.state.tun_router.lock().unwrap().is_some();
        let node_rt = h.state.node_runtime.read().unwrap().clone();
        let node_running = node_rt.is_some();
        let virtual_ip = h.state.current_virtual_ip();
        let overlay_cidr = h.state.current_overlay_cidr();
        let (accept_routes, accepted_subnet_routes, accepted_subnet_entries) =
            if let Some(nr) = node_rt.as_ref() {
                let st = nr.exit_manager().status();
                let cidrs: Vec<String> = st
                    .active_subnet_routes
                    .iter()
                    .filter(|r| r.active)
                    .map(|r| r.cidr.clone())
                    .collect();
                let entries: Vec<Value> = st
                    .active_subnet_routes
                    .iter()
                    .filter(|r| r.active)
                    .map(|r| json!({ "cidr": r.cidr, "node_id": r.node_id }))
                    .collect();
                (st.config.accept_routes, cidrs, entries)
            } else {
                let path = h.state.state_dir.join("exit_network.json");
                let cfg = std::fs::read(&path)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<ExitNetworkConfig>(&b).ok())
                    .unwrap_or_default();
                (cfg.accept_routes, Vec::new(), Vec::new())
            };
        let installed_subnet_routes = h.state.vpn_installed_subnets.lock().unwrap().clone();
        Ok(json!({
            "ok": true,
            "bundle_id": APP_BUNDLE_ID,
            "mode": h.state.mode,
            "node_id": h.state.keys.node_id(),
            "node_code": h.state.keys.node_code_hint().formatted(),
            "virtual_ip": virtual_ip,
            "overlay_cidr": overlay_cidr,
            "node_running": node_running,
            "console_url": format!("http://{}", h.state.console_addr),
            "console_token": h.state.console_token,
            "vpn_active": vpn_active,
            "accept_routes": accept_routes,
            "accepted_subnet_routes": accepted_subnet_routes,
            "accepted_subnet_entries": accepted_subnet_entries,
            "installed_subnet_routes": installed_subnet_routes,
            "allow_ai_agent": h.state.allow_ai_agent.load(Ordering::Acquire),
            "agent_virtual_only": h.state.agent_virtual_only.load(Ordering::Acquire),
        }))
    });
    json_result_to_cstr(result)
}

/// Live-updates mobile AI sovereignty policy, persists it to `mobile.json`, and applies it
/// immediately to the running `NodeRuntime` (both P2P and Control-Server invoke channels).
///
/// # Safety
/// `handle` must be either null or a live pointer returned by `astmora_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_update_policy(
    handle: *const AstmoraMobileHandle,
    allow_ai_agent: i32,
    agent_virtual_only: i32,
) -> i32 {
    let res = std::panic::catch_unwind(|| {
        let Some(h) = (unsafe { handle.as_ref() }) else {
            return 0;
        };
        if h.state.stopped.load(Ordering::Acquire) {
            return 0;
        }
        h.state
            .apply_ai_policy(allow_ai_agent != 0, agent_virtual_only != 0);
        1
    });
    res.unwrap_or(0)
}

/// Triggers fast end-to-end recovery across control-plane WS, STUN endpoints, active P2P links,
/// and the live TUN router after Android/HarmonyOS network roam (Wi-Fi/5G) or foreground resume.
///
/// # Safety
/// `handle` must be either null or a live pointer returned by `astmora_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_poke_reconnect(handle: *const AstmoraMobileHandle) -> i32 {
    let res = std::panic::catch_unwind(|| {
        let Some(h) = (unsafe { handle.as_ref() }) else {
            return 0;
        };
        if h.state.stopped.load(Ordering::Acquire) {
            return 0;
        }
        h.state.reconnect_notify.notify_waiters();
        if let Some(router) = h.state.tun_router.lock().unwrap().clone() {
            router.on_network_changed();
        }
        if let Some(nr) = h.state.node_runtime.read().unwrap().clone() {
            h.rt.spawn(async move {
                nr.on_network_changed();
            });
        }
        1
    });
    res.unwrap_or(0)
}

/// Adopts ownership of `tun_fd` and starts the on-demand zero-trust `TunRouter`.
///
/// # Safety
/// `handle` must be a live pointer from `astmora_start`; `tun_fd` must be an exclusively owned
/// OS file descriptor (closed by Rust on stop/error); `vpn_cfg_json` must be a valid C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_vpn_start_fd(
    handle: *const AstmoraMobileHandle,
    tun_fd: i32,
    mtu: u16,
    vpn_cfg_json: *const c_char,
) -> *mut c_char {
    // Immediately take ownership of `tun_fd` on Unix so it is ALWAYS closed even on invalid input or panic!
    #[cfg(unix)]
    let owned_fd = if tun_fd >= 0 {
        use std::os::fd::FromRawFd;
        Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(tun_fd) })
    } else {
        None
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let Some(h) = (unsafe { handle.as_ref() }) else {
            return Err("null handle".to_string());
        };
        let raw = unsafe { cstr_to_str(vpn_cfg_json) }
            .ok_or_else(|| "null or invalid UTF-8 vpn_cfg_json".to_string())?;
        let cfg: VpnFdStartConfig =
            serde_json::from_str(raw).map_err(|e| format!("invalid vpn config JSON: {e}"))?;

        #[cfg(unix)]
        {
            let fd = owned_fd.ok_or_else(|| "negative tun_fd".to_string())?;
            let state = h.state.clone();
            h.rt.block_on(async move {
                let dev = astmora_tun::FdTunDevice::from_owned_fd(fd, mtu.max(1200))
                    .map_err(|e| e.to_string())?;
                let mut req_caps = CapabilitySet::from_iter([
                    Capability::Tun,
                    Capability::PortForward,
                ]);
                if cfg.exit_node.is_some() {
                    req_caps = req_caps.union(&CapabilitySet::from_iter([Capability::ExitNode]));
                }
                let dialer: Arc<dyn astmora_tun::TunDialer> = Arc::new(DynamicMobileTunDialer {
                    state: state.clone(),
                    requested_caps: req_caps,
                });
                let exit_routes_installed = cfg.exit_node.is_some();
                let router = TunRouter::start(
                    TunRouterConfig {
                        local_vip: cfg.local_vip,
                        exit_node: cfg.exit_node,
                        bypass: cfg.bypass,
                        // Android VpnService (`addDisallowedApplication`) and HarmonyOS
                        // VpnExtensionAbility (`blockedApplications`) exclude our own package,
                        // so userspace direct-bypass sockets traverse physical Wi-Fi/5G cleanly
                        // without looping — covering all smaller CN CIDRs beyond route caps!
                        direct_bypass_enabled: cfg!(any(target_os = "android", target_env = "ohos")),
                    },
                    Arc::new(dev),
                    Some(dialer),
                );
                router.set_packet_tap(Some(astmora_node_core::netcap_api::make_tun_tap(
                    state.netcap.0.clone(),
                )));
                for peer in cfg.peers {
                    router.register_peer(PeerTunEntry {
                        node_id: peer.node_id,
                        virtual_ip: peer.virtual_ip,
                    });
                }
                let seed_subnets: Vec<(astmora_tun::Ipv4Cidr, NodeId)> = cfg
                    .subnet_routes
                    .iter()
                    .map(|r| (r.cidr, r.node_id))
                    .collect();
                let mut installed_cidrs: Vec<String> = if !cfg.installed_subnet_cidrs.is_empty() {
                    cfg.installed_subnet_cidrs
                        .iter()
                        .filter_map(|s| s.trim().parse::<astmora_tun::Ipv4Cidr>().ok())
                        .map(|c| c.to_string())
                        .collect()
                } else {
                    seed_subnets.iter().map(|(c, _)| c.to_string()).collect()
                };
                installed_cidrs.sort();
                installed_cidrs.dedup();
                if !seed_subnets.is_empty() {
                    router.set_subnet_routes(seed_subnets.clone());
                }
                let maybe_node = state.node_runtime.read().unwrap().clone();
                if let Some(nr) = maybe_node {
                    nr.attach_tun_router(router.clone());
                    // On isolated mobile VPN extension processes (e.g. HarmonyOS), the catalog may
                    // still be connecting right after `astmora_start`; keep seeded subnet routes
                    // active until live catalog reconciliation populates `active_subnet_routes`.
                    if !seed_subnets.is_empty()
                        && nr
                            .exit_manager()
                            .status()
                            .active_subnet_routes
                            .iter()
                            .all(|r| !r.active)
                    {
                        router.set_subnet_routes(seed_subnets);
                    }
                }
                let prev = state.tun_router.lock().unwrap().replace(router);
                state
                    .vpn_exit_routes_installed
                    .store(exit_routes_installed, Ordering::Release);
                *state.vpn_installed_subnets.lock().unwrap() = installed_cidrs;
                if let Some(old) = prev {
                    old.shutdown().await;
                }
                Ok::<Value, String>(json!({
                    "ok": true,
                    "vpn_active": true,
                    "local_vip": cfg.local_vip.to_string(),
                }))
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (tun_fd, mtu, cfg);
            Err("astmora_vpn_start_fd is only supported on Unix/Android/HarmonyOS targets".into())
        }
    }));

    json_result_to_cstr(result)
}

/// Stops any active TUN router on `handle`.
///
/// # Safety
/// `handle` must be either null or a live pointer returned by `astmora_start`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_vpn_stop(handle: *const AstmoraMobileHandle) -> i32 {
    let res = std::panic::catch_unwind(|| {
        let Some(h) = (unsafe { handle.as_ref() }) else {
            return -1;
        };
        if let Some(nr) = h.state.node_runtime.read().unwrap().clone() {
            nr.detach_tun_router();
        }
        let prev = h.state.tun_router.lock().unwrap().take();
        h.state
            .vpn_exit_routes_installed
            .store(false, Ordering::Release);
        h.state.vpn_installed_subnets.lock().unwrap().clear();
        if let Some(router) = prev {
            h.rt.block_on(router.shutdown());
        }
        0
    });
    res.unwrap_or(-1)
}

/// Shuts down all background tasks and frees `handle`.
///
/// # Safety
/// `handle` must be null or a unique live pointer from `astmora_start` not used again after return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_stop(handle: *mut AstmoraMobileHandle) {
    if handle.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let boxed = unsafe { Box::from_raw(handle) };
        boxed.state.stopped.store(true, Ordering::Release);
        let prev_tun = boxed.state.tun_router.lock().unwrap().take();
        boxed
            .state
            .vpn_exit_routes_installed
            .store(false, Ordering::Release);
        if let Some(router) = prev_tun {
            boxed.rt.block_on(router.shutdown());
        }
        let tunnels: Vec<ActiveCh1Tunnel> = boxed
            .state
            .active_ch1_tunnels
            .lock()
            .unwrap()
            .drain()
            .map(|(_, t)| t)
            .collect();
        for t in tunnels {
            boxed.rt.block_on(t.tunnel.stop());
            drop(t._session);
        }
        if let Some(nr) = boxed.state.node_runtime.write().unwrap().take() {
            if let Ok(rt) = Arc::try_unwrap(nr) {
                rt.shutdown();
            }
        }
        boxed.rt.block_on(boxed.state.netcap.shutdown());
        boxed.http_task.abort();
        drop(boxed);
    });
}

/// Blocks up to `wait_ms` for a remote-control request from the Web console.
/// Returns an empty string when none is waiting. Caller frees the result.
///
/// # Safety
/// The returned pointer must be freed with `astmora_string_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_remote_take(wait_ms: u32) -> *mut c_char {
    let text = take_remote(u64::from(wait_ms)).unwrap_or_default();
    CString::new(text)
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

/// Completes a remote-control request. `result_json` is `{ok,result}` or `{ok:false,error}`.
///
/// # Safety
/// Both pointers must be null or valid null-terminated UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_remote_complete(
    request_id: *const c_char,
    result_json: *const c_char,
) -> i32 {
    let Some(id) = (unsafe { cstr_to_str(request_id) }) else {
        return 0;
    };
    let Some(body) = (unsafe { cstr_to_str(result_json) }) else {
        return 0;
    };
    if complete_remote(id, body) { 1 } else { 0 }
}

/// Frees a C string previously returned by an `astmora_*_json` function.
///
/// # Safety
/// `ptr` must be null or a pointer returned by `astmora_*_json` not freed previously.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn astmora_string_free(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| unsafe {
        drop(CString::from_raw(ptr));
    });
}

#[derive(Embed)]
#[folder = "../../web/dist"]
struct EmbeddedMobileWeb;

fn serve_mobile_web(path: &str) -> axum::response::Response {
    match EmbeddedMobileWeb::get(path) {
        Some(file) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            (
                [(header::CONTENT_TYPE, mime.as_ref())],
                file.data.into_owned(),
            )
                .into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn build_mobile_http_client() -> std::panic::AssertUnwindSafe<reqwest::Client> {
    std::panic::AssertUnwindSafe(
        reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new()),
    )
}

fn build_mobile_console_router(state: Arc<SharedMobileState>) -> Router {
    Router::new()
        .route("/", get(|| async { serve_mobile_web("index.html") }))
        .route(
            "/assets/{*path}",
            get(|Path(path): Path<String>| async move {
                serve_mobile_web(&format!("assets/{path}"))
            }),
        )
        .route("/api/local/status", get(local_status))
        .route("/api/local/policy", post(local_policy))
        .route("/api/local/configure", post(local_configure))
        .route("/api/local/login", post(local_login))
        .route("/api/local/logout", post(local_logout))
        .route("/api/local/assets", get(local_assets))
        .route("/api/local/groups", get(local_groups))
        .route("/api/local/invoke", post(local_invoke))
        .route("/api/local/join", post(local_join))
        .route("/api/local/resolve-stream", post(local_resolve_stream))
        .route(
            "/api/local/exit",
            get(local_exit_get)
                .post(local_exit_update)
                .put(local_exit_update),
        )
        .route("/api/local/topology", get(local_topology))
        .route("/ws/v1/ops/{*path}", get(mobile_ws_ops_proxy))
        .route(
            "/ws/v1/assets/{asset_id}/acp",
            get(mobile_ws_asset_acp_proxy),
        )
        .route(
            "/api/v1/{*path}",
            any(mobile_proxy_control_plane_api).layer(DefaultBodyLimit::disable()),
        )
        .with_state(state.clone())
        .merge({
            let tok = state.console_token.clone();
            let weak = Arc::downgrade(&state);
            astmora_node_core::netcap_api::build_bearer_netcap_router(
                state.netcap.0.clone(),
                tok,
                Arc::new(move || {
                    weak.upgrade().and_then(|s| {
                        s.node_runtime
                            .read()
                            .unwrap()
                            .as_ref()
                            .and_then(|nr| nr.proxy_addr())
                            .map(|a| a.to_string())
                    })
                }),
            )
        })
        .merge({
            let tok = state.console_token.clone();
            let pool = Arc::new(astmora_node_core::netcap_remote::RemoteNetcapPool::new());
            let weak = Arc::downgrade(&state);
            let cached_ctrl: Arc<
                tokio::sync::Mutex<Option<(String, String, Arc<ControllerSession>)>>,
            > = Arc::new(tokio::sync::Mutex::new(None));
            let dial: astmora_node_core::netcap_remote::NetcapRemoteDialFn =
                Arc::new(move |asset_id, req_access_key| {
                    let weak = weak.clone();
                    let cached_ctrl = cached_ctrl.clone();
                    Box::pin(async move {
                        let st = weak
                            .upgrade()
                            .ok_or_else(|| "mobile state closed".to_string())?;
                        let maybe_nr = st.node_runtime.read().unwrap().clone();
                        if let Some(nr) = maybe_nr {
                            let lcs = nr.local_console_state();
                            let catalog = lcs.catalog.read().unwrap().clone();
                            return astmora_node_core::netcap_remote::dial_live_node_for_netcap(
                                &lcs.control,
                                &lcs.endpoint,
                                &lcs.keys,
                                lcs.node_id,
                                &catalog,
                                &asset_id,
                            )
                            .await;
                        }
                        let server_url = st
                            .server_url
                            .read()
                            .unwrap()
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| "未配置服务器地址".to_string())?;
                        let access_key = req_access_key
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| {
                                st.access_key
                                    .read()
                                    .unwrap()
                                    .clone()
                                    .filter(|s| !s.trim().is_empty())
                            })
                            .ok_or_else(|| "未配置 Access Key".to_string())?;
                        let ctrl_keys = if *st.joined.read().unwrap() {
                            st.keys.clone()
                        } else {
                            st.controller_keys.clone()
                        };
                        let sess = {
                            let mut guard = cached_ctrl.lock().await;
                            let reuse = guard
                                .as_ref()
                                .filter(|(u, k, s)| u == &server_url && k == &access_key && !s.is_closed())
                                .map(|(_, _, s)| s.clone());
                            match reuse {
                                Some(s) => s,
                                None => {
                                    let fresh = Arc::new(
                                        ControllerSession::connect(
                                            &server_url,
                                            access_key.clone(),
                                            ctrl_keys,
                                        )
                                        .await
                                        .map_err(|e| format!("连接控制面失败: {e}"))?,
                                    );
                                    *guard = Some((server_url, access_key, fresh.clone()));
                                    fresh
                                }
                            }
                        };
                        sess.connect_asset(
                            &asset_id,
                            CapabilitySet::from_iter([Capability::Observe, Capability::Control]),
                            vec![],
                            false,
                        )
                        .await
                        .map_err(|e| format!("连接远端抓包节点失败: {e}"))
                    })
                });
            astmora_node_core::netcap_remote::build_bearer_remote_netcap_router(pool, tok, dial)
        })
        .layer(axum::middleware::from_fn(enforce_loopback_guard))
}

fn mobile_control_policy(
    inbound_mode: InboundMode,
    allow_ai_agent: bool,
    agent_virtual_only: bool,
) -> LocalSovereigntyPolicy {
    LocalSovereigntyPolicy {
        inbound_mode,
        managed_only: true,
        allow_ai_agent,
        agent_virtual_only,
        allowed_caps: CapabilitySet::from_iter([
            Capability::Observe,
            Capability::Control,
            Capability::PortForward,
            Capability::Tun,
            Capability::ExitNode,
        ]),
        allowed_targets: None,
        allowed_actions: None,
    }
}

fn extract_bearer_or_local_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            headers
                .get("x-local-token")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
}

fn check_local_token(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|t| constant_time_eq(t.as_bytes(), expected.as_bytes()))
}

fn percent_decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (
                    char::from(bytes[i + 1]).to_digit(16),
                    char::from(bytes[i + 2]).to_digit(16),
                ) {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if percent_decode_component(k) == key {
            let decoded = percent_decode_component(v);
            let trimmed = decoded.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn strip_query_param(query: &str, key: &str) -> String {
    query
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let (k, _) = pair.split_once('=').unwrap_or((pair, ""));
            percent_decode_component(k) != key
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn check_mobile_proxy_auth(
    st: &SharedMobileState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    let candidates = [
        extract_bearer_or_local_token(headers),
        query_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    ];
    let access_key = st.access_key.read().unwrap().clone();
    for cand in candidates.into_iter().flatten() {
        if constant_time_eq(cand.as_bytes(), st.console_token.as_bytes()) {
            return true;
        }
        if let Some(ref key) = access_key {
            let trimmed_key = key.trim();
            if !trimmed_key.is_empty()
                && constant_time_eq(cand.as_bytes(), trimmed_key.as_bytes())
            {
                return true;
            }
        }
    }
    false
}

fn resolve_mobile_upstream(st: &SharedMobileState) -> Result<(String, String), Response> {
    let server_url = st
        .server_url
        .read()
        .unwrap()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let access_key = st
        .access_key
        .read()
        .unwrap()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (Some(url), Some(key)) = (server_url, access_key) else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "code": "server_not_configured",
                "error": "尚未登录主控台服务端，请先在首页连接服务端"
            })),
        )
            .into_response());
    };
    Ok((url, key))
}

async fn local_logout(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    *st.access_key.write().unwrap() = None;
    st.save_persisted();
    Json(json!({ "ok": true })).into_response()
}

async fn mobile_proxy_control_plane_api(
    State(st): State<Arc<SharedMobileState>>,
    Path(path): Path<String>,
    mut req: Request,
) -> Response {
    let q_token = extract_query_param(req.uri().query(), "token");
    if !check_mobile_proxy_auth(&st, req.headers(), q_token.as_deref()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    if let Err(reason) = validate_proxy_subpath(&path) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }
    if let Some(raw_subpath) = req.uri().path().strip_prefix("/api/v1/")
        && let Err(reason) = validate_proxy_subpath(raw_subpath)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }
    let norm_path = path.trim_start_matches('/');
    if norm_path == "ops/local-bridge" || norm_path.starts_with("ops/local-bridge/") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "禁止直接访问内部桥接接口" })),
        )
            .into_response();
    }
    let (server_url, access_key) = match resolve_mobile_upstream(&st) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    if let Some(raw_q) = req.uri().query().map(str::to_owned)
        && q_token.is_some()
    {
        let stripped = strip_query_param(&raw_q, "token");
        let new_pq = if stripped.is_empty() {
            req.uri().path().to_string()
        } else {
            format!("{}?{stripped}", req.uri().path())
        };
        if let Ok(pq) = new_pq.parse::<axum::http::uri::PathAndQuery>() {
            let mut parts = req.uri().clone().into_parts();
            parts.path_and_query = Some(pq);
            if let Ok(new_uri) = Uri::from_parts(parts) {
                *req.uri_mut() = new_uri;
            }
        }
    }
    req.headers_mut().remove("x-local-token");
    if let Ok(val) = HeaderValue::from_str(&format!("Bearer {access_key}")) {
        req.headers_mut().insert(header::AUTHORIZATION, val);
    }

    proxy_control_plane_api_simple(&st.http_client.0, &server_url, &path, req).await
}

async fn mobile_ws_ops_proxy(
    State(st): State<Arc<SharedMobileState>>,
    Path(path): Path<String>,
    Query(mut query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    if !check_mobile_proxy_auth(&st, &headers, query.get("token").map(String::as_str)) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    if let Err(reason) = validate_proxy_subpath(&path) {
        return (StatusCode::BAD_REQUEST, reason).into_response();
    }
    let (server_url, access_key) = match resolve_mobile_upstream(&st) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    query.insert("token".into(), access_key);
    proxy_ws_ops_to(server_url, path, query, ws)
}

async fn mobile_ws_asset_acp_proxy(
    State(st): State<Arc<SharedMobileState>>,
    Path(asset_id): Path<String>,
    Query(mut query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    if !check_mobile_proxy_auth(&st, &headers, query.get("token").map(String::as_str)) {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    let (server_url, access_key) = match resolve_mobile_upstream(&st) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    query.insert("token".into(), access_key);
    proxy_ws_asset_acp_to(server_url, asset_id, query, ws)
}

async fn local_status(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let vpn_active = st.tun_router.lock().unwrap().is_some();
    let server_url = st.server_url.read().unwrap().clone();
    let has_key = st.access_key.read().unwrap().is_some();
    let node_name = st.node_name.read().unwrap().clone();
    let virtual_ip = st.current_virtual_ip();
    Json(json!({
        "ok": true,
        "bundle_id": APP_BUNDLE_ID,
        "mode": st.mode,
        "node_id": st.keys.node_id(),
        "node_name": node_name,
        "device_kind": st.device_kind.read().unwrap().clone(),
        "node_code": st.keys.node_code_hint().formatted(),
        "virtual_ip": virtual_ip,
        "server_url": server_url,
        "has_access_key": has_key,
        "vpn_active": vpn_active,
        "node_running": st.node_runtime.read().unwrap().is_some(),
        "proxy_addr": st
            .node_runtime
            .read()
            .unwrap()
            .as_ref()
            .and_then(|nr| nr.proxy_addr())
            .map(|a| a.to_string()),
        "exit_supported": true,
        "allow_ai_agent": st.allow_ai_agent.load(Ordering::Acquire),
        "agent_virtual_only": st.agent_virtual_only.load(Ordering::Acquire),
        "platform": host_platform().as_str(),
    }))
    .into_response()
}

fn decorate_mobile_exit_status(st: &SharedMobileState, mut status: ExitNetworkStatus) -> ExitNetworkStatus {
    let vpn_active = st.tun_router.lock().unwrap().is_some();
    let vpn_exit_routes = st.vpn_exit_routes_installed.load(Ordering::Acquire);
    status.tun_available = vpn_active;
    status.tun_ifname = if vpn_active {
        Some(if cfg!(target_env = "ohos") {
            "HarmonyOS VpnExtension TUN".into()
        } else {
            "Android VpnService TUN".into()
        })
    } else {
        None
    };
    status.tun_exit_active = vpn_active
        && vpn_exit_routes
        && status.config.mode.uses_tun()
        && status.effective_exit_node_id.is_some();
    let mut desired_subnets: Vec<String> = if status.config.accept_routes {
        status
            .active_subnet_routes
            .iter()
            .filter(|r| r.active)
            .map(|r| r.cidr.clone())
            .collect()
    } else {
        Vec::new()
    };
    desired_subnets.sort();
    desired_subnets.dedup();
    let mut installed_subnets = st.vpn_installed_subnets.lock().unwrap().clone();
    installed_subnets.sort();
    installed_subnets.dedup();
    status.subnet_routes_sync_needed = vpn_active && desired_subnets != installed_subnets;
    if vpn_active {
        status.subnet_route_count = installed_subnets.len();
    }
    if status.config.mode.uses_tun() && !vpn_active {
        status.last_error = Some(
            "全局 VPN 尚未开启：点击下方「同步并开启系统 VPN」或在网络页打开虚拟网卡即可生效"
                .into(),
        );
    } else if vpn_active
        && !vpn_exit_routes
        && status.config.mode.uses_tun()
        && status.effective_exit_node_id.is_some()
    {
        status.last_error = Some(
            "系统 VPN 当前仅启用了纯内网组网，尚未安装全局出口路由：点击下方「同步并开启系统 VPN」重新同步即可生效"
                .into(),
        );
    } else if status
        .last_error
        .as_deref()
        .is_some_and(|e| e.contains("--tun"))
    {
        status.last_error = None;
    }
    status
}

async fn local_topology(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    let vpn_active = st.tun_router.lock().unwrap().is_some();
    let live_opt = st.node_runtime.read().unwrap().clone();
    let (tun_active, active_peers, forwards, exit_val) = if let Some(nr) = live_opt {
        let lcs = nr.local_console_state();
        let forwards = lcs.port_forwards.list().await;
        let exit_status = decorate_mobile_exit_status(&st, nr.exit_manager().status());
        let (tun_on, peers): (bool, Vec<Value>) = {
            let guard = lcs.tun_router.read().unwrap();
            match guard.as_ref() {
                Some(router) => (
                    true,
                    router
                        .active_peer_snapshots()
                        .into_iter()
                        .map(|(nid, snap)| {
                            json!({
                                "node_id": nid.to_string(),
                                "path_kind": match snap.kind {
                                    astmora_p2p::PeerPathKind::Direct => "direct",
                                    astmora_p2p::PeerPathKind::Relay => "relay",
                                },
                                "rtt_ms": snap.rtt_ms,
                                "active_addr": snap.active_addr.to_string(),
                                "source": "tun",
                            })
                        })
                        .collect(),
                ),
                None => (vpn_active, Vec::new()),
            }
        };
        (
            tun_on || vpn_active,
            peers,
            forwards,
            serde_json::to_value(exit_status).unwrap_or(Value::Null),
        )
    } else {
        (vpn_active, Vec::new(), Vec::new(), Value::Null)
    };

    let local_meta = json!({
        "self_node_id": st.keys.node_id().to_string(),
        "self_node_name": st.node_name.read().unwrap().clone(),
        "self_virtual_ip": st.current_virtual_ip(),
        "proxy_addr": Value::Null,
        "controller_only": st.mode == MobileFlavorMode::Console,
        "tun_active": tun_active,
        "exit": exit_val,
        "active_peers": active_peers,
        "forwards": forwards,
    });

    let server_url = st.server_url.read().unwrap().clone();
    let access_key = st.access_key.read().unwrap().clone();
    if let (Some(url), Some(key)) = (server_url, access_key)
        && !url.trim().is_empty()
        && !key.trim().is_empty()
    {
        let http = HttpControlClient::new(url);
        if let Ok(mut body) = http.get_topology(&key).await
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("local".into(), local_meta);
            return Json(body).into_response();
        }
    }

    Json(json!({
        "ok": true,
        "local": local_meta,
    }))
    .into_response()
}

async fn local_exit_get(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    let live_opt = st.node_runtime.read().unwrap().clone();
    if let Some(nr) = live_opt {
        let status = decorate_mobile_exit_status(&st, nr.exit_manager().status());
        return Json(status).into_response();
    }
    let path = st.state_dir.join("exit_network.json");
    let config = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<ExitNetworkConfig>(&b).ok())
        .unwrap_or_default();
    let vpn_active = st.tun_router.lock().unwrap().is_some();
    Json(ExitNetworkStatus {
        ok: true,
        config,
        effective_exit_node_id: None,
        pending_exit_node_id: None,
        local_dns_addr: None,
        system_dns_active: false,
        effective_exit_node_name: None,
        effective_exit_virtual_ip: None,
        proxy_enabled: false,
        proxy_addr: None,
        tun_available: vpn_active,
        tun_ifname: if vpn_active {
            Some(if cfg!(target_env = "ohos") {
                "HarmonyOS VpnExtension TUN".into()
            } else {
                "Android VpnService TUN".into()
            })
        } else {
            None
        },
        tun_exit_active: false,
        nat_active: false,
        userspace_nat_active: false,
        forward_policy_active: false,
        bypass_route_count: 0,
        subnet_route_count: 0,
        physical_dev: None,
        physical_gw: None,
        last_error: Some("本机节点尚未上线，请先完成入网连接".into()),
        available_exit_nodes: Vec::new(),
        active_subnet_routes: Vec::new(),
        local_physical_subnets: Vec::new(),
        subnet_routes_sync_needed: false,
    })
    .into_response()
}

async fn local_exit_update(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
    Json(req): Json<ExitNetworkUpdate>,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }
    let live_opt = st.node_runtime.read().unwrap().clone();
    if let Some(nr) = live_opt {
        return match nr.exit_manager().update_config(req) {
            Ok(status) => Json(decorate_mobile_exit_status(&st, status)).into_response(),
            Err(error) => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": error })),
            )
                .into_response(),
        };
    }

    let path = st.state_dir.join("exit_network.json");
    let mut cfg = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<ExitNetworkConfig>(&b).ok())
        .unwrap_or_default();
    if let Some(adv) = req.advertise_exit {
        cfg.advertise_exit = adv;
    }
    if let Some(routes) = req.advertise_routes {
        match astmora_node_core::parse_advertise_routes(&routes) {
            Ok(parsed) => {
                cfg.advertise_routes = parsed.into_iter().map(|c| c.to_string()).collect();
            }
            Err(error) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": error })),
                )
                    .into_response();
            }
        }
    }
    if let Some(accept) = req.accept_routes {
        cfg.accept_routes = accept;
    }
    if let Some(mode) = req.mode {
        cfg.mode = mode;
    }
    if let Some(exit_opt) = req.exit_node_id {
        cfg.exit_node_id = exit_opt;
    }
    if let Some(list) = req.exit_nodes {
        let mut deduped = Vec::new();
        for id in list {
            if !deduped.contains(&id) {
                deduped.push(id);
            }
        }
        cfg.exit_nodes = deduped;
    }
    let self_node_id = st.keys.node_id();
    if cfg.exit_node_id == Some(self_node_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "不能将本机设为自身的出口节点" })),
        )
            .into_response();
    }
    cfg.exit_nodes.retain(|id| *id != self_node_id);
    if let Some(auto) = req.auto_select_exit {
        cfg.auto_select_exit = auto;
    }
    if let Some(b) = req.bypass_lan {
        cfg.bypass_lan = b;
    }
    if let Some(b) = req.bypass_china_ips {
        cfg.bypass_china_ips = b;
    }
    if let Some(routes) = req.exclude_routes {
        cfg.exclude_routes = routes;
    }
    if let Some(apps) = req.exclude_apps {
        let mut cleaned: Vec<String> = Vec::new();
        for raw in apps {
            let pkg = raw.trim();
            if pkg.is_empty() {
                continue;
            }
            if pkg.len() > 128
                || !pkg.contains('.')
                || !pkg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": format!("无效的应用包名：{pkg}") })),
                )
                    .into_response();
            }
            if !cleaned.iter().any(|x| x == pkg) {
                cleaned.push(pkg.to_string());
            }
        }
        if cleaned.len() > 128 {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "绕行应用列表最多 128 个" })),
            )
                .into_response();
        }
        cfg.exclude_apps = cleaned;
    }
    if let Err(error) = parse_bypass_rules(cfg.bypass_lan, cfg.bypass_china_ips, &cfg.exclude_routes) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response();
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&cfg) {
        let _ = std::fs::write(&path, bytes);
    }
    let vpn_active = st.tun_router.lock().unwrap().is_some();
    Json(ExitNetworkStatus {
        ok: true,
        config: cfg,
        effective_exit_node_id: None,
        pending_exit_node_id: None,
        local_dns_addr: None,
        system_dns_active: false,
        effective_exit_node_name: None,
        effective_exit_virtual_ip: None,
        proxy_enabled: false,
        proxy_addr: None,
        tun_available: vpn_active,
        tun_ifname: if vpn_active {
            Some(if cfg!(target_env = "ohos") {
                "HarmonyOS VpnExtension TUN".into()
            } else {
                "Android VpnService TUN".into()
            })
        } else {
            None
        },
        tun_exit_active: false,
        nat_active: false,
        userspace_nat_active: false,
        forward_policy_active: false,
        bypass_route_count: 0,
        subnet_route_count: 0,
        physical_dev: None,
        physical_gw: None,
        last_error: Some("配置已保存，本机节点上线后自动生效".into()),
        available_exit_nodes: Vec::new(),
        active_subnet_routes: Vec::new(),
        local_physical_subnets: Vec::new(),
        subnet_routes_sync_needed: false,
    })
    .into_response()
}

#[derive(Deserialize)]
struct PolicyUpdateBody {
    allow_ai_agent: bool,
    #[serde(default = "default_true")]
    agent_virtual_only: bool,
}

async fn local_policy(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
    Json(body): Json<PolicyUpdateBody>,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    st.apply_ai_policy(body.allow_ai_agent, body.agent_virtual_only);
    Json(json!({
        "ok": true,
        "allow_ai_agent": st.allow_ai_agent.load(Ordering::Acquire),
        "agent_virtual_only": st.agent_virtual_only.load(Ordering::Acquire),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ConfigureBody {
    server_url: String,
    access_key: String,
}

async fn local_configure(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
    Json(body): Json<ConfigureBody>,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    *st.server_url.write().unwrap() = Some(body.server_url);
    *st.access_key.write().unwrap() = Some(body.access_key);
    st.save_persisted();
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct LocalLoginBody {
    server_url: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    access_key: Option<String>,
}

async fn local_login(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
    Json(body): Json<LocalLoginBody>,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let server_url = body.server_url.trim().to_string();
    if server_url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "服务端地址不能为空" })),
        )
            .into_response();
    }
    let http = HttpControlClient::new(&server_url);
    if let Some(raw_key) = body
        .access_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match http.list_assets(raw_key).await {
            Ok(_) => {
                *st.server_url.write().unwrap() = Some(server_url);
                *st.access_key.write().unwrap() = Some(raw_key.to_string());
                st.save_persisted();
                return Json(json!({ "ok": true, "mode": "access_key" })).into_response();
            }
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": e.to_string() })),
                )
                    .into_response();
            }
        }
    }
    match http
        .login(&LoginRequest {
            username: body.username,
            password: body.password,
            label: "mobile-console".into(),
        })
        .await
    {
        Ok(resp) => {
            *st.server_url.write().unwrap() = Some(server_url);
            *st.access_key.write().unwrap() = Some(resp.access_key.clone());
            st.save_persisted();
            Json(json!({ "ok": true, "login": resp })).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn local_assets(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let (server_url, access_key) = (
        st.server_url.read().unwrap().clone(),
        st.access_key.read().unwrap().clone(),
    );
    let (Some(url), Some(key)) = (server_url, access_key) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "server_url and access_key not configured" })),
        )
            .into_response();
    };
    let http = HttpControlClient::new(url);
    match http.list_assets(&key).await {
        Ok(assets) => Json(json!({ "ok": true, "assets": assets })).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn local_groups(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let (server_url, access_key) = (
        st.server_url.read().unwrap().clone(),
        st.access_key.read().unwrap().clone(),
    );
    let (Some(url), Some(key)) = (server_url, access_key) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "server_url and access_key not configured" })),
        )
            .into_response();
    };
    let http = HttpControlClient::new(url);
    match http.list_groups(&key).await {
        Ok(val) => Json(val).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct LocalJoinBody {
    server_url: String,
    join_key: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    kind: String,
}

async fn local_join(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
    Json(body): Json<LocalJoinBody>,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    if st.mode == MobileFlavorMode::Console {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "纯主控包不能作为被控节点" })),
        )
            .into_response();
    }
    if st.node_runtime.read().unwrap().is_some() {
        return Json(json!({ "ok": true, "already": true, "node_id": st.keys.node_id() }))
            .into_response();
    }
    let name = if body.name.trim().is_empty() {
        st.node_name.read().unwrap().clone()
    } else {
        body.name.trim().to_string()
    };
    let server_url_trimmed = body.server_url.trim();
    if server_url_trimmed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "服务端地址不能为空" })),
        )
            .into_response();
    }
    let platform = host_platform();
    let kind = AssetKind::parse(&body.kind)
        .or_else(|| {
            st.device_kind
                .read()
                .unwrap()
                .as_deref()
                .and_then(AssetKind::parse)
        })
        .unwrap_or(match platform {
            Platform::Android | Platform::Harmonyos => AssetKind::Phone,
            Platform::Windows | Platform::Macos => AssetKind::Desktop,
            _ => AssetKind::Server,
        });
    *st.device_kind.write().unwrap() = Some(kind.as_str().to_string());
    let actions = ActionRegistry::with_defaults(st.keys.node_id(), name.clone());
    register_android_actions(&actions);
    let http = HttpControlClient::new(server_url_trimmed);
    if let Err(err) = http
        .join_node(&JoinNodeRequest {
            join_key: body.join_key.trim().to_string(),
            ed25519_pub: st.keys.ed25519_public(),
            x25519_pub: st.keys.x25519_public(),
            name: name.clone(),
            platform,
            asset_kind: kind,
            actions: actions.specs(),
        })
        .await
    {
        let msg = err.to_string();
        let is_unique = msg.contains("UNIQUE") || msg.contains("constraint");
        let mut already = false;
        if is_unique {
            // Confirm this node_id actually has a primary asset (not a legacy ghost "controller" row).
            let ak_opt = st.access_key.read().unwrap().clone();
            if let Some(ak) = ak_opt {
                if let Ok(assets) = http.list_assets(&ak).await {
                    let my_nid = st.keys.node_id();
                    already = assets
                        .iter()
                        .any(|a| a.host_node_id == Some(my_nid) && a.is_primary_node);
                } else {
                    already = true;
                }
            } else {
                already = true;
            }
        }
        if !already {
            let err_msg = if is_unique {
                format!(
                    "该设备密钥已作为主控占位节点注册在旧版服务端且未创建资产，请升级控制面服务端或清理旧占位节点后重试 ({msg})"
                )
            } else {
                msg
            };
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": err_msg })),
            )
                .into_response();
        }
    }
    let policy = mobile_control_policy(
        InboundMode::Unattended,
        st.allow_ai_agent.load(Ordering::Acquire),
        st.agent_virtual_only.load(Ordering::Acquire),
    );
    let node_cfg = NodeConfig {
        server_url: body.server_url.trim().to_string(),
        node_name: name.clone(),
        udp_bind: "0.0.0.0:0".parse().unwrap(),
        local_api_bind: Some("127.0.0.1:0".parse().unwrap()),
        proxy_bind: resolve_mobile_proxy_bind(),
        stream_port: Some(ANDROID_STREAM_PORT),
        native_viewer_supported: false,
        policy,
        heartbeat_secs: 25,
        udp_socket: None,
        system_dns: false,
    };
    match NodeRuntime::start_with_servers_and_extras(
        node_cfg,
        vec![],
        st.keys.clone(),
        actions,
        None,
        None,
        astmora_node_core::runtime::NodeRuntimeExtras {
            acp_runtime: None,
            state_dir: Some(st.state_dir.clone()),
            shared_updater: None,
            shared_netcap: Some(st.netcap.0.clone()),
        },
    )
    .await
    {
        Ok(runtime) => {
            runtime
                .exit_manager()
                .attach_store_and_restore(st.state_dir.join("exit_network.json"), None);
            if let Some(vip) = runtime.control().virtual_ip() {
                *st.virtual_ip.write().unwrap() = Some(vip.to_string());
            }
            let rt_arc = Arc::new(runtime);
            if let Some(router) = st.tun_router.lock().unwrap().clone() {
                rt_arc.attach_tun_router(router);
            }
            let server_url_str = body.server_url.trim().to_string();
            *st.server_url.write().unwrap() = Some(server_url_str.clone());
            *st.node_name.write().unwrap() = name.clone();
            *st.joined.write().unwrap() = true;
            *st.node_runtime.write().unwrap() = Some(rt_arc);
            st.save_persisted();
            spawn_mobile_node_supervisor(
                &tokio::runtime::Handle::current(),
                st.clone(),
                server_url_str,
                name,
                InboundMode::Unattended,
            );
            Json(json!({
                "ok": true,
                "node_id": st.keys.node_id(),
                "virtual_ip": st.current_virtual_ip(),
                "platform": platform.as_str(),
                "kind": kind.as_str(),
            }))
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct LocalInvokeBody {
    asset_id: String,
    action: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    virtual_display: Option<i32>,
    #[serde(default)]
    ai: bool,
}

async fn local_invoke(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
    Json(body): Json<LocalInvokeBody>,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let (server_url, access_key) = (
        st.server_url.read().unwrap().clone(),
        st.access_key.read().unwrap().clone(),
    );
    let (Some(url), Some(key)) = (server_url, access_key) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "server_url and access_key not configured" })),
        )
            .into_response();
    };
    let ctrl_keys = if *st.joined.read().unwrap() {
        st.keys.clone()
    } else {
        st.controller_keys.clone()
    };
    let session = match ControllerSession::connect(&url, key, ctrl_keys).await {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let link = match session
        .connect_asset(
            &body.asset_id,
            CapabilitySet::from_iter([Capability::Observe, Capability::Control, Capability::Exec]),
            vec![],
            body.ai,
        )
        .await
    {
        Ok(l) => l,
        Err(e) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let resp = ControllerSession::invoke_action(
        &link,
        &body.asset_id,
        &body.action,
        body.params,
        body.virtual_display,
    )
    .await;
    link.close().await;
    match resp {
        Ok(r) => Json(json!({ "ok": r.ok, "response": r })).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ResolveStreamBody {
    #[serde(default)]
    asset_id: Option<String>,
    #[serde(default)]
    dst_node_id: Option<String>,
    #[serde(default)]
    virtual_ip: Option<String>,
    #[serde(default)]
    port: Option<u16>,
}

async fn probe_udp_ping(addr: SocketAddr, timeout: Duration) -> bool {
    let Ok(sock) = tokio::net::UdpSocket::bind("0.0.0.0:0").await else {
        return false;
    };
    let mut sealer = wire::Sealer::plain();
    let ping = session::control::Msg::Ping { v: 1 };
    let mut pkt = Vec::with_capacity(64);
    sealer.seal(wire::Kind::Control, &session::control::encode(&ping), &mut pkt);
    if sock.send_to(&pkt, addr).await.is_err() {
        return false;
    }
    let mut buf = [0u8; 1024];
    let mut opener = wire::Opener::plain();
    let started = std::time::Instant::now();
    let deadline = started + timeout;
    let retry_at = started + (timeout / 2).max(Duration::from_millis(120));
    let mut retried = false;
    while let Some(rem) = deadline.checked_duration_since(std::time::Instant::now()) {
        let step = if !retried {
            retry_at
                .checked_duration_since(std::time::Instant::now())
                .unwrap_or(Duration::ZERO)
                .min(rem)
        } else {
            rem
        };
        match tokio::time::timeout(step, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) if from == addr => {
                if let Ok((kind, body)) = opener.open(&buf[..n])
                    && kind == wire::Kind::Control
                    && matches!(
                        session::control::decode(&body),
                        Some(session::control::Msg::Pong { .. })
                    )
                {
                    return true;
                }
            }
            Ok(Ok(_)) => continue,
            Err(_) if !retried => {
                retried = true;
                let _ = sock.send_to(&pkt, addr).await;
            }
            _ => break,
        }
    }
    false
}

async fn local_resolve_stream(
    State(st): State<Arc<SharedMobileState>>,
    headers: HeaderMap,
    Json(body): Json<ResolveStreamBody>,
) -> impl IntoResponse {
    if !check_local_token(&headers, &st.console_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok": false, "error": "unauthorized"})),
        )
            .into_response();
    }
    let port = body.port.filter(|&p| p >= 1024).unwrap_or(ANDROID_STREAM_PORT);
    let tun_active = st.tun_router.lock().unwrap().is_some();

    // 1) Request one grant for BOTH same-LAN direct probe AND zero-HoL PeerLink Ch1 UDP tunnel!
    // Prefer LAN -> PeerLink Ch1 over Android TUN so 60fps video skips 4 kernel TUN fd syscalls
    // per packet and avoids TUN MTU encapsulation overhead, while still falling back to TUN below.
    let mut last_err: Option<String> = None;
    let maybe_nr = st.node_runtime.read().unwrap().clone();
    if let Some(ref nr) = maybe_nr
        && let Some(nid) = body
            .dst_node_id
            .as_deref()
            .and_then(|s| s.trim().parse::<NodeId>().ok())
    {
        let session_id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        let udp_rule = TargetRule::local_port(PortProtocol::Udp, port).ok();
        let targets = udp_rule.into_iter().collect();
        match nr
            .control()
            .request_connect_node(
                session_id,
                nid,
                None,
                CapabilitySet::from_iter([Capability::Observe, Capability::PortForward]),
                targets,
            )
            .await
        {
            Ok(grant) => {
                // 1a) Concurrent same-LAN direct UDP fast path (0.3ms RTT when sharing Wi-Fi, <=200ms total).
                // Strictly restrict to EndpointKind::Lan: never probe EndpointKind::Mapped (NAT/host
                // reflexive IPs, e.g. a KVM host running MoraLink on :16890 for a NATed VM guest).
                let mut seen = std::collections::HashSet::new();
                let mut lan_set = tokio::task::JoinSet::new();
                for ep in &grant.dst_endpoints {
                    if ep.kind == EndpointKind::Lan
                        && let std::net::IpAddr::V4(ip) = ep.addr.ip()
                        && ip.is_private()
                        && !ip.is_loopback()
                        && !ip.is_unspecified()
                        && seen.insert(ip)
                    {
                        let cand = SocketAddr::from((ip, port));
                        lan_set.spawn(async move {
                            if probe_udp_ping(cand, Duration::from_millis(200)).await {
                                Some(cand)
                            } else {
                                None
                            }
                        });
                    }
                }
                while let Some(res) = lan_set.join_next().await {
                    if let Ok(Some(cand)) = res {
                        lan_set.abort_all();
                        return Json(json!({
                            "ok": true,
                            "addr": cand.to_string(),
                            "via": "lan",
                        }))
                        .into_response();
                    }
                }

                // 1b) Cross-WAN TUN-less PeerLink Ch1 zero-HoL encrypted UDP tunnel!
                // Reuses the node's STUN-mapped PeerLinkEndpoint socket for simultaneous NAT punching,
                // with Relay head-start, automatic Relay -> Direct hot-upgrade, and Direct -> Relay failover.
                // If the long-lived endpoint socket fails (common on Android after Wi-Fi <-> Cellular
                // transitions or Doze wake), immediately retry once with a fresh ephemeral UDP socket.
                let direct_candidates: Vec<SocketAddr> =
                    grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
                let link_res = match nr
                    .endpoint()
                    .connect(ConnectConfig {
                        session_id: grant.session_id,
                        local_keys: st.keys.clone(),
                        remote_node_id: grant.dst_node_id,
                        remote_ed25519_pub: grant.dst_ed25519_pub,
                        remote_x25519_pub: grant.dst_x25519_pub,
                        direct_candidates,
                        relay_addr: grant.relay_addrs.first().copied(),
                        signed_ticket: grant.ticket,
                        signed_relay_ticket: Some(grant.relay_ticket),
                        is_ai_automation: false,
                        idle_timeout: Some(Duration::from_secs(600)),
                    })
                    .await
                {
                    Ok(link) => Ok(link),
                    Err(first_err) => {
                        tracing::warn!(
                            error = %first_err,
                            dst = %nid,
                            "PeerLinkEndpoint connect failed in local_resolve_stream; retrying with fresh ephemeral UDP socket"
                        );
                        let retry_session_id = session_id.wrapping_add(1).max(1);
                        let retry_targets = TargetRule::local_port(PortProtocol::Udp, port)
                            .ok()
                            .into_iter()
                            .collect();
                        match nr
                            .control()
                            .request_connect_node(
                                retry_session_id,
                                nid,
                                None,
                                CapabilitySet::from_iter([
                                    Capability::Observe,
                                    Capability::PortForward,
                                ]),
                                retry_targets,
                            )
                            .await
                        {
                            Ok(retry_grant) => {
                                let retry_direct: Vec<SocketAddr> = retry_grant
                                    .dst_endpoints
                                    .into_iter()
                                    .map(|e| e.addr)
                                    .collect();
                                PeerLink::connect(ConnectConfig {
                                    session_id: retry_grant.session_id,
                                    local_keys: st.keys.clone(),
                                    remote_node_id: retry_grant.dst_node_id,
                                    remote_ed25519_pub: retry_grant.dst_ed25519_pub,
                                    remote_x25519_pub: retry_grant.dst_x25519_pub,
                                    direct_candidates: retry_direct,
                                    relay_addr: retry_grant.relay_addrs.first().copied(),
                                    signed_ticket: retry_grant.ticket,
                                    signed_relay_ticket: Some(retry_grant.relay_ticket),
                                    is_ai_automation: false,
                                    idle_timeout: Some(Duration::from_secs(600)),
                                })
                                .await
                                .map_err(|retry_err| {
                                    format!(
                                        "P2P connect failed ({first_err}); ephemeral retry failed ({retry_err})"
                                    )
                                })
                            }
                            Err(grant_err) => Err(format!(
                                "P2P connect failed ({first_err}); retry grant failed ({grant_err})"
                            )),
                        }
                    }
                };
                match link_res {
                    Ok(link) => {
                        let link = Arc::new(link);
                        match LocalCh1UdpTunnel::start_loopback(
                            link,
                            "127.0.0.1:0".parse().unwrap(),
                            port,
                            Some(Duration::from_secs(120)),
                            true,
                        )
                        .await
                        {
                            Ok(tunnel) => {
                                let local_addr = tunnel.local_addr();
                                if probe_udp_ping(local_addr, Duration::from_millis(1200)).await {
                                    let snap = tunnel.link().path_snapshot();
                                    let path_kind = match snap.kind {
                                        PeerPathKind::Direct => "direct",
                                        PeerPathKind::Relay => "relay",
                                    };
                                    let key = format!("{nid}:{port}");
                                    let old = st.active_ch1_tunnels.lock().unwrap().insert(
                                        key,
                                        ActiveCh1Tunnel {
                                            tunnel,
                                            _session: None,
                                        },
                                    );
                                    if let Some(old_entry) = old {
                                        old_entry.tunnel.stop().await;
                                        drop(old_entry._session);
                                    }
                                    return Json(json!({
                                        "ok": true,
                                        "addr": local_addr.to_string(),
                                        "via": "p2p_ch1_udp",
                                        "path_kind": path_kind,
                                        "rtt_ms": snap.rtt_ms,
                                    }))
                                    .into_response();
                                }
                                last_err = Some(format!(
                                    "Ch1 tunnel Ping timeout (target port {port} did not Pong)"
                                ));
                                tunnel.stop().await;
                            }
                            Err(e) => {
                                last_err = Some(format!("Ch1 loopback bind failed: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }
            Err(e) => {
                last_err = Some(format!("request_connect_node failed: {e}"));
            }
        }
    }

    // 1c) Logged-in human ControllerSession fallback (works both before joining AND when joined
    // without explicit device-to-device LinkRules): authenticates with the personal access_key so
    // native 60fps P2P Ch1 UDP works immediately for every asset visible to the user.
    let (server_url, access_key) = (
        st.server_url.read().unwrap().clone(),
        st.access_key.read().unwrap().clone(),
    );
    if let (Some(url), Some(key), Some(asset_id)) = (
        server_url,
        access_key,
        body.asset_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        let ctrl_keys = if *st.joined.read().unwrap() {
            st.keys.clone()
        } else {
            st.controller_keys.clone()
        };
        match ControllerSession::connect(&url, key, ctrl_keys).await {
            Ok(session) => {
                let udp_rule = TargetRule::local_port(PortProtocol::Udp, port).ok();
                let targets = udp_rule.into_iter().collect();
                match session
                    .connect_asset(
                        asset_id,
                        CapabilitySet::from_iter([Capability::Observe, Capability::PortForward]),
                        targets,
                        false,
                    )
                    .await
                {
                    Ok(link) => {
                        match LocalCh1UdpTunnel::start_loopback(
                            link,
                            "127.0.0.1:0".parse().unwrap(),
                            port,
                            Some(Duration::from_secs(120)),
                            true,
                        )
                        .await
                        {
                            Ok(tunnel) => {
                                let local_addr = tunnel.local_addr();
                                if probe_udp_ping(local_addr, Duration::from_millis(1200)).await {
                                    let snap = tunnel.link().path_snapshot();
                                    let path_kind = match snap.kind {
                                        PeerPathKind::Direct => "direct",
                                        PeerPathKind::Relay => "relay",
                                    };
                                    let tkey = format!("asset:{asset_id}:{port}");
                                    let old = st.active_ch1_tunnels.lock().unwrap().insert(
                                        tkey,
                                        ActiveCh1Tunnel {
                                            tunnel,
                                            _session: Some(session),
                                        },
                                    );
                                    if let Some(old_entry) = old {
                                        old_entry.tunnel.stop().await;
                                        drop(old_entry._session);
                                    }
                                    return Json(json!({
                                        "ok": true,
                                        "addr": local_addr.to_string(),
                                        "via": "p2p_ch1_udp",
                                        "path_kind": path_kind,
                                        "rtt_ms": snap.rtt_ms,
                                    }))
                                    .into_response();
                                }
                                last_err = Some(format!(
                                    "ControllerSession Ch1 Ping timeout (port {port})"
                                ));
                                tunnel.stop().await;
                            }
                            Err(e) => {
                                last_err = Some(format!("Ch1 loopback bind failed: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        last_err = Some(format!("ControllerSession connect_asset failed: {e}"));
                    }
                }
            }
            Err(e) => {
                last_err = Some(format!("ControllerSession connect failed: {e}"));
            }
        }
    } else if last_err.is_none() {
        last_err = Some("local mobile node runtime not joined".into());
    }

    // 2) Fallback: if Android TUN/VPN is active and virtual_ip actually responds to Ping, use TUN directly.
    // Never blindly return an unverified VIP: `AstmoraVpnService` excludes `ai.astmora.moralink` via
    // `addDisallowedApplication` (to prevent VPN loops) and desktop hosts bind `127.0.0.1:16890`
    // loopback-only, so an unverified VIP guarantees a 5s handshake timeout and silent ViewerActivity exit.
    if tun_active
        && let Some(vip) = body
            .virtual_ip
            .as_deref()
            .and_then(|s| s.trim().parse::<Ipv4Addr>().ok())
    {
        let tun_addr = SocketAddr::from((vip, port));
        if probe_udp_ping(tun_addr, Duration::from_millis(300)).await {
            return Json(json!({ "ok": true, "addr": tun_addr.to_string(), "via": "tun" }))
                .into_response();
        }
    }

    if let Some(ref reason) = last_err {
        tracing::warn!(reason = %reason, "mobile local_resolve_stream falling back to Web stream");
    }
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "ok": false,
            "fallback_web": true,
            "detail": last_err,
            "error": "直连与 P2P Ch1 隧道暂不可达，已自动切换至网页版流畅串流"
        })),
    )
        .into_response()
}

unsafe fn cstr_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

fn json_result_to_cstr(result: std::thread::Result<Result<Value, String>>) -> *mut c_char {
    let val = match result {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => json!({ "ok": false, "error": e }),
        Err(_) => json!({ "ok": false, "error": "panic across FFI boundary" }),
    };
    let text = serde_json::to_string(&val)
        .unwrap_or_else(|_| r#"{"ok":false,"error":"json encode failed"}"#.into());
    CString::new(text)
        .unwrap_or_else(|_| CString::new(r#"{"ok":false,"error":"nul byte"}"#).unwrap())
        .into_raw()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_bundle_id_route_planner_and_lifecycle() {
        let bid = unsafe { CStr::from_ptr(astmora_bundle_id()) }
            .to_str()
            .unwrap();
        assert_eq!(bid, "ai.astmora.moralink");

        // Test unified RoutePlanner over C-ABI for Android SDK 35.
        let req = CString::new(
            json!({
                "platform": { "platform": "android", "sdk": 35 },
                "mandatory_routes": ["100.64.0.2/32"],
                "exit_enabled": true,
                "bypass": { "bypass_lan": true, "bypass_china_ips": true, "exclude_routes": [] }
            })
            .to_string(),
        )
        .unwrap();
        let out_ptr = unsafe { astmora_plan_routes_json(req.as_ptr()) };
        let out_str = unsafe { CStr::from_ptr(out_ptr) }
            .to_str()
            .unwrap()
            .to_string();
        unsafe { astmora_string_free(out_ptr) };
        let parsed: Value = serde_json::from_str(&out_str).unwrap();
        assert_eq!(parsed["ok"], true);
        let total = parsed["plan"]["included"].as_array().unwrap().len()
            + parsed["plan"]["excluded"].as_array().unwrap().len();
        assert!(total <= astmora_tun::MAX_ANDROID_VPN_ROUTES);

        // Test start -> status -> stop lifecycle.
        let dir = std::env::temp_dir().join(format!("astmora-mob-test-{}", Uuid::now_v7()));
        let cfg = CString::new(
            json!({
                "state_dir": dir,
                "mode": "console",
                "node_name": "test-phone"
            })
            .to_string(),
        )
        .unwrap();
        let handle = unsafe { astmora_start(cfg.as_ptr()) };
        assert!(!handle.is_null());

        let st_ptr = unsafe { astmora_status_json(handle) };
        let st_str = unsafe { CStr::from_ptr(st_ptr) }
            .to_str()
            .unwrap()
            .to_string();
        unsafe { astmora_string_free(st_ptr) };
        let st: Value = serde_json::from_str(&st_str).unwrap();
        assert_eq!(st["ok"], true);
        assert_eq!(st["bundle_id"], "ai.astmora.moralink");
        assert_eq!(st["mode"], "console");
        assert!(
            st["console_url"]
                .as_str()
                .unwrap()
                .starts_with("http://127.0.0.1:")
        );

        unsafe { astmora_stop(handle) };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c_abi_verify_release_manifest_rejects_unsigned_and_tampered() {
        let unsigned = CString::new(
            json!({
                "app": "moralink",
                "channel": "stable",
                "version_code": 15,
                "version_name": "0.1.12",
                "platform": "android-full",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 1024,
                "signature": ""
            })
            .to_string(),
        )
        .unwrap();
        let ptr = unsafe { astmora_verify_release_manifest(unsigned.as_ptr()) };
        let res_str = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_string();
        unsafe { astmora_string_free(ptr) };
        let parsed: Value = serde_json::from_str(&res_str).unwrap();
        assert_eq!(parsed["ok"], false);

        let bad_sig = CString::new(
            json!({
                "app": "moralink",
                "channel": "stable",
                "version_code": 15,
                "version_name": "0.1.12",
                "platform": "android-full",
                "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                "size_bytes": 1024,
                "signature": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
            })
            .to_string(),
        )
        .unwrap();
        let ptr2 = unsafe { astmora_verify_release_manifest(bad_sig.as_ptr()) };
        let res_str2 = unsafe { CStr::from_ptr(ptr2) }.to_str().unwrap().to_string();
        unsafe { astmora_string_free(ptr2) };
        let parsed2: Value = serde_json::from_str(&res_str2).unwrap();
        assert_eq!(parsed2["ok"], false);
    }

    #[tokio::test]
    async fn mobile_console_proxy_enforces_auth_strips_query_token_and_bridges_ws() {
        use axum::extract::ws::Message as AxumWsMsg;
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message as ClientWsMsg;

        let upstream_router = Router::new()
            .route(
                "/api/v1/ops/assets/{id}/config",
                get(|Path(id): Path<String>, headers: HeaderMap| async move {
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    Json(json!({ "ok": true, "asset_id": id, "auth": auth }))
                }),
            )
            .route(
                "/api/v1/ops/ssh/{id}/sftp/download",
                get(|Path(id): Path<String>, req: Request| async move {
                    let auth = req
                        .headers()
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let query = req.uri().query().unwrap_or("").to_string();
                    Json(json!({ "ok": true, "asset_id": id, "auth": auth, "query": query }))
                }),
            )
            .route(
                "/ws/v1/ops/ssh/{id}/pty",
                get(
                    |Path(id): Path<String>,
                     Query(q): Query<HashMap<String, String>>,
                     ws: WebSocketUpgrade| async move {
                        ws.on_upgrade(move |mut sock| async move {
                            let hello = json!({
                                "asset_id": id,
                                "token": q.get("token").cloned().unwrap_or_default(),
                                "cols": q.get("cols").cloned().unwrap_or_default(),
                                "rows": q.get("rows").cloned().unwrap_or_default(),
                            })
                            .to_string();
                            let _ = sock.send(AxumWsMsg::Text(hello.into())).await;
                            while let Some(Ok(msg)) = sock.next().await {
                                match msg {
                                    AxumWsMsg::Binary(b) => {
                                        let _ = sock.send(AxumWsMsg::Binary(b)).await;
                                    }
                                    AxumWsMsg::Close(_) => break,
                                    _ => {}
                                }
                            }
                        })
                    },
                ),
            );

        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let up_task = tokio::spawn(async move {
            let _ = axum::serve(up_listener, upstream_router).await;
        });

        let dir = std::env::temp_dir().join(format!("astmora-mob-proxy-{}", Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let console_token = "mob_test_console_tok".to_string();
        let real_access_key = "real_access_key_xyz".to_string();
        let keys = Arc::new(NodeKeypair::generate());
        let controller_keys = Arc::new(NodeKeypair::generate());

        let mob_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mob_addr = mob_listener.local_addr().unwrap();
        let state = Arc::new(SharedMobileState {
            state_dir: dir.clone(),
            mode: MobileFlavorMode::Full,
            inbound_mode: InboundMode::Unattended,
            keys,
            controller_keys,
            node_name: RwLock::new("test-phone".into()),
            device_kind: RwLock::new(Some("phone".into())),
            virtual_ip: RwLock::new(None),
            allow_ai_agent: AtomicBool::new(false),
            agent_virtual_only: AtomicBool::new(true),
            server_url: RwLock::new(Some(format!("http://{up_addr}"))),
            access_key: RwLock::new(Some(real_access_key.clone())),
            joined: RwLock::new(false),
            console_token: console_token.clone(),
            console_addr: mob_addr,
            http_client: build_mobile_http_client(),
            node_runtime: RwLock::new(None),
            tun_router: Mutex::new(None),
            vpn_exit_routes_installed: AtomicBool::new(false),
            vpn_installed_subnets: Mutex::new(Vec::new()),
            active_ch1_tunnels: Mutex::new(std::collections::HashMap::new()),
            stopped: Arc::new(AtomicBool::new(false)),
            node_supervisor_started: AtomicBool::new(false),
            reconnect_notify: Arc::new(tokio::sync::Notify::new()),
            netcap: std::panic::AssertUnwindSafe(astmora_netcap::NetcapManager::new(None).unwrap()),
        });
        let mob_task = tokio::spawn(async move {
            let _ = axum::serve(mob_listener, build_mobile_console_router(state)).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{mob_addr}");

        // 1. Reject missing or wrong token with 401
        let r_unauth = client
            .get(format!("{base}/api/v1/ops/assets/a1/config"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

        let r_bad_tok = client
            .get(format!("{base}/api/v1/ops/assets/a1/config"))
            .bearer_auth("wrong_token")
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad_tok.status(), StatusCode::UNAUTHORIZED);

        // 2. Reject cross-origin requests via enforce_loopback_guard (403)
        let r_origin = client
            .get(format!("{base}/api/v1/ops/assets/a1/config"))
            .bearer_auth(&console_token)
            .header(header::ORIGIN, "https://evil.example")
            .send()
            .await
            .unwrap();
        assert_eq!(r_origin.status(), StatusCode::FORBIDDEN);

        // 3. Reject path traversal (400) & internal local-bridge (403)
        let r_trav = client
            .get(format!("{base}/api/v1/ops/..%2fsecret"))
            .bearer_auth(&console_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r_trav.status(), StatusCode::BAD_REQUEST);

        let r_bridge = client
            .get(format!("{base}/api/v1/ops/local-bridge/test"))
            .bearer_auth(&console_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r_bridge.status(), StatusCode::FORBIDDEN);

        // 4. Proxy HTTP GET replacing local console_token with real server access_key
        let r_ok = client
            .get(format!("{base}/api/v1/ops/assets/a1/config"))
            .bearer_auth(&console_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), StatusCode::OK);
        let body_ok: Value = r_ok.json().await.unwrap();
        assert_eq!(body_ok["asset_id"], "a1");
        assert_eq!(body_ok["auth"], format!("Bearer {real_access_key}"));

        // 5. Proxy SFTP download URL with `?token=console_token`: must strip `token` from query & set Bearer real key
        let r_sftp = client
            .get(format!(
                "{base}/api/v1/ops/ssh/a1/sftp/download?path=%2Fetc%2Fhosts&token={console_token}"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(r_sftp.status(), StatusCode::OK);
        let body_sftp: Value = r_sftp.json().await.unwrap();
        assert_eq!(body_sftp["auth"], format!("Bearer {real_access_key}"));
        assert_eq!(body_sftp["query"], "path=%2Fetc%2Fhosts");

        // 6. Reject unauthenticated WebSocket PTY
        let ws_unauth_url = format!("ws://{mob_addr}/ws/v1/ops/ssh/a1/pty?cols=80&rows=24");
        assert!(tokio_tungstenite::connect_async(&ws_unauth_url).await.is_err());

        // 7. Proxy WebSocket PTY replacing `?token=` and preserving params + binary payload
        let ws_ok_url = format!(
            "ws://{mob_addr}/ws/v1/ops/ssh/a1/pty?token={console_token}&cols=80&rows=24"
        );
        let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_ok_url).await.unwrap();
        let first = ws_stream.next().await.unwrap().unwrap();
        let hello_json: Value = match first {
            ClientWsMsg::Text(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected text hello frame, got {other:?}"),
        };
        assert_eq!(hello_json["asset_id"], "a1");
        assert_eq!(hello_json["token"], real_access_key);
        assert_eq!(hello_json["cols"], "80");
        assert_eq!(hello_json["rows"], "24");

        ws_stream
            .send(ClientWsMsg::Binary(b"ls -la\r\n".to_vec().into()))
            .await
            .unwrap();
        let echoed = ws_stream.next().await.unwrap().unwrap();
        assert_eq!(
            echoed,
            ClientWsMsg::Binary(b"ls -la\r\n".to_vec().into())
        );
        let _ = ws_stream.close(None).await;

        // 8. POST /api/local/logout clears access_key and subsequent proxy returns 503
        let r_logout = client
            .post(format!("{base}/api/local/logout"))
            .bearer_auth(&console_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r_logout.status(), StatusCode::OK);
        let r_after_logout = client
            .get(format!("{base}/api/v1/ops/assets/a1/config"))
            .bearer_auth(&console_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r_after_logout.status(), StatusCode::SERVICE_UNAVAILABLE);

        mob_task.abort();
        up_task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

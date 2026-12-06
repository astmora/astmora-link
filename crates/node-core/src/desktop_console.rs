//! Persistent unified Desktop All-in-One Console (`ctl` + `node`) HTTP/WS server & shared state.
//!
//! Unlike standalone `local_console.rs` (which lives inside a connected `NodeRuntime`), this
//! router binds `127.0.0.1:16889` ONCE when the desktop application starts and stays alive
//! permanently — before login, before joining a server, during reconnects, and in controller-only
//! mode — matching Android's unified `full` experience on Windows/Linux/macOS.

use crate::actions::ActionRegistry;
use crate::android_shell_boost::maybe_boost_android_shell_host_async;
use crate::client::HttpControlClient;
use crate::console_common::{
    AndroidBoostRequest, DEFAULT_STREAM_UDP_PORT, OpenNativeRemoteRequest, ResolvedUdpStreamTarget,
    SELF_LOOP_WS_ERROR_MSG, SelfNodeIdentity, SkillManageBody, TogglePortForwardRequest,
    actions_with_stream, advertised_stream_udp_port, boost_android_phone_before_stream,
    bridge_ws_streams, build_bridge_target, build_remote_window_title,
    build_server_ws_fallback_url, check_bearer, constant_time_eq, detect_native_viewers,
    effective_stream_udp_port,
    enforce_loopback_guard, enrich_topology_response, execute_android_boost, execute_rdp_launch,
    extract_control_key, extract_ws_access_token, forwards_create_response,
    forwards_delete_response, forwards_list_response, forwards_toggle_response,
    generate_local_token, handle_skills_get, handle_skills_install, handle_skills_sync_profile,
    handle_skills_uninstall, internal_ws_stream_with, is_self_remote_target,
    launch_native_moralink_viewer, local_ws_asset_acp_proxy_to, local_ws_ops_proxy_to,
    prepare_rdp_launch,
    probe_udp_stream_reachable, proxy_control_plane_api_core, recommended_stream_params,
    resolve_remote_mode, self_invoke_forbidden_response, self_loop_open_error_response,
    send_ws_fatal_error, serve_embedded_index, serve_local_asset, serve_local_favicon,
    serve_local_favicon_ico, serve_local_manifest,
    spawn_ephemeral_tcp_tunnel, terminate_previous_viewers, unauthorized_response,
    viewer_keys_for_port,
};
use crate::exit_network::{
    ExitNetworkConfig, ExitNetworkStatus, ExitNetworkUpdate, parse_bypass_rules,
};
use crate::local_console::{
    LocalConsoleState, boost_android_for_live_node, handle_local_stream_ws, latency_report,
    local_api_android_boost_inner, local_api_remote_open_inner, local_api_topology_inner,
    process_boot_id,
};
use crate::port_forward::CreatePortForwardRequest;
use crate::runtime::ControllerSession;
use crate::udp_tunnel::LocalCh1UdpTunnel;
use crate::ws_bridge::{WebSessionRegistry, handle_ws_stream};
use astmora_control_proto::{AssetKind, JoinNodeRequest, LoginRequest, Platform};
use astmora_identity::{Capability, CapabilitySet, NodeKeypair, PortProtocol, TargetRule};
use astmora_p2p::PeerPathKind;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, delete, get, post};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Standard per-user persistent state directory for the unified desktop app (`ctl` + `node`).
pub fn default_unified_state_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local).join("moralink");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile).join(".moralink");
        }
        PathBuf::from(".astmora-node")
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("MoraLink");
        }
        PathBuf::from(".astmora-node")
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg).join("astmora-link").join("node");
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("astmora-link")
                .join("node");
        }
        PathBuf::from(".astmora-node")
    }
}

/// Best-effort default human-friendly device name for onboarding this computer.
pub fn default_device_name() -> String {
    for env_key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(v) = std::env::var(env_key) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    #[cfg(unix)]
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if cfg!(target_os = "windows") {
        "Windows-PC".into()
    } else if cfg!(target_os = "macos") {
        "Mac-Desktop".into()
    } else {
        "Linux-Desktop".into()
    }
}

/// Hook for querying (`None`) or setting (`Some(enable)`) OS login autostart (e.g., Windows HKCU Run).
pub type AutostartHook = Arc<dyn Fn(Option<bool>) -> Result<bool, String> + Send + Sync>;

/// Persisted `node.json` schema — 100% compatible with CLI `astmora-node join` & `run`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedNodeState {
    pub server_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_urls: Vec<String>,
    pub node_name: String,
    pub domain_id: String,
    pub virtual_ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_cidr: Option<String>,
    pub primary_asset_id: String,
}

fn default_lan_web_port() -> u16 {
    crate::lan_web::DEFAULT_LAN_WEB_PORT
}

/// Persisted `desktop.json` schema storing controller login session and desktop node preferences.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DesktopAppConfig {
    #[serde(default)]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_urls: Vec<String>,
    #[serde(default)]
    pub access_key: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub node_name: Option<String>,
    #[serde(default)]
    pub inbound_mode: Option<String>,
    #[serde(default)]
    pub node_enabled: Option<bool>,
    #[serde(default)]
    pub allow_ai: Option<bool>,
    /// Whether the password-protected LAN Web Console listener (`0.0.0.0:<lan_web_port>`) is enabled.
    #[serde(default)]
    pub lan_web_enabled: bool,
    /// TCP port for the optional LAN Web Console listener (default: `16899`).
    #[serde(default = "default_lan_web_port")]
    pub lan_web_port: u16,
    /// Argon2id password hash required to unlock the LAN Web Console from other LAN devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_web_password_hash: Option<String>,
    /// Whether the user requested mounting the OS L3 TUN/Wintun virtual NIC in desktop app mode.
    #[serde(default)]
    pub tun_enabled: Option<bool>,
}

/// Commands sent from local HTTP API handlers to the background `NodeRuntime` supervisor loop.
#[derive(Debug, Clone)]
pub enum SupervisorCmd {
    StartOrReconnect,
    StopNode,
}

/// Lightweight status snapshot polled by the Windows System Tray (or CLI `status`).
#[derive(Debug, Clone)]
pub struct DesktopStatusSnapshot {
    pub server_url: Option<String>,
    pub has_access_key: bool,
    pub joined: bool,
    pub node_running: bool,
    pub node_connecting: bool,
    pub node_name: String,
    pub virtual_ip: Option<String>,
    pub local_url: String,
    pub autostart_enabled: bool,
    pub app_version_name: String,
    pub app_version_code: u32,
    pub update_available_version: Option<String>,
}

pub struct UnifiedDesktopState {
    pub boot_id: String,
    pub state_dir: PathBuf,
    pub keys: Arc<NodeKeypair>,
    pub token: String,
    pub local_api_port: u16,
    /// Optional external Console UI URL (e.g. `http://127.0.0.1:16889` hosted by `moralink-console`).
    pub console_ui_url: RwLock<Option<String>>,
    pub stream_port: Option<u16>,
    pub native_viewer_supported: bool,
    /// Startup CLI `--tun` default used when `desktop.json` has no explicit `tun_enabled` toggle.
    pub cli_tun_default: AtomicBool,
    /// Monotonically bumped by the background node supervisor whenever a reconnect/stop cycle settles.
    pub supervisor_gen: AtomicU64,
    pub config: RwLock<DesktopAppConfig>,
    pub node_state: RwLock<Option<PersistedNodeState>>,
    pub live_node: RwLock<Option<Arc<LocalConsoleState>>>,
    pub node_connecting: AtomicBool,
    pub node_error: RwLock<Option<String>>,
    pub tun_error: RwLock<Option<String>>,
    pub ws_sessions: Arc<WebSessionRegistry>,
    pub http_client: reqwest::Client,
    pub supervisor_tx: mpsc::UnboundedSender<SupervisorCmd>,
    pub autostart_hook: Option<AutostartHook>,
    pub active_ctl_viewers: std::sync::Mutex<HashMap<String, u32>>,
    /// Warm persistent STUN-advertised `ControllerSession` reused in controller-only mode
    /// (keyed by `(server_url, access_key)`) so P2P dials hit 1-RTT Direct without re-running STUN!
    pub controller_session:
        tokio::sync::Mutex<Option<(String, String, Arc<ControllerSession>)>>,
    /// Dynamic password-protected LAN Web Console gateway (`0.0.0.0:<lan_web_port>`).
    pub lan_web: crate::lan_web::LanWebState,
    /// Local ACP scanner & streaming AI chat runtime.
    pub acp_chat: Arc<crate::acp_chat::AcpChatState>,
    /// In-app self-updater backed by Astmora Release Center.
    pub updater: Arc<crate::updater::SelfUpdater>,
    /// Built-in HTTP/HTTPS/WS MITM + L3 TUN packet capture manager (always available locally).
    pub netcap: Arc<astmora_netcap::NetcapManager>,
    /// Cached `PeerLink` pool for cross-device collaborative packet capture (`/api/local/netcap/remote/*`).
    pub remote_netcap_pool: Arc<crate::netcap_remote::RemoteNetcapPool>,
    /// Local-first Ops engine (SSH / SQL / Redis / Docker / S3 / HTTP):
    /// dials directly from this local machine when no proxy Connector is configured,
    /// or opens a direct P2P PeerLink tunnel to the configured Connector node.
    #[cfg(feature = "local-ops")]
    pub local_ops: Arc<astmora_ops::OpsState<crate::local_ops::LocalNodeOpsBackend>>,
}

impl UnifiedDesktopState {
    pub fn new(
        state_dir: PathBuf,
        keys: Arc<NodeKeypair>,
        local_api_port: u16,
        stream_port: Option<u16>,
        native_viewer_supported: bool,
        supervisor_tx: mpsc::UnboundedSender<SupervisorCmd>,
        autostart_hook: Option<AutostartHook>,
    ) -> Arc<Self> {
        let mut config = load_desktop_config(&state_dir);
        let node_state = load_node_state(&state_dir);

        // Migrate / harmonize server_url & access_key from existing `node.json` or `profile.json`.
        if config.server_url.is_none()
            && let Some(ns) = &node_state
            && !ns.server_url.trim().is_empty()
        {
            config.server_url = Some(ns.server_url.clone());
        }
        if config.server_urls.is_empty()
            && let Some(ns) = &node_state
            && !ns.server_urls.is_empty()
        {
            config.server_urls = ns.server_urls.clone();
        }
        if config.node_name.is_none()
            && let Some(ns) = &node_state
            && !ns.node_name.trim().is_empty()
        {
            config.node_name = Some(ns.node_name.clone());
        }
        if (config.server_url.is_none()
            || config.access_key.is_none()
            || config.server_urls.is_empty())
            && let Ok(bytes) = std::fs::read(state_dir.join("profile.json"))
            && let Ok(val) = serde_json::from_slice::<Value>(&bytes)
        {
            if config.server_url.is_none()
                && let Some(s) = val.get("server_url").and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                config.server_url = Some(s.trim().to_string());
            }
            if config.server_urls.is_empty()
                && let Some(arr) = val.get("server_urls").and_then(Value::as_array)
            {
                let urls: Vec<String> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().trim_end_matches('/').to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if !urls.is_empty() {
                    config.server_urls = urls;
                }
            }
            if config.access_key.is_none()
                && let Some(k) = val.get("access_key").and_then(Value::as_str)
                && !k.trim().is_empty()
            {
                config.access_key = Some(k.trim().to_string());
            }
        }
        if config.node_name.is_none() {
            config.node_name = Some(default_device_name());
        }
        if config.inbound_mode.is_none() {
            config.inbound_mode = Some("unattended".into());
        }
        if config.allow_ai.is_none() {
            config.allow_ai = Some(true);
        }
        if config.node_enabled.is_none() {
            config.node_enabled = Some(node_state.is_some());
        }

        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let acp_chat = crate::acp_chat::AcpChatState::new(&state_dir);
        let updater = crate::updater::SelfUpdater::new(state_dir.clone());
        updater.set_desktop_app(true);
        let netcap = astmora_netcap::NetcapManager::new(Some(state_dir.join("netcap")))
            .or_else(|_| astmora_netcap::NetcapManager::new(None))
            .expect("netcap manager init");
        let remote_netcap_pool = Arc::new(crate::netcap_remote::RemoteNetcapPool::new());

        Arc::new_cyclic(|weak: &std::sync::Weak<Self>| {
            #[cfg(feature = "local-ops")]
            let local_ops = {
                let w_url = weak.clone();
                let w_live = weak.clone();
                let backend = crate::local_ops::LocalNodeOpsBackend::new(
                    http_client.clone(),
                    keys.node_id(),
                    keys.clone(),
                    Arc::new(move || w_url.upgrade().and_then(|s| s.current_server_url())),
                    Arc::new(move || {
                        w_live
                            .upgrade()
                            .and_then(|s| s.live_node.read().unwrap().clone())
                    }),
                );
                astmora_ops::OpsState::new(backend)
            };
            #[cfg(not(feature = "local-ops"))]
            let _ = weak;

            Self {
                boot_id: process_boot_id(),
                state_dir,
                keys,
                token: generate_local_token(),
                local_api_port,
                console_ui_url: RwLock::new(None),
                stream_port,
                native_viewer_supported,
                cli_tun_default: AtomicBool::new(false),
                supervisor_gen: AtomicU64::new(0),
                config: RwLock::new(config),
                node_state: RwLock::new(node_state),
                live_node: RwLock::new(None),
                node_connecting: AtomicBool::new(false),
                node_error: RwLock::new(None),
                tun_error: RwLock::new(None),
                ws_sessions: Arc::new(WebSessionRegistry::new()),
                http_client,
                supervisor_tx,
                autostart_hook,
                active_ctl_viewers: std::sync::Mutex::new(HashMap::new()),
                controller_session: tokio::sync::Mutex::new(None),
                lan_web: crate::lan_web::LanWebState::new(),
                acp_chat,
                updater,
                netcap,
                remote_netcap_pool,
                #[cfg(feature = "local-ops")]
                local_ops,
            }
        })
    }

    pub fn set_console_ui_url(&self, url: Option<String>) {
        *self.console_ui_url.write().unwrap() = url;
    }

    pub async fn get_or_connect_controller_session(
        &self,
        server_url: &str,
        access_key: &str,
    ) -> Result<Arc<ControllerSession>, crate::client::NodeCoreError> {
        let mut guard = self.controller_session.lock().await;
        if let Some((ref cached_url, ref cached_key, ref sess)) = *guard
            && cached_url == server_url
            && cached_key == access_key
            && !sess.is_closed()
        {
            return Ok(sess.clone());
        }
        let fresh = Arc::new(
            ControllerSession::connect(server_url, access_key.to_string(), self.keys.clone())
                .await?,
        );
        *guard = Some((
            server_url.to_string(),
            access_key.to_string(),
            fresh.clone(),
        ));
        Ok(fresh)
    }

    pub async fn invalidate_controller_session(&self, failed: &Arc<ControllerSession>) {
        let mut guard = self.controller_session.lock().await;
        if let Some((_, _, ref cur)) = *guard
            && Arc::ptr_eq(cur, failed)
        {
            *guard = None;
        }
    }

    /// Connects to an asset via the cached warm `ControllerSession`, transparently invalidating
    /// and reconnecting ONCE if a half-open proxy/NAT WebSocket timed out or closed.
    pub async fn connect_asset_resilient(
        &self,
        server_url: &str,
        access_key: &str,
        asset_id: &str,
        caps: CapabilitySet,
        targets: Vec<TargetRule>,
    ) -> Result<(Arc<ControllerSession>, Arc<astmora_p2p::PeerLink>), crate::client::NodeCoreError>
    {
        let sess1 = self
            .get_or_connect_controller_session(server_url, access_key)
            .await?;
        match sess1
            .connect_asset(asset_id, caps.clone(), targets.clone(), false)
            .await
        {
            Ok(link) => Ok((sess1, link)),
            Err(
                crate::client::NodeCoreError::Timeout
                | crate::client::NodeCoreError::Closed
                | crate::client::NodeCoreError::Ws(_),
            ) => {
                self.invalidate_controller_session(&sess1).await;
                let sess2 = self
                    .get_or_connect_controller_session(server_url, access_key)
                    .await?;
                let link = sess2.connect_asset(asset_id, caps, targets, false).await?;
                Ok((sess2, link))
            }
            Err(e) => Err(e),
        }
    }

    pub fn current_server_url(&self) -> Option<String> {
        if let Some(live) = self.live_node.read().unwrap().as_ref()
            && !live.server_url.trim().is_empty()
        {
            return Some(live.server_url.clone());
        }
        if let Some(s) = self.config.read().unwrap().server_url.clone()
            && !s.trim().is_empty()
        {
            return Some(s);
        }
        self.node_state
            .read()
            .unwrap()
            .as_ref()
            .map(|n| n.server_url.clone())
    }

    pub fn candidate_server_urls(&self) -> Vec<String> {
        let mut all = Vec::new();
        if let Some(cur) = self.current_server_url() {
            all.push(cur);
        }
        let cfg = self.config.read().unwrap().clone();
        if let Some(s) = cfg.server_url {
            all.push(s);
        }
        all.extend(cfg.server_urls);
        if let Some(ns) = self.node_state.read().unwrap().clone() {
            all.push(ns.server_url);
            all.extend(ns.server_urls);
        }
        crate::client::dedup_server_urls("", &all)
    }

    /// Persists cluster Server URLs discovered from `Authenticated` / `/api/v1/health` into
    /// `desktop.json`, `node.json`, and `profile.json` so failover works even after restart.
    pub fn record_discovered_server_urls(&self, active_url: &str, cluster_urls: &[String]) {
        let merged = crate::client::dedup_server_urls("", cluster_urls);
        let merged = if merged.is_empty() {
            crate::client::dedup_server_urls(active_url, &[])
        } else {
            merged
        };
        if merged.is_empty() {
            return;
        }
        let mut cfg_changed = false;
        {
            let mut cfg = self.config.write().unwrap();
            if cfg.server_urls != merged {
                cfg.server_urls = merged.clone();
                cfg_changed = true;
            }
            if cfg.server_url.as_deref() != Some(active_url) && !active_url.trim().is_empty() {
                cfg.server_url = Some(active_url.trim().trim_end_matches('/').to_string());
                cfg_changed = true;
            }
        }
        if cfg_changed {
            self.save_config();
        }
        let mut updated_ns: Option<PersistedNodeState> = None;
        if let Some(ns) = self.node_state.write().unwrap().as_mut() {
            let mut changed = false;
            if ns.server_urls != merged {
                ns.server_urls = merged;
                changed = true;
            }
            let active_norm = active_url.trim().trim_end_matches('/');
            if !active_norm.is_empty() && ns.server_url != active_norm {
                ns.server_url = active_norm.to_string();
                changed = true;
            }
            if changed {
                updated_ns = Some(ns.clone());
            }
        }
        if let Some(ns) = updated_ns {
            let _ = self.save_node_state(&ns);
        }
    }

    pub fn current_access_key(&self) -> Option<String> {
        self.config
            .read()
            .unwrap()
            .access_key
            .clone()
            .filter(|s| !s.trim().is_empty())
    }

    pub fn is_node_enabled(&self) -> bool {
        self.config.read().unwrap().node_enabled.unwrap_or(true)
    }

    pub fn inbound_mode_str(&self) -> String {
        self.config
            .read()
            .unwrap()
            .inbound_mode
            .clone()
            .unwrap_or_else(|| "unattended".into())
    }

    pub fn allow_ai(&self) -> bool {
        self.config.read().unwrap().allow_ai.unwrap_or(true)
    }

    pub fn is_tun_requested(&self) -> bool {
        self.config.read().unwrap().tun_enabled.unwrap_or(false)
    }

    /// Respects an explicit user toggle in `desktop.json` (`Some(true/false)`), falling back to
    /// the CLI `--tun` startup flag only when the user has not explicitly toggled TUN in the UI.
    pub fn is_tun_enabled_with_cli_default(&self, cli_default: bool) -> bool {
        self.config
            .read()
            .unwrap()
            .tun_enabled
            .unwrap_or(cli_default)
    }

    pub fn set_cli_tun_default(&self, enabled: bool) {
        self.cli_tun_default.store(enabled, Ordering::Relaxed);
    }

    pub fn cli_tun_default(&self) -> bool {
        self.cli_tun_default.load(Ordering::Relaxed)
    }

    pub fn bump_supervisor_gen(&self) -> u64 {
        self.supervisor_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn supervisor_gen(&self) -> u64 {
        self.supervisor_gen.load(Ordering::Acquire)
    }

    pub fn set_tun_error(&self, err: Option<String>) {
        *self.tun_error.write().unwrap() = err;
    }

    pub fn save_config(&self) {
        let cfg = self.config.read().unwrap().clone();
        let desktop_path = self.state_dir.join("desktop.json");
        if let Ok(bytes) = serde_json::to_vec_pretty(&cfg) {
            let _ = write_private_file(&desktop_path, &bytes);
        }
        // Keep CLI `profile.json` in sync so `linkctl list assets / exec / connect` works with zero re-login!
        if let (Some(s), Some(k)) = (cfg.server_url.as_deref(), cfg.access_key.as_deref())
            && !s.trim().is_empty()
            && !k.trim().is_empty()
        {
            let mut profile_json = json!({
                "server_url": s.trim(),
                "access_key": k.trim(),
            });
            if !cfg.server_urls.is_empty() {
                profile_json["server_urls"] = json!(cfg.server_urls);
            }
            if let Ok(bytes) = serde_json::to_vec_pretty(&profile_json) {
                let _ = write_private_file(&self.state_dir.join("profile.json"), &bytes);
            }
        }
    }

    pub fn save_node_state(&self, ns: &PersistedNodeState) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(ns).unwrap();
        write_private_file(&self.state_dir.join("node.json"), &bytes)?;
        *self.node_state.write().unwrap() = Some(ns.clone());
        Ok(())
    }

    pub fn set_live_node(&self, live: Option<Arc<LocalConsoleState>>) {
        let updated_ns = if let Some(ref st) = live
            && let Some(ref vip) = st.virtual_ip
        {
            let mut guard = self.node_state.write().unwrap();
            if let Some(ns) = guard.as_mut() {
                if ns.virtual_ip != *vip {
                    ns.virtual_ip = vip.clone();
                    Some(ns.clone())
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(ns) = updated_ns
            && let Ok(bytes) = serde_json::to_vec_pretty(&ns)
        {
            let _ = write_private_file(&self.state_dir.join("node.json"), &bytes);
        }
        *self.live_node.write().unwrap() = live;
    }

    pub fn record_live_network_identity(&self, virtual_ip: Option<&str>, overlay_cidr: &str) {
        let updated_ns = {
            let mut guard = self.node_state.write().unwrap();
            if let Some(ns) = guard.as_mut() {
                let mut changed = false;
                if let Some(vip) = virtual_ip.map(str::trim).filter(|s| !s.is_empty())
                    && ns.virtual_ip != vip
                {
                    ns.virtual_ip = vip.to_string();
                    changed = true;
                }
                if !overlay_cidr.trim().is_empty()
                    && ns.overlay_cidr.as_deref() != Some(overlay_cidr.trim())
                {
                    ns.overlay_cidr = Some(overlay_cidr.trim().to_string());
                    changed = true;
                }
                if changed { Some(ns.clone()) } else { None }
            } else {
                None
            }
        };
        if let Some(ns) = updated_ns
            && let Ok(bytes) = serde_json::to_vec_pretty(&ns)
        {
            let _ = write_private_file(&self.state_dir.join("node.json"), &bytes);
        }
    }

    pub fn set_node_connecting(&self, connecting: bool) {
        self.node_connecting.store(connecting, Ordering::Relaxed);
    }

    pub fn set_node_error(&self, err: Option<String>) {
        *self.node_error.write().unwrap() = err;
    }

    pub fn status_snapshot(&self) -> DesktopStatusSnapshot {
        self.status_snapshot_inner(true)
    }

    /// Lightweight snapshot that skips OS registry/filesystem autostart queries (for tray tooltip
    /// timers and `/api/local/ping`).
    pub fn status_snapshot_light(&self) -> DesktopStatusSnapshot {
        self.status_snapshot_inner(false)
    }

    fn status_snapshot_inner(&self, query_autostart: bool) -> DesktopStatusSnapshot {
        let cfg = self.config.read().unwrap().clone();
        let ns = self.node_state.read().unwrap().clone();
        let live = self.live_node.read().unwrap().clone();
        let autostart_enabled = if query_autostart {
            self.autostart_hook
                .as_ref()
                .and_then(|h| h(None).ok())
                .unwrap_or(false)
        } else {
            false
        };
        let node_name = live
            .as_ref()
            .map(|l| l.node_name.clone())
            .or_else(|| ns.as_ref().map(|n| n.node_name.clone()))
            .or(cfg.node_name)
            .unwrap_or_else(default_device_name);
        let virtual_ip = live
            .as_ref()
            .and_then(|l| l.virtual_ip.clone())
            .or_else(|| {
                ns.as_ref()
                    .map(|n| n.virtual_ip.clone())
                    .filter(|v| !v.is_empty())
            });
        DesktopStatusSnapshot {
            server_url: self.current_server_url(),
            has_access_key: cfg
                .access_key
                .as_deref()
                .is_some_and(|k| !k.trim().is_empty()),
            joined: ns.is_some(),
            node_running: live.is_some(),
            node_connecting: self.node_connecting.load(Ordering::Relaxed),
            node_name,
            virtual_ip,
            local_url: self
                .console_ui_url
                .read()
                .unwrap()
                .clone()
                .unwrap_or_else(|| format!("http://127.0.0.1:{}", self.local_api_port)),
            autostart_enabled,
            app_version_name: astmora_control_proto::app_version_name().to_string(),
            app_version_code: astmora_control_proto::app_version_code(),
            update_available_version: self.updater.available_version_name(),
        }
    }

    fn self_identity_parts(&self) -> (Option<String>, Option<String>) {
        let live_vip = self
            .live_node
            .read()
            .unwrap()
            .as_ref()
            .and_then(|l| l.virtual_ip.clone());
        let ns = self.node_state.read().unwrap().clone();
        let virtual_ip = live_vip.or_else(|| {
            ns.as_ref()
                .map(|n| n.virtual_ip.clone())
                .filter(|v| !v.trim().is_empty())
        });
        let primary_asset_id = ns
            .map(|n| n.primary_asset_id)
            .filter(|a| !a.trim().is_empty());
        (virtual_ip, primary_asset_id)
    }
}

pub fn build_unified_desktop_router(state: Arc<UnifiedDesktopState>) -> Router {
    let router = Router::new()
        .route("/", get(serve_unified_index))
        .route("/favicon.svg", get(serve_local_favicon))
        .route("/favicon.ico", get(serve_local_favicon_ico))
        .route("/manifest.webmanifest", get(serve_local_manifest))
        .route("/assets/{*path}", get(serve_local_asset))
        .route("/api/local/ping", get(unified_api_ping))
        .route("/api/local/status", get(unified_api_status))
        .route("/api/local/update", get(unified_api_update_get))
        .route("/api/local/update/check", post(unified_api_update_check))
        .route("/api/local/update/apply", post(unified_api_update_apply))
        .route("/api/local/configure", post(unified_api_configure))
        .route("/api/local/login", post(unified_api_login))
        .route("/api/local/logout", post(unified_api_logout))
        .route("/api/local/join", post(unified_api_join))
        .route("/api/local/node/control", post(unified_api_node_control))
        .route("/api/local/shutdown", post(unified_api_shutdown))
        .route(
            "/api/local/lan-web",
            post(crate::lan_web::unified_api_lan_web_configure),
        )
        .route("/api/local/remote/open", post(unified_api_remote_open))
        .route("/api/local/android/boost", post(unified_api_android_boost))
        .route(
            "/api/local/forwards",
            get(unified_api_forwards_list).post(unified_api_forwards_create),
        )
        .route(
            "/api/local/forwards/{id}/toggle",
            post(unified_api_forwards_toggle),
        )
        .route(
            "/api/local/forwards/{id}",
            delete(unified_api_forwards_delete),
        )
        .route(
            "/api/local/exit",
            get(unified_api_exit_get)
                .post(unified_api_exit_update)
                .put(unified_api_exit_update),
        )
        .route("/api/local/topology", get(unified_api_topology))
        .route("/api/local/latency", get(unified_api_latency))
        .route("/api/local/skills", get(unified_api_skills_get))
        .route("/api/local/skills/install", post(unified_api_skills_install))
        .route(
            "/api/local/skills/uninstall",
            post(unified_api_skills_uninstall),
        )
        .route(
            "/api/local/skills/sync-profile",
            post(unified_api_skills_sync_profile),
        )
        .route(
            "/api/local/acp/agents",
            get(crate::acp_chat::unified_api_acp_agents),
        )
        .route(
            "/api/local/acp/scan",
            post(crate::acp_chat::unified_api_acp_scan),
        )
        .route(
            "/api/local/acp/sessions",
            get(crate::acp_chat::unified_api_acp_sessions),
        )
        .route(
            "/api/local/acp/sessions/{session_id}",
            get(crate::acp_chat::unified_api_acp_session_get)
                .delete(crate::acp_chat::unified_api_acp_session_delete),
        )
        .route(
            "/api/local/acp/close-all",
            post(crate::acp_chat::unified_api_acp_close_all),
        )
        .route(
            "/ws/local/acp/chat",
            get(crate::acp_chat::unified_ws_acp_chat),
        )
        .route("/internal/ws/stream", get(unified_internal_ws_stream))
        .route(
            "/ws/v1/assets/{asset_id}/stream",
            get(unified_ws_asset_stream),
        )
        .route(
            "/ws/v1/assets/{asset_id}/acp",
            get(unified_ws_asset_acp_proxy),
        )
        .route("/ws/v1/ops/{*path}", get(unified_ws_ops_proxy))
        .route(
            "/api/v1/{*path}",
            any(unified_proxy_control_plane_api).layer(DefaultBodyLimit::disable()),
        )
        .with_state(state.clone());

    #[cfg(feature = "local-ops")]
    let router = router.merge(astmora_ops::build_local_data_ops_router(
        state.local_ops.clone(),
    ));

    let weak_nc = Arc::downgrade(&state);
    let router = router.merge(crate::netcap_api::build_bearer_netcap_router(
        state.netcap.clone(),
        state.token.clone(),
        Arc::new(move || {
            weak_nc.upgrade().and_then(|s| {
                s.live_node
                    .read()
                    .unwrap()
                    .as_ref()
                    .and_then(|l| l.proxy_addr)
                    .map(|a| a.to_string())
            })
        }),
    ));
    let router = router.merge(crate::netcap_remote::build_bearer_remote_netcap_router(
        state.remote_netcap_pool.clone(),
        state.token.clone(),
        make_remote_netcap_dialer(&state),
    ));

    router.layer(axum::middleware::from_fn(enforce_loopback_guard))
}

pub(crate) fn make_remote_netcap_dialer(
    st: &Arc<UnifiedDesktopState>,
) -> crate::netcap_remote::NetcapRemoteDialFn {
    let weak = Arc::downgrade(st);
    Arc::new(move |asset_id, req_access_key| {
        let weak = weak.clone();
        Box::pin(async move {
            let st = weak
                .upgrade()
                .ok_or_else(|| "desktop state closed".to_string())?;
            let live_opt = st.live_node.read().unwrap().clone();
            if let Some(live) = live_opt {
                let catalog = live.catalog.read().unwrap().clone();
                return crate::netcap_remote::dial_live_node_for_netcap(
                    &live.control,
                    &live.endpoint,
                    &live.keys,
                    live.node_id,
                    &catalog,
                    &asset_id,
                )
                .await;
            }
            let server_url = st
                .current_server_url()
                .ok_or_else(|| "未配置 Control Server 地址，无法连接远端节点".to_string())?;
            let access_key = req_access_key
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    st.config
                        .read()
                        .unwrap()
                        .access_key
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                })
                .ok_or_else(|| "未登录 Access Key，无法建立远程协同抓包".to_string())?;
            let (_, link) = st
                .connect_asset_resilient(
                    &server_url,
                    &access_key,
                    &asset_id,
                    CapabilitySet::from_iter([Capability::Observe, Capability::Control]),
                    Vec::new(),
                )
                .await
                .map_err(|e| format!("连接远端抓包节点失败: {e}"))?;
            Ok(link)
        })
    })
}

async fn serve_unified_index(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    #[cfg(not(feature = "web-console"))]
    {
        let wants_html = headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .map(|a| a.contains("text/html") || a.contains("*/*"))
            .unwrap_or(true);
        if wants_html {
            let explicit_ui = st
                .console_ui_url
                .read()
                .unwrap()
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(ui_url) = explicit_ui {
                return axum::response::Redirect::temporary(&ui_url).into_response();
            }
            if st.local_api_port != astmora_control_proto::DEFAULT_LOCAL_API_PORT
                && tokio::time::timeout(
                    Duration::from_millis(150),
                    tokio::net::TcpStream::connect((
                        "127.0.0.1",
                        astmora_control_proto::DEFAULT_LOCAL_API_PORT,
                    )),
                )
                .await
                .is_ok_and(|r| r.is_ok())
            {
                let fallback_ui = format!(
                    "http://127.0.0.1:{}",
                    astmora_control_proto::DEFAULT_LOCAL_API_PORT
                );
                return axum::response::Redirect::temporary(&fallback_ui).into_response();
            }
        }
    }
    let _ = headers;
    let token_json = serde_json::to_string(&st.token).unwrap_or_else(|_| "\"\"".into());
    serve_embedded_index(&format!(
        "window.__MORALINK_LOCAL_TOKEN__={token_json};window.__MORALINK_DESKTOP_UNIFIED__=true;"
    ))
}

async fn unified_api_shutdown(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let triggered = st.updater.trigger_shutdown();
    if triggered {
        info!("graceful shutdown requested via /api/local/shutdown");
    }
    Json(json!({
        "ok": true,
        "shutting_down": triggered,
        "pid": std::process::id(),
    }))
    .into_response()
}

async fn unified_api_ping(State(st): State<Arc<UnifiedDesktopState>>) -> impl IntoResponse {
    let snap = st.status_snapshot_light();
    (
        [
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (
                header::HeaderName::from_static("access-control-allow-private-network"),
                "true",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Json(json!({
            "ok": true,
            "mode": "desktop-unified",
            "unified_app": true,
            "client_is_local": true,
            "local_ops": cfg!(feature = "local-ops"),
            "boot_id": st.boot_id,
            "joined": snap.joined,
            "node_running": snap.node_running,
            "bundle_id": astmora_identity::APP_BUNDLE_ID,
        })),
    )
}

async fn unified_api_status(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let cfg = st.config.read().unwrap().clone();
    let ns = st.node_state.read().unwrap().clone();
    let live = st.live_node.read().unwrap().clone();
    let node_error = st.node_error.read().unwrap().clone();
    let tun_error = st.tun_error.read().unwrap().clone();
    let node_connecting = st.node_connecting.load(Ordering::Relaxed);
    let native_viewers = detect_native_viewers(st.native_viewer_supported);
    let autostart_supported = st.autostart_hook.is_some();
    let autostart_enabled = st
        .autostart_hook
        .as_ref()
        .and_then(|h| h(None).ok())
        .unwrap_or(false);

    let (tun_enabled, proxy_addr, udp_addr, forwards_count, actions, exit_summary) =
        if let Some(ref l) = live {
            let tun = l.tun_router.read().unwrap().is_some();
            let fwd_cnt = l.port_forwards.list().await.len();
            let acts = actions_with_stream(&l.actions, Some(st.local_api_port), l.stream_port);
            let ex = l.exit_manager.status();
            (tun, l.proxy_addr, Some(l.udp_addr), fwd_cnt, acts, Some(ex))
        } else {
            (false, None, None, 0, Vec::new(), None)
        };

    let server_url = st.current_server_url();
    let node_name = live
        .as_ref()
        .map(|l| l.node_name.clone())
        .or_else(|| ns.as_ref().map(|n| n.node_name.clone()))
        .or(cfg.node_name.clone())
        .unwrap_or_else(default_device_name);
    let virtual_ip = live
        .as_ref()
        .and_then(|l| l.virtual_ip.clone())
        .or_else(|| {
            ns.as_ref()
                .map(|n| n.virtual_ip.clone())
                .filter(|v| !v.is_empty())
        });

    Json(json!({
        "ok": true,
        "boot_id": st.boot_id,
        "mode": "desktop-unified",
        "unified_app": true,
        "platform": current_platform().as_str(),
        "bundle_id": astmora_identity::APP_BUNDLE_ID,
        "client_is_local": true,
        "server_url": server_url,
        "server_configured": server_url.as_deref().is_some_and(|s| !s.trim().is_empty()),
        "has_access_key": cfg.access_key.as_deref().is_some_and(|k| !k.trim().is_empty()),
        "access_key": cfg.access_key,
        "username": cfg.username,
        "joined": ns.is_some(),
        "node_enabled": cfg.node_enabled.unwrap_or(ns.is_some()),
        "node_running": live.is_some(),
        "node_connecting": node_connecting,
        "node_error": node_error,
        "node_id": st.keys.node_id(),
        "self_node_id": st.keys.node_id(),
        "name": node_name,
        "self_node_name": node_name,
        "udp_addr": udp_addr,
        "virtual_ip": virtual_ip,
        "self_virtual_ip": virtual_ip,
        "tun_enabled": tun_enabled,
        "tun_requested": st.is_tun_enabled_with_cli_default(st.cli_tun_default()),
        "tun_error": tun_error,
        "proxy_addr": proxy_addr,
        "stream_port": st.stream_port,
        "stream_host_running": st.stream_port.is_some(),
        "inbound_mode": cfg.inbound_mode.unwrap_or_else(|| "unattended".into()),
        "viewer_supported": !native_viewers.is_empty(),
        "native_viewers": native_viewers,
        "web_control_supported": true,
        "forwards_supported": live.is_some(),
        "forwards_count": forwards_count,
        "exit_supported": true,
        "exit_advertise": exit_summary.as_ref().map(|e| e.config.advertise_exit).unwrap_or(false),
        "exit_mode": exit_summary.as_ref().map(|e| e.config.mode),
        "exit_active_node_name": exit_summary.as_ref().and_then(|e| e.effective_exit_node_name.clone()),
        "exit_tun_active": exit_summary.as_ref().map(|e| e.tun_exit_active).unwrap_or(false),
        "exit_proxy_active": exit_summary.as_ref().map(|e| e.proxy_enabled).unwrap_or(false),
        "ch1_udp_stream_supported": true,
        "autostart_supported": autostart_supported,
        "autostart_enabled": autostart_enabled,
        "lan_web": st.lan_web.status_json(&st),
        "acp_supported": true,
        "acp_available_count": st.acp_chat.available_count(),
        "app_version_name": astmora_control_proto::app_version_name(),
        "app_version_code": astmora_control_proto::app_version_code(),
        "update_available_version": st.updater.available_version_name(),
        "releases_base_url": st.updater.snapshot().releases_base_url,
        "actions": actions,
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
struct LocalUpdateCheckBody {
    #[serde(default)]
    releases_base_url: Option<String>,
}

#[derive(Deserialize, Default)]
struct LocalUpdateApplyBody {
    #[serde(default)]
    force: bool,
}

async fn unified_api_update_get(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    Json(st.updater.snapshot()).into_response()
}

async fn unified_api_update_check(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    body: Option<Json<LocalUpdateCheckBody>>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let override_url = body.and_then(|Json(b)| b.releases_base_url);
    match st.updater.check_now(override_url.as_deref(), false).await {
        Ok(snap) => Json(snap).into_response(),
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "error": err,
                "status": st.updater.snapshot(),
            })),
        )
            .into_response(),
    }
}

async fn unified_api_update_apply(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    body: Option<Json<LocalUpdateApplyBody>>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let force = body.map(|Json(b)| b.force).unwrap_or(false);
    match st.updater.start_apply_in_background(force) {
        Ok(snap) => Json(snap).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": err,
                "status": st.updater.snapshot(),
            })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct UnifiedConfigureBody {
    #[serde(default)]
    server_url: Option<String>,
    #[serde(default)]
    access_key: Option<String>,
    #[serde(default)]
    node_name: Option<String>,
    #[serde(default)]
    inbound_mode: Option<String>,
}

async fn unified_api_configure(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(body): Json<UnifiedConfigureBody>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let mut need_reconnect = false;
    {
        let mut cfg = st.config.write().unwrap();
        if let Some(s) = body.server_url {
            let norm = normalize_server_url(&s);
            if !norm.is_empty() {
                cfg.server_url = Some(norm);
            }
        }
        if let Some(k) = body.access_key {
            let trimmed = k.trim().to_string();
            cfg.access_key = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        if let Some(n) = body.node_name {
            let trimmed = n.trim().to_string();
            if !trimmed.is_empty() {
                cfg.node_name = Some(trimmed);
            }
        }
        if let Some(mode) = body.inbound_mode {
            let norm = normalize_inbound_mode(&mode);
            if cfg.inbound_mode.as_deref() != Some(norm) {
                cfg.inbound_mode = Some(norm.to_string());
                need_reconnect = true;
            }
        }
    }
    st.save_config();
    if need_reconnect && st.node_state.read().unwrap().is_some() && st.is_node_enabled() {
        let _ = st.supervisor_tx.send(SupervisorCmd::StartOrReconnect);
    }
    Json(json!({ "ok": true, "server_url": st.current_server_url() })).into_response()
}

#[derive(Deserialize)]
struct UnifiedLoginBody {
    #[serde(default)]
    server_url: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    access_key: String,
    #[serde(default)]
    label: Option<String>,
}

async fn unified_api_login(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(body): Json<UnifiedLoginBody>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let raw_server = if !body.server_url.trim().is_empty() {
        body.server_url.clone()
    } else {
        st.current_server_url().unwrap_or_default()
    };
    let server_url = normalize_server_url(&raw_server);
    if server_url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": format!("请先填写服务端地址（如 http://服务器IP:{}）", astmora_control_proto::DEFAULT_SERVER_PORT)
            })),
        )
            .into_response();
    }

    let http = HttpControlClient::new(&server_url);
    if !body.access_key.trim().is_empty() {
        let key = body.access_key.trim().to_string();
        match http.list_assets(&key).await {
            Ok(assets) => {
                {
                    let mut cfg = st.config.write().unwrap();
                    cfg.server_url = Some(server_url.clone());
                    cfg.access_key = Some(key.clone());
                }
                st.save_config();
                return Json(json!({
                    "ok": true,
                    "server_url": server_url,
                    "access_key": key,
                    "visible_assets": assets.len(),
                }))
                .into_response();
            }
            Err(e) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({ "ok": false, "error": format!("访问码验证失败: {e}") })),
                )
                    .into_response();
            }
        }
    }

    let label = body
        .label
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("desktop-{}", current_platform().as_str()));
    match http
        .login(&LoginRequest {
            username: body.username.trim().to_string(),
            password: body.password,
            label,
        })
        .await
    {
        Ok(resp) => {
            {
                let mut cfg = st.config.write().unwrap();
                cfg.server_url = Some(server_url.clone());
                cfg.access_key = Some(resp.access_key.clone());
                cfg.username = Some(resp.username.clone());
            }
            st.save_config();
            Json(json!({
                "ok": true,
                "server_url": server_url,
                "access_key": resp.access_key,
                "username": resp.username,
                "account_id": resp.account_id,
                "domain_id": resp.domain_id,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("登录失败: {e}") })),
        )
            .into_response(),
    }
}

async fn unified_api_logout(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    {
        let mut cfg = st.config.write().unwrap();
        cfg.access_key = None;
    }
    st.save_config();
    *st.controller_session.lock().await = None;
    let _ = std::fs::remove_file(st.state_dir.join("profile.json"));
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct UnifiedJoinBody {
    #[serde(default)]
    server_url: String,
    #[serde(default)]
    join_key: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    kind: String,
}

async fn unified_api_join(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(body): Json<UnifiedJoinBody>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }

    let raw_server = if !body.server_url.trim().is_empty() {
        body.server_url.clone()
    } else {
        st.current_server_url().unwrap_or_default()
    };
    let server_url = normalize_server_url(&raw_server);
    if server_url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "请先配置或输入服务端地址" })),
        )
            .into_response();
    }

    let name = if !body.name.trim().is_empty() {
        body.name.trim().to_string()
    } else {
        st.config
            .read()
            .unwrap()
            .node_name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(default_device_name)
    };
    let platform = current_platform();
    let default_kind = match platform {
        Platform::Windows | Platform::Macos => AssetKind::Desktop,
        Platform::Android | Platform::Harmonyos => AssetKind::Phone,
        _ => AssetKind::Server,
    };
    let asset_kind = AssetKind::parse(&body.kind).unwrap_or(default_kind);
    let http = HttpControlClient::new(&server_url);

    // 1-click Auto-Mint Join Key when user is already signed in and left join_key empty!
    let join_key = if !body.join_key.trim().is_empty() {
        body.join_key.trim().to_string()
    } else if let Some(access_key) = st.current_access_key() {
        match http
            .mint_join_key(&access_key, &format!("auto-join-{name}"))
            .await
        {
            Ok(k) => k,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "error": format!("自动签发入网码失败（请手动填入 Join Key）: {e}")
                    })),
                )
                    .into_response();
            }
        }
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "请填写 Join Key（或先登录主控台账号以支持一键自动入网）"
            })),
        )
            .into_response();
    };

    let registry = ActionRegistry::with_defaults(st.keys.node_id(), name.clone());
    let actions = actions_with_stream(&registry, Some(st.local_api_port), st.stream_port);

    let join_resp = match http
        .join_node(&JoinNodeRequest {
            join_key,
            ed25519_pub: st.keys.ed25519_public(),
            x25519_pub: st.keys.x25519_public(),
            name: name.clone(),
            platform,
            asset_kind,
            actions,
        })
        .await
    {
        Ok(resp) => Some(resp),
        Err(err) => {
            let msg = err.to_string();
            let already = msg.contains("UNIQUE") || msg.contains("constraint");
            if already {
                None
            } else {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "ok": false, "error": format!("节点入网失败: {msg}") })),
                )
                    .into_response();
            }
        }
    };

    let persisted = if let Some(resp) = &join_resp {
        PersistedNodeState {
            server_url: server_url.clone(),
            server_urls: st.candidate_server_urls(),
            node_name: name.clone(),
            domain_id: resp.domain_id.clone(),
            virtual_ip: resp.virtual_ip.clone(),
            overlay_cidr: resp.overlay_cidr.clone(),
            primary_asset_id: resp.primary_asset_id.clone(),
        }
    } else {
        let existing = st.node_state.read().unwrap().clone();
        PersistedNodeState {
            server_url: server_url.clone(),
            server_urls: existing
                .as_ref()
                .map(|e| e.server_urls.clone())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| st.candidate_server_urls()),
            node_name: name.clone(),
            domain_id: existing
                .as_ref()
                .map(|e| e.domain_id.clone())
                .unwrap_or_default(),
            virtual_ip: existing
                .as_ref()
                .map(|e| e.virtual_ip.clone())
                .unwrap_or_default(),
            overlay_cidr: existing.as_ref().and_then(|e| e.overlay_cidr.clone()),
            primary_asset_id: existing
                .as_ref()
                .map(|e| e.primary_asset_id.clone())
                .unwrap_or_default(),
        }
    };

    if let Err(e) = st.save_node_state(&persisted) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("保存 node.json 失败: {e}") })),
        )
            .into_response();
    }

    if body.join_key.trim().is_empty()
        && !persisted.primary_asset_id.trim().is_empty()
        && let Some(access_key) = st.current_access_key()
    {
        auto_attach_default_mesh_group(
            &st.http_client,
            &server_url,
            &access_key,
            &persisted.primary_asset_id,
        )
        .await;
    }

    {
        let mut cfg = st.config.write().unwrap();
        cfg.server_url = Some(server_url.clone());
        cfg.node_name = Some(name.clone());
        cfg.node_enabled = Some(true);
    }
    st.save_config();
    st.set_node_error(None);
    let _ = st.supervisor_tx.send(SupervisorCmd::StartOrReconnect);

    // Wait briefly (up to 4s) for the live NodeRuntime to authenticate and report VIP.
    for _ in 0..40 {
        if st.live_node.read().unwrap().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let snap = st.status_snapshot();
    info!(
        node_id = %st.keys.node_id(),
        node_name = %name,
        node_running = snap.node_running,
        vip = ?snap.virtual_ip,
        "unified desktop node joined via local console UI"
    );
    Json(json!({
        "ok": true,
        "node_id": st.keys.node_id(),
        "node_name": name,
        "node_code": join_resp.as_ref().map(|r| r.node_code.formatted()),
        "primary_asset_id": persisted.primary_asset_id,
        "virtual_ip": snap.virtual_ip.unwrap_or(persisted.virtual_ip),
        "node_running": snap.node_running,
        "platform": platform.as_str(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct NodeControlBody {
    action: String,
    #[serde(default)]
    inbound_mode: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn unified_api_node_control(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(body): Json<NodeControlBody>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    match body.action.trim().to_ascii_lowercase().as_str() {
        "start" | "restart" => {
            if st.node_state.read().unwrap().is_none() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "本机尚未入网，请先点击「一键入网」" })),
                )
                    .into_response();
            }
            st.config.write().unwrap().node_enabled = Some(true);
            st.save_config();
            st.set_node_error(None);
            let _ = st.supervisor_tx.send(SupervisorCmd::StartOrReconnect);
            for _ in 0..60 {
                if st.live_node.read().unwrap().is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let snap = st.status_snapshot();
            Json(json!({
                "ok": true,
                "node_running": snap.node_running,
                "virtual_ip": snap.virtual_ip,
            }))
            .into_response()
        }
        "stop" => {
            st.config.write().unwrap().node_enabled = Some(false);
            st.save_config();
            let _ = st.supervisor_tx.send(SupervisorCmd::StopNode);
            for _ in 0..30 {
                if st.live_node.read().unwrap().is_none()
                    && !st.node_connecting.load(Ordering::Relaxed)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            Json(json!({ "ok": true, "node_running": false })).into_response()
        }
        "unjoin" => {
            st.config.write().unwrap().node_enabled = Some(false);
            st.save_config();
            *st.node_state.write().unwrap() = None;
            let _ = std::fs::remove_file(st.state_dir.join("node.json"));
            let _ = st.supervisor_tx.send(SupervisorCmd::StopNode);
            Json(json!({ "ok": true, "joined": false, "node_running": false })).into_response()
        }
        "set_inbound" => {
            let mode = normalize_inbound_mode(body.inbound_mode.as_deref().unwrap_or("unattended"));
            st.config.write().unwrap().inbound_mode = Some(mode.to_string());
            st.save_config();
            if st.node_state.read().unwrap().is_some() && st.is_node_enabled() {
                let _ = st.supervisor_tx.send(SupervisorCmd::StartOrReconnect);
            }
            Json(json!({ "ok": true, "inbound_mode": mode })).into_response()
        }
        "set_autostart" => {
            let Some(hook) = st.autostart_hook.as_ref() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "当前平台不支持开机自启开关" })),
                )
                    .into_response();
            };
            let enable = body.enabled.unwrap_or(true);
            match hook(Some(enable)) {
                Ok(actual) => {
                    Json(json!({ "ok": true, "autostart_enabled": actual })).into_response()
                }
                Err(e) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": e })),
                )
                    .into_response(),
            }
        }
        "set_tun" => {
            let enable = body.enabled.unwrap_or(true);
            let prev_gen = st.supervisor_gen();
            st.config.write().unwrap().tun_enabled = Some(enable);
            st.save_config();
            st.set_tun_error(None);
            let should_wait = st.node_state.read().unwrap().is_some() && st.is_node_enabled();
            if should_wait {
                let _ = st.supervisor_tx.send(SupervisorCmd::StartOrReconnect);
                // Wait (bounded up to 6s) for the supervisor reconnect cycle to settle so
                // the caller receives authoritative live `tun_enabled` and `tun_error`.
                for _ in 0..60 {
                    let cur_gen = st.supervisor_gen();
                    let live_tun = st
                        .live_node
                        .read()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|l| l.tun_router.read().unwrap().is_some());
                    let has_err = st.tun_error.read().unwrap().is_some()
                        || st.node_error.read().unwrap().is_some();
                    if cur_gen != prev_gen && (live_tun == enable || has_err) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            let actual_tun = st
                .live_node
                .read()
                .unwrap()
                .as_ref()
                .is_some_and(|l| l.tun_router.read().unwrap().is_some());
            let err = st.tun_error.read().unwrap().clone();
            Json(json!({
                "ok": true,
                "tun_requested": enable,
                "tun_enabled": actual_tun,
                "tun_error": err,
            }))
            .into_response()
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("未知操作: {other}") })),
        )
            .into_response(),
    }
}

async fn unified_api_forwards_list(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let Some(live) = st.live_node.read().unwrap().clone() else {
        return Json(json!({
            "ok": true,
            "forwards": [],
            "node_offline": true,
        }))
        .into_response();
    };
    forwards_list_response(&live.port_forwards).await
}

async fn unified_api_forwards_create(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(req): Json<CreatePortForwardRequest>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let Some(live) = st.live_node.read().unwrap().clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "请先在工作台将本机作为节点入网，再启用持久化端口映射" })),
        )
            .into_response();
    };
    forwards_create_response(&live.port_forwards, req).await
}

async fn unified_api_forwards_toggle(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Option<Json<TogglePortForwardRequest>>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let Some(live) = st.live_node.read().unwrap().clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "本机节点未在线" })),
        )
            .into_response();
    };
    forwards_toggle_response(&live.port_forwards, &id, body).await
}

async fn unified_api_forwards_delete(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let Some(live) = st.live_node.read().unwrap().clone() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "本机节点未在线" })),
        )
            .into_response();
    };
    forwards_delete_response(&live.port_forwards, id).await
}

fn load_persisted_exit_config(state_dir: &FsPath) -> ExitNetworkConfig {
    let path = state_dir.join("exit_network.json");
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ExitNetworkConfig>(&bytes).ok())
        .unwrap_or_default()
}

fn save_persisted_exit_config(state_dir: &FsPath, cfg: &ExitNetworkConfig) {
    let path = state_dir.join("exit_network.json");
    if let Ok(bytes) = serde_json::to_vec_pretty(cfg) {
        let _ = write_private_file(&path, &bytes);
    }
}

async fn unified_api_latency(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let live_opt = st.live_node.read().unwrap().clone();
    let report = match live_opt {
        Some(live) => latency_report(&live),
        None => json!({ "ok": true, "self_node_id": st.keys.node_id().to_string(), "peers": {} }),
    };
    Json(report).into_response()
}

async fn unified_api_exit_get(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let live_opt = st.live_node.read().unwrap().clone();
    if let Some(live) = live_opt {
        live.latency.poll();
        return Json(live.exit_manager.status()).into_response();
    }
    let config = load_persisted_exit_config(&st.state_dir);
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
        tun_available: false,
        tun_ifname: None,
        tun_exit_active: false,
        nat_active: false,
        userspace_nat_active: false,
        forward_policy_active: false,
        bypass_route_count: 0,
        subnet_route_count: 0,
        physical_dev: None,
        physical_gw: None,
        last_error: Some("本机节点尚未在线，请先在首页开启「本机入网」以启用出口路由".into()),
        available_exit_nodes: Vec::new(),
        active_subnet_routes: Vec::new(),
        local_physical_subnets: detect_advertisable_local_subnets(),
        subnet_routes_sync_needed: false,
    })
    .into_response()
}

async fn unified_api_exit_update(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(req): Json<ExitNetworkUpdate>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let live_opt = st.live_node.read().unwrap().clone();
    if let Some(live) = live_opt {
        return match live.exit_manager.update_config(req) {
            Ok(status) => Json(status).into_response(),
            Err(error) => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": error })),
            )
                .into_response(),
        };
    }

    // Offline persistence fallback so user settings are saved and applied as soon as node connects.
    let mut cfg = load_persisted_exit_config(&st.state_dir);
    if let Some(adv) = req.advertise_exit {
        cfg.advertise_exit = adv;
    }
    if let Some(routes) = req.advertise_routes {
        match crate::parse_advertise_routes(&routes) {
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
    let self_node_id = st.keys.node_id();
    if let Some(exit_opt) = req.exit_node_id {
        if exit_opt == Some(self_node_id) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "不能将本机设为自身的出口节点" })),
            )
                .into_response();
        }
        cfg.exit_node_id = exit_opt;
    }
    if let Some(mut list) = req.exit_nodes {
        let mut deduped = Vec::new();
        for id in list.drain(..) {
            if id != self_node_id && !deduped.contains(&id) {
                deduped.push(id);
            }
        }
        cfg.exit_nodes = deduped;
    }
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
    if let Err(error) =
        parse_bypass_rules(cfg.bypass_lan, cfg.bypass_china_ips, &cfg.exclude_routes)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response();
    }
    save_persisted_exit_config(&st.state_dir, &cfg);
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
        tun_available: false,
        tun_ifname: None,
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
        local_physical_subnets: detect_advertisable_local_subnets(),
        subnet_routes_sync_needed: false,
    })
    .into_response()
}

fn detect_advertisable_local_subnets() -> Vec<String> {
    let mut out: Vec<String> = astmora_tun::detect_local_physical_subnets("")
        .into_iter()
        .filter(|c| crate::parse_advertise_routes(&[c.to_string()]).is_ok())
        .map(|c| c.to_string())
        .collect();
    out.sort();
    out.dedup();
    out
}

async fn unified_api_topology(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let control_key = extract_control_key(&headers, &query, st.current_access_key());

    let live_opt = st.live_node.read().unwrap().clone();
    if let Some(live) = live_opt {
        return local_api_topology_inner(live, control_key).await;
    }

    let snap = st.status_snapshot();
    let local_meta = json!({
        "self_node_id": st.keys.node_id().to_string(),
        "self_node_name": snap.node_name,
        "self_virtual_ip": snap.virtual_ip,
        "proxy_addr": null,
        "controller_only": true,
        "tun_active": false,
        "exit": null,
        "active_peers": [],
        "forwards": [],
    });

    enrich_topology_response(
        &st.http_client,
        st.current_server_url().as_deref(),
        control_key.as_deref(),
        local_meta,
    )
    .await
}

async fn unified_api_skills_get(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    handle_skills_get(&headers, &st.token)
}

async fn unified_api_skills_install(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    body: Option<Json<SkillManageBody>>,
) -> impl IntoResponse {
    handle_skills_install(
        &headers,
        &st.token,
        body,
        st.current_server_url(),
        st.current_access_key(),
    )
}

async fn unified_api_skills_uninstall(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    body: Option<Json<SkillManageBody>>,
) -> impl IntoResponse {
    handle_skills_uninstall(&headers, &st.token, body)
}

async fn unified_api_skills_sync_profile(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(req): Json<SkillManageBody>,
) -> impl IntoResponse {
    handle_skills_sync_profile(
        &headers,
        &st.token,
        req,
        st.current_server_url(),
        st.current_access_key(),
    )
}

async fn unified_api_android_boost(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(req): Json<AndroidBoostRequest>,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let live_opt = st.live_node.read().unwrap().clone();
    if let Some(live) = live_opt {
        return local_api_android_boost_inner(live, req, st.current_access_key()).await;
    }

    let mut ips = Vec::new();
    if let Some(vip) = req
        .virtual_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ips.push(vip.to_string());
    }
    let mut name_hint = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(aid) = req
        .asset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(sess) = st
            .controller_session
            .lock()
            .await
            .as_ref()
            .map(|(_, _, s)| s.clone())
        && let Some(meta) = sess.cached_asset(aid)
    {
        if name_hint.is_none() {
            name_hint = Some(meta.name.clone());
        }
        if let Some(mvip) = meta.virtual_ip.as_deref().filter(|s| !s.is_empty())
            && !ips.iter().any(|x| x == mvip)
        {
            ips.push(mvip.to_string());
        }
    }

    let cache_key = req
        .asset_id
        .clone()
        .or_else(|| name_hint.clone())
        .unwrap_or_default();
    let ctl_key = req
        .control_access_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| st.current_access_key());

    execute_android_boost(
        &st.http_client,
        st.current_server_url().as_deref(),
        req.asset_id.as_deref(),
        ctl_key.as_deref(),
        cache_key,
        ips,
        name_hint,
        req.force.unwrap_or(true),
    )
    .await
}

async fn unified_api_remote_open(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(req): Json<OpenNativeRemoteRequest>,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let live_opt = st.live_node.read().unwrap().clone();
    if let Some(live) = live_opt {
        return local_api_remote_open_inner(
            live,
            req,
            st.current_access_key(),
            Some(&st.active_ctl_viewers),
        )
        .await;
    }

    // Controller-only fallback: establish an ephemeral encrypted PeerLink via `ControllerSession`
    // so native 60fps viewer & native RDP work EVEN BEFORE joining as a node!
    controller_only_remote_open(st, req).await
}

async fn open_controller_ch1_stream_target(
    st: &UnifiedDesktopState,
    server_url: &str,
    access_key: &str,
    asset_id: &str,
    port: u16,
    is_phone: bool,
    req_vip: Option<&str>,
    asset_meta: Option<&astmora_control_proto::AssetSummary>,
    req_name: Option<&str>,
    run_phone_boost: bool,
) -> Result<ResolvedUdpStreamTarget, Response> {
    let Ok(rule) = TargetRule::local_port(PortProtocol::Udp, port) else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "无效串流端口" })),
        )
            .into_response());
    };
    let (_, link) = match st
        .connect_asset_resilient(
            server_url,
            access_key,
            asset_id,
            CapabilitySet::from_iter([Capability::Observe, Capability::PortForward]),
            vec![rule],
        )
        .await
    {
        Ok(pair) => pair,
        Err(e) => {
            return Err((
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("建立 P2P 加密通道失败: {e}") })),
            )
                .into_response());
        }
    };
    if is_phone && run_phone_boost {
        let snap_pre = link.wait_for_direct(Duration::from_millis(320)).await;
        let mut ips = Vec::new();
        if snap_pre.kind == PeerPathKind::Direct {
            ips.push(snap_pre.active_addr.ip().to_string());
        }
        if let Some(vip) = req_vip
            .or_else(|| asset_meta.and_then(|a| a.virtual_ip.as_deref()))
            .filter(|s| !s.is_empty())
        {
            ips.push(vip.to_string());
        }
        let name_hint = asset_meta
            .map(|a| a.name.clone())
            .or_else(|| req_name.map(str::to_string));
        boost_android_phone_before_stream(asset_id.to_string(), ips, name_hint).await;
    }
    let tunnel = match LocalCh1UdpTunnel::start_loopback(
        link,
        "127.0.0.1:0".parse().unwrap(),
        port,
        Some(Duration::from_secs(60)),
        true,
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            return Err((
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("创建 Ch1 串流隧道失败: {e}") })),
            )
                .into_response());
        }
    };
    if !probe_udp_stream_reachable(tunnel.local_addr(), Duration::from_millis(900)).await {
        tunnel.stop().await;
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "stream_unreachable",
                "error": format!("目标串流端口 :{port} 无响应，请确认目标已启动 MoraLink 串流引擎或改用「Web 流畅串流」")
            })),
        )
            .into_response());
    }
    let snap = tunnel
        .link()
        .wait_for_direct(Duration::from_millis(450))
        .await;
    let target = tunnel.local_addr().to_string();
    Ok(ResolvedUdpStreamTarget {
        target,
        lan_direct: false,
        transport: "p2p_ch1_udp",
        path_snap: Some(snap),
        ch1_tunnel: Some(tunnel),
    })
}

async fn controller_only_remote_open(
    st: Arc<UnifiedDesktopState>,
    req: OpenNativeRemoteRequest,
) -> Response {
    let (self_vip, self_primary_asset_id) = st.self_identity_parts();
    let self_identity = SelfNodeIdentity {
        node_id: st.keys.node_id(),
        virtual_ip: self_vip.as_deref(),
        primary_asset_id: self_primary_asset_id.as_deref(),
    };

    // Fast anti-self-loop check before dialing control plane.
    if is_self_remote_target(
        &self_identity,
        req.asset_id.as_deref(),
        req.dst_node_id.as_deref(),
        req.virtual_ip.as_deref(),
        None,
    ) {
        return self_loop_open_error_response();
    }

    let Some(server_url) = st.current_server_url() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "尚未连接主控台服务端" })),
        )
            .into_response();
    };
    let access_key = req
        .control_access_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| st.current_access_key());
    let Some(access_key) = access_key else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "缺少访问密钥，请重新登录主控台" })),
        )
            .into_response();
    };
    let Some(asset_id) = req
        .asset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺少目标 asset_id" })),
        )
            .into_response();
    };

    let has_native_viewer =
        crate::console_common::find_native_viewer_executable(st.native_viewer_supported).is_some();
    let resolved_mode = resolve_remote_mode(req.mode.as_deref(), has_native_viewer);
    let title = build_remote_window_title(&req, &asset_id);

    let session = match st
        .get_or_connect_controller_session(&server_url, &access_key)
        .await
    {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("连接控制面信令失败: {e}") })),
            )
                .into_response();
        }
    };

    let asset_meta = session.cached_asset(&asset_id);

    // Re-check self-connect guard with resolved `asset_meta.host_node_id` & `asset_meta.virtual_ip`.
    if is_self_remote_target(
        &self_identity,
        Some(&asset_id),
        req.dst_node_id.as_deref(),
        req.virtual_ip
            .as_deref()
            .or_else(|| asset_meta.as_ref().and_then(|a| a.virtual_ip.as_deref())),
        asset_meta.as_ref().and_then(|a| a.host_node_id),
    ) {
        return self_loop_open_error_response();
    }

    if resolved_mode == "moralink" {
        if !has_native_viewer {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "viewer_not_compiled",
                    "error": "未检测到 moralink-console 原生 GPU 窗口模块，请使用「Web 流畅串流」"
                })),
            )
                .into_response();
        }
        let is_phone = asset_meta
            .as_ref()
            .is_some_and(|a| matches!(a.kind, AssetKind::Phone));
        let port = req
            .port
            .or_else(|| asset_meta.as_ref().and_then(advertised_stream_udp_port))
            .unwrap_or(DEFAULT_STREAM_UDP_PORT);
        let dst_node_id = asset_meta.as_ref().and_then(|a| a.host_node_id);

        let primary = match open_controller_ch1_stream_target(
            &st,
            &server_url,
            &access_key,
            &asset_id,
            port,
            is_phone,
            req.virtual_ip.as_deref(),
            asset_meta.as_ref(),
            req.name.as_deref(),
            true,
        )
        .await
        {
            Ok(ep) => ep,
            Err(resp) => return resp,
        };

        let st_sec = st.clone();
        let srv_sec = server_url.clone();
        let key_sec = access_key.clone();
        let aid_sec = asset_id.clone();
        return launch_native_moralink_viewer(
            &req,
            &title,
            port,
            is_phone,
            dst_node_id,
            &st.active_ctl_viewers,
            None,
            primary,
            move |sec_port| {
                let st_c = st_sec.clone();
                let srv_c = srv_sec.clone();
                let key_c = key_sec.clone();
                let aid_c = aid_sec.clone();
                async move {
                    open_controller_ch1_stream_target(
                        &st_c, &srv_c, &key_c, &aid_c, sec_port, false, None, None, None, false,
                    )
                    .await
                    .ok()
                    .map(|ep| (ep.target, ep.ch1_tunnel))
                }
            },
        )
        .await;
    }

    // Native RDP via unified `prepare_rdp_launch` + `EphemeralTcpTunnel` (AtomicUsize active-conn
    // tracking + clean idle/child-exit teardown) + `execute_rdp_launch`.
    let plan = match prepare_rdp_launch(
        &st.http_client,
        &server_url,
        &req,
        Some(access_key.as_str()),
    )
    .await
    {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let rdp_port = req.port.unwrap_or(3389);
    let Ok(rule) = TargetRule::local_port(PortProtocol::Tcp, rdp_port) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "无效 RDP 端口" })),
        )
            .into_response();
    };
    let (_, link) = match st
        .connect_asset_resilient(
            &server_url,
            &access_key,
            &asset_id,
            CapabilitySet::from_iter([Capability::PortForward, Capability::Rdp]),
            vec![rule],
        )
        .await
    {
        Ok(pair) => pair,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("建立加密 RDP 隧道失败: {e}") })),
            )
                .into_response();
        }
    };
    let tunnel = match spawn_ephemeral_tcp_tunnel(link.clone(), rdp_port).await {
        Ok(t) => t,
        Err(e) => {
            link.close().await;
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("启动本地 RDP 映射失败: {e}") })),
            )
                .into_response();
        }
    };
    let target = tunnel.local_addr().to_string();
    execute_rdp_launch(plan, target, &title, Some(tunnel)).await
}

async fn unified_internal_ws_stream(
    State(st): State<Arc<UnifiedDesktopState>>,
    Query(query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    internal_ws_stream_with(st.stream_port, st.ws_sessions.clone(), query, ws)
}

async fn unified_ws_asset_stream(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(asset_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let Some(access_key) = extract_ws_access_token(&query, &headers, st.current_access_key())
    else {
        return (StatusCode::UNAUTHORIZED, "missing access token").into_response();
    };
    let ws = match ws {
        Ok(w) => w,
        Err(e) => return e.into_response(),
    };
    let live_opt = st.live_node.read().unwrap().clone();
    if let Some(live) = live_opt {
        return ws.on_upgrade(move |socket| async move {
            // Also clear any controller-only native viewer launched before the node came online.
            let cached = live
                .catalog
                .read()
                .unwrap()
                .iter()
                .find(|a| a.id == asset_id)
                .cloned();
            let udp_port =
                effective_stream_udp_port(&query, cached.as_ref()).unwrap_or(DEFAULT_STREAM_UDP_PORT);
            let ctl_keys = viewer_keys_for_port(
                Some(&asset_id),
                cached.as_ref().and_then(|a| a.host_node_id),
                cached.as_ref().and_then(|a| a.virtual_ip.as_deref()),
                None,
                udp_port,
            );
            if terminate_previous_viewers(&st.active_ctl_viewers, &ctl_keys) {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
            handle_local_stream_ws(socket, live, asset_id, access_key, query).await;
        });
    }
    let Some(server_url) = st.current_server_url() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "server_not_configured").into_response();
    };
    ws.on_upgrade(move |mut client_ws| async move {
        let (self_vip, self_primary_asset_id) = st.self_identity_parts();
        let self_identity = SelfNodeIdentity {
            node_id: st.keys.node_id(),
            virtual_ip: self_vip.as_deref(),
            primary_asset_id: self_primary_asset_id.as_deref(),
        };

        // Fast self-connect guard before dialing upstream.
        if is_self_remote_target(&self_identity, Some(&asset_id), None, None, None) {
            send_ws_fatal_error(&mut client_ws, SELF_LOOP_WS_ERROR_MSG).await;
            return;
        }

        // Controller-only Zero-HoL P2P Ch1 UDP fast path: even before joining as a managed node,
        // connect directly over STUN-advertised PeerLink Ch1 UDP instead of routing video through
        // the central server's TCP WebSocket!
        if let Ok(session) = st
            .get_or_connect_controller_session(&server_url, &access_key)
            .await
        {
            let asset_meta = session.cached_asset(&asset_id);

            // Re-check self-connect guard with cached asset metadata.
            if is_self_remote_target(
                &self_identity,
                Some(&asset_id),
                None,
                asset_meta.as_ref().and_then(|a| a.virtual_ip.as_deref()),
                asset_meta.as_ref().and_then(|a| a.host_node_id),
            ) {
                send_ws_fatal_error(&mut client_ws, SELF_LOOP_WS_ERROR_MSG).await;
                return;
            }

            let is_phone = asset_meta
                .as_ref()
                .is_some_and(|a| matches!(a.kind, AssetKind::Phone));
            let udp_port = effective_stream_udp_port(&query, asset_meta.as_ref())
                .unwrap_or(DEFAULT_STREAM_UDP_PORT);

            // Terminate any existing native viewer for this target:port before starting Web stream.
            let kill_keys = viewer_keys_for_port(
                Some(&asset_id),
                asset_meta.as_ref().and_then(|a| a.host_node_id),
                asset_meta.as_ref().and_then(|a| a.virtual_ip.as_deref()),
                None,
                udp_port,
            );
            if terminate_previous_viewers(&st.active_ctl_viewers, &kill_keys) {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }

            if let Ok(rule) = TargetRule::local_port(PortProtocol::Udp, udp_port)
                && let Ok((_, link)) = st
                    .connect_asset_resilient(
                        &server_url,
                        &access_key,
                        &asset_id,
                        CapabilitySet::from_iter([Capability::Observe, Capability::PortForward]),
                        vec![rule],
                    )
                    .await
            {
                if is_phone {
                    let snap_pre = link.wait_for_direct(Duration::from_millis(320)).await;
                    let mut ips = Vec::new();
                    if snap_pre.kind == PeerPathKind::Direct {
                        ips.push(snap_pre.active_addr.ip().to_string());
                    }
                    if let Some(vip) = asset_meta
                        .as_ref()
                        .and_then(|a| a.virtual_ip.as_deref())
                        .filter(|s| !s.is_empty())
                    {
                        ips.push(vip.to_string());
                    }
                    let name_hint = asset_meta.as_ref().map(|a| a.name.clone());
                    boost_android_phone_before_stream(asset_id.clone(), ips, name_hint).await;
                }
                if let Ok(tunnel) = LocalCh1UdpTunnel::start_loopback(
                    link,
                    "127.0.0.1:0".parse().unwrap(),
                    udp_port,
                    Some(Duration::from_secs(120)),
                    true,
                )
                .await
                {
                    if probe_udp_stream_reachable(tunnel.local_addr(), Duration::from_millis(850))
                        .await
                    {
                        let snap = tunnel
                            .link()
                            .wait_for_direct(Duration::from_millis(450))
                            .await;
                        let path_label = match snap.kind {
                            PeerPathKind::Direct => "P2P 直连",
                            PeerPathKind::Relay => "Relay 中继",
                        };
                        let mut target = build_bridge_target(tunnel.local_addr(), &query, false);
                        if !query.contains_key("bitrate_mbps") {
                            let (rec_bps, rec_parity) =
                                recommended_stream_params(false, Some(&snap), is_phone);
                            target.bitrate = rec_bps;
                            target.parity = rec_parity;
                        }
                        target.display_addr = format!("{asset_id}:{udp_port} (Ch1 {path_label})");
                        target.host_key = format!("ctl:{asset_id}:{udp_port}");
                        handle_ws_stream(client_ws, target, st.ws_sessions.clone(), None, None)
                            .await;
                        tunnel.stop().await;
                        return;
                    }
                    tunnel.stop().await;
                }
            }
        } else {
            // Even if controller session couldn't connect, still terminate any native viewer
            // tracked for this asset before falling back to server WS.
            let udp_port = effective_stream_udp_port(&query, None).unwrap_or(DEFAULT_STREAM_UDP_PORT);
            let kill_keys = viewer_keys_for_port(Some(&asset_id), None, None, None, udp_port);
            if terminate_previous_viewers(&st.active_ctl_viewers, &kill_keys) {
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }

        let server_ws_url =
            build_server_ws_fallback_url(&server_url, &asset_id, &access_key, &query);
        match tokio_tungstenite::connect_async_with_config(&server_ws_url, None, true).await {
            Ok((upstream_ws, _)) => {
                bridge_ws_streams(client_ws, upstream_ws).await;
            }
            Err(e) => {
                warn!(%asset_id, "controller-only server WS stream failed: {e}");
                send_ws_fatal_error(
                    &mut client_ws,
                    &format!("无法连接远控串流通道（目标可能离线或为无头节点）: {e}"),
                )
                .await;
            }
        }
    })
}

async fn unified_ws_ops_proxy(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(path): Path<String>,
    Query(mut query): Query<HashMap<String, String>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let Some(server_url) = st.current_server_url() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "server_not_configured").into_response();
    };
    if !query
        .get("token")
        .is_some_and(|v| !v.trim().is_empty())
        && let Some(key) = st.current_access_key()
    {
        query.insert("token".into(), key);
    }
    local_ws_ops_proxy_to(server_url, path, query, ws)
}

async fn unified_ws_asset_acp_proxy(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(asset_id): Path<String>,
    Query(mut query): Query<HashMap<String, String>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let Some(server_url) = st.current_server_url() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "server_not_configured").into_response();
    };
    if !query
        .get("token")
        .is_some_and(|v| !v.trim().is_empty())
        && let Some(key) = st.current_access_key()
    {
        query.insert("token".into(), key);
    }
    local_ws_asset_acp_proxy_to(server_url, asset_id, query, ws)
}

async fn unified_proxy_control_plane_api(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(path): Path<String>,
    req: Request,
) -> Response {
    // Never allow external loopback callers to reach the control-server internal local-bridge API.
    let norm_path = path.trim_start_matches('/');
    if norm_path == "ops/local-bridge" || norm_path.starts_with("ops/local-bridge/") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "禁止直接访问内部桥接接口" })),
        )
            .into_response();
    }
    let req_method = req.method().clone();
    // Strictly block loopback self-control invocations against this host machine to prevent
    // recursive self-control loops.
    if req_method == axum::http::Method::POST
        && crate::lan_web::is_self_control_invoke_path(&st, &path)
    {
        return self_invoke_forbidden_response();
    }
    let mut server_url = match st.current_server_url() {
        Some(u) => u,
        None => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "ok": false,
                    "code": "server_not_configured",
                    "error": "尚未配置主控台服务端地址，请在登录框输入服务端地址"
                })),
            )
                .into_response();
        }
    };
    // When the background node isn't currently connected to a live leader and multiple cluster
    // servers are known, quickly resolve the Active leader before proxying.
    if st.live_node.read().unwrap().is_none() {
        let candidates = st.candidate_server_urls();
        if candidates.len() > 1
            && let Some((active, discovered)) =
                crate::client::resolve_active_server_url(&st.http_client, &candidates).await
        {
            if active != server_url {
                st.record_discovered_server_urls(&active, &discovered);
                server_url = active;
            }
        }
    }
    // Only inject the stored master access key when the caller explicitly proves possession
    // of this process's local console token via `X-Local-Token`. Regular Web UI requests already
    // send `Authorization: Bearer <access_key>` (or call public `/api/v1/health` & `/api/v1/auth/login`),
    // so refusing blind auto-injection prevents unprivileged local processes from using loopback
    // `/api/v1/*` with the user's master credentials.
    let has_valid_local_token = req
        .headers()
        .get("x-local-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|tok| constant_time_eq(tok.as_bytes(), st.token.as_bytes()));
    let fallback_key = if has_valid_local_token {
        st.current_access_key()
    } else {
        None
    };
    let st_boost = st.clone();
    let resp = proxy_control_plane_api_core(
        &st.http_client,
        &server_url,
        &path,
        req,
        fallback_key.as_deref(),
        move |asset_id: String| {
            let st_inner = st_boost.clone();
            async move {
                let live_opt = st_inner.live_node.read().unwrap().clone();
                if let Some(live) = live_opt {
                    return boost_android_for_live_node(live, asset_id).await;
                }
                let mut ips = Vec::new();
                let mut name_hint = None;
                if let Some(sess) = st_inner
                    .controller_session
                    .lock()
                    .await
                    .as_ref()
                    .map(|(_, _, s)| s.clone())
                    && let Some(meta) = sess.cached_asset(&asset_id)
                {
                    name_hint = Some(meta.name.clone());
                    if let Some(vip) = meta.virtual_ip.as_deref().filter(|s| !s.is_empty()) {
                        ips.push(vip.to_string());
                    }
                }
                maybe_boost_android_shell_host_async(
                    asset_id,
                    ips,
                    name_hint,
                    true,
                    Duration::from_millis(2800),
                )
                .await
            }
        },
    )
    .await;
    #[cfg(feature = "local-ops")]
    if resp.status().is_success()
        && matches!(
            req_method,
            axum::http::Method::PUT | axum::http::Method::PATCH | axum::http::Method::DELETE
        )
    {
        if let Some(rest) = norm_path.strip_prefix("ops/assets/")
            && let Some(asset_id) = rest.strip_suffix("/config")
            && !asset_id.is_empty()
            && !asset_id.contains('/')
        {
            st.local_ops.drivers.invalidate_asset_drivers(asset_id).await;
        } else if let Some(asset_id) = norm_path.strip_prefix("assets/")
            && !asset_id.is_empty()
            && !asset_id.contains('/')
        {
            st.local_ops.drivers.invalidate_asset_drivers(asset_id).await;
        } else if norm_path == "ops/credentials" || norm_path.starts_with("ops/credentials/") {
            st.local_ops.drivers.invalidate_all_drivers().await;
        }
    }
    // If upstream returned 502/503 (primary crashed or stepped down to standby), trigger immediate
    // active-leader discovery in the background so the very next call hits the new Active server.
    if resp.status() == StatusCode::BAD_GATEWAY || resp.status() == StatusCode::SERVICE_UNAVAILABLE
    {
        let st_bg = st.clone();
        let failed_url = server_url.clone();
        tokio::spawn(async move {
            let mut candidates = st_bg.candidate_server_urls();
            candidates.retain(|u| u != &failed_url);
            candidates.push(failed_url);
            if let Some((active, discovered)) =
                crate::client::resolve_active_server_url(&st_bg.http_client, &candidates).await
            {
                st_bg.record_discovered_server_urls(&active, &discovered);
            }
        });
    }
    resp
}

fn load_desktop_config(dir: &FsPath) -> DesktopAppConfig {
    std::fs::read(dir.join("desktop.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn load_node_state(dir: &FsPath) -> Option<PersistedNodeState> {
    std::fs::read(dir.join("node.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

fn write_private_file(path: &FsPath, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

fn normalize_server_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn normalize_inbound_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "controller-only" | "controller_only" => "controller-only",
        "confirm" => "confirm",
        _ => "unattended",
    }
}

fn select_default_mesh_group_id(topology: &Value, asset_id: &str) -> Option<(String, String)> {
    let groups = topology.get("groups")?.as_array()?;
    let mut first_mesh: Option<&Value> = None;
    let mut preferred: Option<&Value> = None;
    for grp in groups {
        let is_mesh = grp.get("topology").and_then(Value::as_str) == Some("mesh");
        let id = grp.get("id").and_then(Value::as_str).unwrap_or("").trim();
        if !is_mesh || id.is_empty() {
            continue;
        }
        let name = grp.get("name").and_then(Value::as_str).unwrap_or("");
        if name == "personal-mesh" {
            preferred = Some(grp);
            break;
        }
        if first_mesh.is_none() {
            first_mesh = Some(grp);
        }
    }
    let chosen = preferred.or(first_mesh)?;
    let already_member = chosen
        .get("asset_ids")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(asset_id)));
    if already_member {
        return None;
    }
    let id = chosen.get("id")?.as_str()?.trim().to_string();
    let name = chosen
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some((id, name))
}

async fn auto_attach_default_mesh_group(
    http: &reqwest::Client,
    server_url: &str,
    access_key: &str,
    asset_id: &str,
) {
    let base = server_url.trim_end_matches('/');
    let topo_url = format!("{base}/api/v1/topology");
    let resp = match http
        .get(&topo_url)
        .bearer_auth(access_key)
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            warn!(%asset_id, "auto-attach mesh group skipped (GET topology failed): {e}");
            return;
        }
    };
    if !resp.status().is_success() {
        warn!(%asset_id, status = %resp.status(), "auto-attach mesh group skipped (topology HTTP error)");
        return;
    }
    let topology: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            warn!(%asset_id, "auto-attach mesh group skipped (invalid topology JSON): {e}");
            return;
        }
    };
    let Some((group_id, group_name)) = select_default_mesh_group_id(&topology, asset_id) else {
        return;
    };
    let attach_url = format!("{base}/api/v1/groups/{group_id}/assets");
    match http
        .post(&attach_url)
        .bearer_auth(access_key)
        .timeout(Duration::from_secs(5))
        .json(&json!({ "asset_id": asset_id }))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => {
            info!(%asset_id, %group_id, %group_name, "auto-attached joined asset to default mesh group");
        }
        Ok(r) => {
            warn!(%asset_id, %group_id, status = %r.status(), "auto-attach mesh group returned HTTP error");
        }
        Err(e) => {
            warn!(%asset_id, %group_id, "auto-attach mesh group POST failed: {e}");
        }
    }
}

fn current_platform() -> Platform {
    if cfg!(target_env = "ohos") {
        Platform::Harmonyos
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Macos
    } else if cfg!(target_os = "android") {
        Platform::Android
    } else {
        Platform::Linux
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_default_mesh_group_id_prefers_personal_mesh_and_skips_existing_members() {
        let topo = json!({
            "groups": [
                { "id": "grp_relay", "name": "hub", "topology": "hub_spoke", "asset_ids": [] },
                { "id": "grp_team", "name": "team-mesh", "topology": "mesh", "asset_ids": [] },
                { "id": "grp_personal", "name": "personal-mesh", "topology": "mesh", "asset_ids": ["ast_other"] }
            ]
        });
        assert_eq!(
            select_default_mesh_group_id(&topo, "ast_new"),
            Some(("grp_personal".to_string(), "personal-mesh".to_string()))
        );
        assert_eq!(select_default_mesh_group_id(&topo, "ast_other"), None);

        let fallback_topo = json!({
            "groups": [
                { "id": "grp_hub", "name": "star", "topology": "hub_spoke", "asset_ids": [] },
                { "id": "grp_first", "name": "home-mesh", "topology": "mesh", "asset_ids": [] }
            ]
        });
        assert_eq!(
            select_default_mesh_group_id(&fallback_topo, "ast_new"),
            Some(("grp_first".to_string(), "home-mesh".to_string()))
        );
        assert_eq!(select_default_mesh_group_id(&json!({ "groups": [] }), "ast_new"), None);
    }
}

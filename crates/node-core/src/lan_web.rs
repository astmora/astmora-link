//! Password-protected LAN Web Console gateway hosted dynamically by `astmora-node`.
//!
//! Security & self-loop design:
//! - Disabled by default (`lan_web_enabled = false`) — zero ports bound on `0.0.0.0` until the
//!   local owner explicitly sets a password (stored as an Argon2id PHC hash in `desktop.json`)
//!   and flips the switch ON from `127.0.0.1:16889`.
//! - Physically separated from the loopback `127.0.0.1:16889` console router: LAN clients NEVER
//!   receive the host's loopback `local_token` or master Control Plane `access_key`. Computer A's
//!   daemon injects its `access_key` server-side into upstream proxy requests only after validating
//!   the LAN session (`HttpOnly; SameSite=Strict` cookie or `Bearer lan_tok_...`), and blocks
//!   host-admin endpoints (`lan-web`, `unjoin`, `remote/open` native desktop spawn, `/api/v1/keys`).
//! - Strict OS-enforced **same-host self-loop prevention**: every request inspects the TCP peer's
//!   source IP via `ConnectInfo<SocketAddr>`. If `is_same_host_ip(peer_ip)` is true (i.e. opened
//!   from Computer A itself via `127.0.0.1` or Computer A's own LAN IP), streaming and input
//!   injection against Computer A are blocked to prevent recursive hall-of-mirrors loops. When
//!   opened from **Computer B** (`!is_same_host_ip`), Computer B gets full 60fps Web streaming
//!   and remote control of **both Computer A and every other mesh device**.

use crate::android_shell_boost::maybe_boost_android_shell_host_async;
use crate::desktop_console::{UnifiedDesktopState, default_device_name};
use crate::local_console::{
    build_bridge_target, check_bearer, collect_node_candidate_ips, handle_local_stream_ws_with_policy,
    local_ws_asset_acp_proxy_to, local_ws_ops_proxy_to, proxy_control_plane_api_with_boost,
    send_ws_fatal_error,
};
#[cfg(feature = "web-console")]
use crate::local_console::{
    serve_embedded_index, serve_local_asset, serve_local_favicon, serve_local_favicon_ico,
    serve_local_manifest,
};
use crate::ws_bridge::handle_ws_stream;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::Router;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, get, post};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{info, warn};

pub use astmora_control_proto::DEFAULT_LAN_WEB_PORT;
const LAN_SESSION_COOKIE: &str = "moralink_lan_session";
const LAN_SESSION_TTL_SECS: i64 = 24 * 3600;
const LAN_MAX_AUTH_FAILURES: u32 = 5;
const LAN_LOCKOUT_SECS: u64 = 30;
pub const LAN_SELF_SYNTHETIC_ASSET_ID: &str = "__lan_host__";

struct RunningLanServer {
    bound_port: u16,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct LanWebState {
    sessions: RwLock<HashMap<String, i64>>,
    auth_failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    bound_port: AtomicU16,
    last_error: RwLock<Option<String>>,
    running: tokio::sync::Mutex<Option<RunningLanServer>>,
}

impl Default for LanWebState {
    fn default() -> Self {
        Self::new()
    }
}

impl LanWebState {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            auth_failures: Mutex::new(HashMap::new()),
            bound_port: AtomicU16::new(0),
            last_error: RwLock::new(None),
            running: tokio::sync::Mutex::new(None),
        }
    }

    pub fn bound_port(&self) -> u16 {
        self.bound_port.load(Ordering::Relaxed)
    }

    pub fn is_running(&self) -> bool {
        self.bound_port() != 0
    }

    pub fn revoke_all_sessions(&self) {
        self.sessions.write().unwrap().clear();
    }

    pub fn active_sessions_count(&self) -> usize {
        let now = unix_now_secs();
        let mut g = self.sessions.write().unwrap();
        g.retain(|_, exp| *exp > now);
        g.len()
    }

    fn issue_session(&self) -> String {
        let mut raw = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let mut tok = String::with_capacity(72);
        tok.push_str("lan_tok_");
        for b in raw {
            use std::fmt::Write;
            let _ = write!(&mut tok, "{b:02x}");
        }
        let exp = unix_now_secs() + LAN_SESSION_TTL_SECS;
        let mut g = self.sessions.write().unwrap();
        g.retain(|_, e| *e > unix_now_secs());
        g.insert(tok.clone(), exp);
        tok
    }

    fn validate_session(&self, candidate: &str) -> bool {
        if !candidate.starts_with("lan_tok_") || candidate.len() < 40 {
            return false;
        }
        let now = unix_now_secs();
        let g = self.sessions.read().unwrap();
        let mut matched = false;
        for (stored, exp) in g.iter() {
            if *exp > now
                && stored.len() == candidate.len()
                && bool::from(stored.as_bytes().ct_eq(candidate.as_bytes()))
            {
                matched = true;
            }
        }
        matched
    }

    fn revoke_session(&self, candidate: &str) {
        self.sessions.write().unwrap().remove(candidate);
    }

    fn check_rate_limit(&self, ip: IpAddr) -> Result<(), u64> {
        let mut g = self.auth_failures.lock().unwrap();
        if let Some((fails, last)) = g.get(&ip).copied() {
            let elapsed = last.elapsed().as_secs();
            if fails >= LAN_MAX_AUTH_FAILURES {
                if elapsed < LAN_LOCKOUT_SECS {
                    return Err(LAN_LOCKOUT_SECS - elapsed);
                }
                g.remove(&ip);
            }
        }
        Ok(())
    }

    fn record_auth_failure(&self, ip: IpAddr) {
        let mut g = self.auth_failures.lock().unwrap();
        let entry = g.entry(ip).or_insert((0, Instant::now()));
        if entry.1.elapsed().as_secs() >= LAN_LOCKOUT_SECS {
            entry.0 = 1;
        } else {
            entry.0 = entry.0.saturating_add(1);
        }
        entry.1 = Instant::now();
    }

    fn clear_auth_failure(&self, ip: IpAddr) {
        self.auth_failures.lock().unwrap().remove(&ip);
    }

    /// Reconciles the dynamic `0.0.0.0:<lan_web_port>` listener with `st.config`.
    pub async fn reconcile(&self, st: Arc<UnifiedDesktopState>) -> Result<(), String> {
        let (enabled, port, has_pw) = {
            let cfg = st.config.read().unwrap();
            let port = if cfg.lan_web_port >= 1024 {
                cfg.lan_web_port
            } else {
                DEFAULT_LAN_WEB_PORT
            };
            (
                cfg.lan_web_enabled,
                port,
                cfg.lan_web_password_hash
                    .as_deref()
                    .is_some_and(|h| !h.trim().is_empty()),
            )
        };

        let mut guard = self.running.lock().await;
        if !enabled || !has_pw {
            if let Some(prev) = guard.take() {
                let _ = prev.shutdown_tx.send(true);
                let _ = tokio::time::timeout(Duration::from_secs(2), prev.task).await;
                info!(port = prev.bound_port, "stopped LAN Web Console listener");
            }
            self.bound_port.store(0, Ordering::Relaxed);
            *self.last_error.write().unwrap() = None;
            self.revoke_all_sessions();
            return Ok(());
        }

        if let Some(ref cur) = *guard
            && cur.bound_port == port
            && !cur.task.is_finished()
        {
            return Ok(());
        }

        if let Some(prev) = guard.take() {
            let _ = prev.shutdown_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), prev.task).await;
            self.bound_port.store(0, Ordering::Relaxed);
        }

        let bind_addr = SocketAddr::from(([0, 0, 0, 0], port));
        let listener = match TcpListener::bind(bind_addr).await {
            Ok(l) => l,
            Err(e) => {
                let msg = format!("监听局域网端口 0.0.0.0:{port} 失败: {e}");
                warn!("{msg}");
                *self.last_error.write().unwrap() = Some(msg.clone());
                return Err(msg);
            }
        };
        let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
        let router = build_lan_web_router(st.clone());
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            use axum::serve::ListenerExt as _;
            let listener = listener.tap_io(|stream| {
                let _ = stream.set_nodelay(true);
            });
            let make_svc = router.into_make_service_with_connect_info::<SocketAddr>();
            let _ = axum::serve(listener, make_svc)
                .with_graceful_shutdown(async move {
                    while !*shutdown_rx.borrow_and_update() {
                        if shutdown_rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
        });

        self.bound_port.store(actual_port, Ordering::Relaxed);
        *self.last_error.write().unwrap() = None;
        *guard = Some(RunningLanServer {
            bound_port: actual_port,
            shutdown_tx,
            task,
        });
        info!(port = actual_port, "started password-protected LAN Web Console listener");
        Ok(())
    }

    pub async fn shutdown(&self) {
        let mut guard = self.running.lock().await;
        if let Some(prev) = guard.take() {
            let _ = prev.shutdown_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), prev.task).await;
        }
        self.bound_port.store(0, Ordering::Relaxed);
        self.revoke_all_sessions();
    }

    pub fn status_json(&self, st: &UnifiedDesktopState) -> Value {
        let cfg = st.config.read().unwrap().clone();
        let port = if self.bound_port() != 0 {
            self.bound_port()
        } else if cfg.lan_web_port >= 1024 {
            cfg.lan_web_port
        } else {
            DEFAULT_LAN_WEB_PORT
        };
        let running = self.is_running();
        let urls: Vec<String> = if running {
            detect_lan_ipv4_addrs()
                .into_iter()
                .map(|ip| format!("http://{ip}:{port}"))
                .collect()
        } else {
            Vec::new()
        };
        json!({
            "enabled": cfg.lan_web_enabled,
            "running": running,
            "port": port,
            "has_password": cfg.lan_web_password_hash.as_deref().is_some_and(|h| !h.trim().is_empty()),
            "urls": urls,
            "active_sessions": self.active_sessions_count(),
            "error": self.last_error.read().unwrap().clone(),
        })
    }
}

pub fn hash_lan_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| format!("密码哈希失败: {e}"))
}

pub fn verify_lan_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Returns `true` iff `peer_ip` belongs to THIS machine (loopback or any local NIC IP).
/// Used to strictly block self-control loops even when the local machine visits its own LAN URL.
pub fn is_same_host_ip(raw_ip: IpAddr) -> bool {
    let ip = raw_ip.to_canonical();
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    // Cross-platform OS-level ownership test: binding an ephemeral UDP port on `ip` succeeds
    // iff `ip` is assigned to a local network interface on this host.
    UdpSocket::bind(SocketAddr::new(ip, 0)).is_ok()
}

/// Discovers local non-loopback LAN IPv4 addresses for display in the LAN Web Console settings UI.
pub fn detect_lan_ipv4_addrs() -> Vec<String> {
    let mut ips: Vec<Ipv4Addr> = Vec::new();
    // 1. Primary default-route LAN IPv4 via non-sending UDP connect trick.
    for probe in ["223.5.5.5:80", "192.168.1.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(SocketAddr::V4(v4)) = sock.local_addr()
        {
            let ip = *v4.ip();
            if is_usable_lan_ipv4(ip) && !ips.contains(&ip) {
                ips.push(ip);
            }
        }
    }

    // 2. Enumerate additional Unix LAN interfaces (skipping loopback, Docker bridges, TUN).
    #[cfg(unix)]
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) == 0 && !ifap.is_null() {
            let mut cur = ifap;
            while !cur.is_null() {
                let ifa = &*cur;
                if !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
                    let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy();
                    let skip_if = name == "lo"
                        || name.starts_with("docker")
                        || name.starts_with("br-")
                        || name.starts_with("veth")
                        || name.starts_with("virbr")
                        || name.starts_with("moralink")
                        || name.starts_with("astmora")
                        || name.starts_with("tun");
                    if !skip_if && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET {
                        let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        if is_usable_lan_ipv4(ip) && !ips.contains(&ip) {
                            ips.push(ip);
                        }
                    }
                }
                cur = ifa.ifa_next;
            }
            libc::freeifaddrs(ifap);
        }
    }

    ips.into_iter().map(|ip| ip.to_string()).collect()
}

fn is_usable_lan_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
        return false;
    }
    // Exclude active MoraLink overlay mesh CIDR & legacy 100.64.0.0/10 from LAN browser display list.
    if astmora_p2p::link::is_overlay_virtual_ip(std::net::IpAddr::V4(ip)) {
        return false;
    }
    true
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn extract_lan_token(headers: &HeaderMap, query_token: Option<&str>) -> Option<String> {
    if let Some(q) = query_token.map(str::trim).filter(|s| s.starts_with("lan_tok_")) {
        return Some(q.to_string());
    }
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(raw) = auth
            .strip_prefix("Bearer ")
            .or_else(|| auth.strip_prefix("bearer "))
        && raw.trim().starts_with("lan_tok_")
    {
        return Some(raw.trim().to_string());
    }
    if let Some(cookie_hdr) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookie_hdr.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{LAN_SESSION_COOKIE}="))
                && !val.trim().is_empty()
            {
                return Some(val.trim().to_string());
            }
        }
    }
    None
}

pub(crate) fn check_lan_auth(
    st: &UnifiedDesktopState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    let Some(tok) = extract_lan_token(headers, query_token) else {
        return false;
    };
    st.lan_web.validate_session(&tok)
}

fn self_host_display_name(st: &UnifiedDesktopState) -> String {
    st.live_node
        .read()
        .unwrap()
        .as_ref()
        .map(|l| l.node_name.clone())
        .or_else(|| st.node_state.read().unwrap().as_ref().map(|n| n.node_name.clone()))
        .or_else(|| st.config.read().unwrap().node_name.clone())
        .unwrap_or_else(default_device_name)
}

pub(crate) fn is_self_asset_id(st: &UnifiedDesktopState, asset_id: &str) -> bool {
    if asset_id == LAN_SELF_SYNTHETIC_ASSET_ID {
        return true;
    }
    if let Some(ns) = st.node_state.read().unwrap().as_ref()
        && ns.primary_asset_id == asset_id
    {
        return true;
    }
    if let Some(live) = st.live_node.read().unwrap().as_ref() {
        let self_nid = st.keys.node_id();
        return live
            .catalog
            .read()
            .unwrap()
            .iter()
            .any(|a| a.id == asset_id && a.host_node_id == Some(self_nid));
    }
    false
}

/// Checks if a `/api/v1/assets/{asset_id}/invoke` request body targets an interactive remote-control
/// action on THIS host machine (which would cause a self-control loop from same-host browsers).
pub(crate) fn is_self_control_invoke_path(st: &UnifiedDesktopState, path: &str) -> bool {
    let Some(asset_id) = crate::console_common::extract_asset_invoke_id(path) else {
        return false;
    };
    is_self_asset_id(st, asset_id)
}

/// Returns `true` for control-plane API subpaths whose non-GET mutations are forbidden from
/// remote LAN visitor sessions (`keys`, `keys/*`, `groups`, `groups/*`, `assets/external`,
/// `assets/{id}`, `assets/{id}/groups`).
fn is_lan_forbidden_mutation_path(path: &str) -> bool {
    let segs: Vec<&str> = path.split('/').collect();
    match segs.as_slice() {
        ["keys", ..] => true,
        ["groups", ..] => true,
        ["assets", "external"] => true,
        ["assets", asset_id] if !asset_id.is_empty() => true,
        ["assets", asset_id, "groups", ..] if !asset_id.is_empty() => true,
        _ => false,
    }
}

async fn fetch_lan_releases_summary(st: &UnifiedDesktopState) -> Response {
    let base = st.updater.snapshot().releases_base_url;
    let url = format!("{}/api/v1/apps/moralink", base.trim_end_matches('/'));
    match st
        .http_client
        .get(&url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<Value>().await {
            Ok(body) => Json(body).into_response(),
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": format!("解析更新中心响应失败: {e}") })),
            )
                .into_response(),
        },
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            (
                status,
                Json(json!({ "ok": false, "error": format!("更新中心返回 HTTP {status}") })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": format!("连接更新中心失败: {e}") })),
        )
            .into_response(),
    }
}

// ── Loopback-ONLY management endpoint (`POST /api/local/lan-web`) ───────────────

#[derive(Deserialize)]
pub(crate) struct LanWebConfigureBody {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub revoke_sessions: bool,
}

pub(crate) async fn unified_api_lan_web_configure(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
    Json(body): Json<LanWebConfigureBody>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "unauthorized" })),
        )
            .into_response();
    }

    if let Some(port) = body.port
        && port < 1024
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "端口必须在 1024 ~ 65535 之间" })),
        )
            .into_response();
    }

    let mut new_hash: Option<String> = None;
    if let Some(ref raw_pw) = body.password {
        let trimmed = raw_pw.trim();
        if !trimmed.is_empty() {
            if trimmed.len() < 4 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "局域网访问密码至少需要 4 位字符" })),
                )
                    .into_response();
            }
            let pw_owned = trimmed.to_string();
            match tokio::task::spawn_blocking(move || hash_lan_password(&pw_owned)).await {
                Ok(Ok(h)) => new_hash = Some(h),
                Ok(Err(e)) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "ok": false, "error": e })),
                    )
                        .into_response();
                }
                Err(_) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "ok": false, "error": "密码加密任务失败" })),
                    )
                        .into_response();
                }
            }
        }
    }

    let mut password_changed = false;
    {
        let mut cfg = st.config.write().unwrap();
        if let Some(h) = new_hash {
            cfg.lan_web_password_hash = Some(h);
            password_changed = true;
        }
        if let Some(port) = body.port {
            cfg.lan_web_port = port;
        }
        let target_enabled = body.enabled.unwrap_or(cfg.lan_web_enabled);
        if target_enabled
            && cfg
                .lan_web_password_hash
                .as_deref()
                .is_none_or(|h| h.trim().is_empty())
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": "开启局域网 Web 访问前，请先设置访问密码（至少 4 位）"
                })),
            )
                .into_response();
        }
        cfg.lan_web_enabled = target_enabled;
    }

    if password_changed || body.revoke_sessions {
        st.lan_web.revoke_all_sessions();
    }
    st.save_config();

    if let Err(err) = st.lan_web.reconcile(st.clone()).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "ok": false,
                "error": err,
                "lan_web": st.lan_web.status_json(&st),
            })),
        )
            .into_response();
    }

    Json(json!({
        "ok": true,
        "lan_web": st.lan_web.status_json(&st),
    }))
    .into_response()
}

// ── Physically isolated LAN Remote Web Console Router (`0.0.0.0:<lan_port>`) ────

pub fn build_lan_web_router(state: Arc<UnifiedDesktopState>) -> Router {
    Router::new()
        .route("/", get(lan_serve_index))
        .route("/favicon.svg", get(lan_serve_favicon))
        .route("/favicon.ico", get(lan_serve_favicon_ico))
        .route("/manifest.webmanifest", get(lan_serve_manifest))
        .route("/assets/{*path}", get(lan_serve_asset))
        .route("/api/local/lan/info", get(lan_api_info))
        .route("/api/local/lan/login", post(lan_api_login))
        .route("/api/local/lan/logout", post(lan_api_logout))
        .route("/api/local/status", get(lan_api_status))
        .route("/api/local/update", get(lan_api_update_get))
        .route("/api/local/topology", get(lan_api_topology))
        .route(
            "/api/local/acp/agents",
            get(crate::acp_chat::lan_api_acp_agents),
        )
        .route(
            "/api/local/acp/scan",
            post(crate::acp_chat::lan_api_acp_scan),
        )
        .route(
            "/api/local/acp/sessions",
            get(crate::acp_chat::lan_api_acp_sessions),
        )
        .route(
            "/api/local/acp/sessions/{session_id}",
            get(crate::acp_chat::lan_api_acp_session_get)
                .delete(crate::acp_chat::lan_api_acp_session_delete),
        )
        .route(
            "/api/local/acp/close-all",
            post(crate::acp_chat::lan_api_acp_close_all),
        )
        .route("/ws/local/acp/chat", get(crate::acp_chat::lan_ws_acp_chat))
        .route("/ws/v1/assets/{asset_id}/stream", get(lan_ws_asset_stream))
        .route(
            "/ws/v1/assets/{asset_id}/acp",
            get(lan_ws_asset_acp_proxy),
        )
        .route("/ws/v1/ops/{*path}", get(lan_ws_ops_proxy))
        .route(
            "/api/v1/{*path}",
            any(lan_proxy_control_plane_api).layer(DefaultBodyLimit::disable()),
        )
        .with_state(state.clone())
        .merge({
            let weak_auth = Arc::downgrade(&state);
            let weak_proxy = Arc::downgrade(&state);
            crate::netcap_api::build_netcap_router(
                state.netcap.clone(),
                Arc::new(move |headers, q_tok| {
                    weak_auth
                        .upgrade()
                        .is_some_and(|s| check_lan_auth(&s, headers, q_tok))
                }),
                Arc::new(move || {
                    weak_proxy.upgrade().and_then(|s| {
                        s.live_node
                            .read()
                            .unwrap()
                            .as_ref()
                            .and_then(|l| l.proxy_addr)
                            .map(|a| a.to_string())
                    })
                }),
            )
        })
        .merge({
            let weak_auth = Arc::downgrade(&state);
            crate::netcap_remote::build_remote_netcap_router(
                state.remote_netcap_pool.clone(),
                Arc::new(move |headers, q_tok| {
                    weak_auth
                        .upgrade()
                        .is_some_and(|s| check_lan_auth(&s, headers, q_tok))
                }),
                crate::desktop_console::make_remote_netcap_dialer(&state),
            )
        })
}

#[cfg(not(feature = "web-console"))]
fn resolve_companion_console_base(st: &UnifiedDesktopState) -> String {
    st.console_ui_url
        .read()
        .unwrap()
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| {
            format!(
                "http://127.0.0.1:{}",
                astmora_control_proto::DEFAULT_LOCAL_API_PORT
            )
        })
}

#[cfg(not(feature = "web-console"))]
fn inject_head_script(html: &str, script_js: &str) -> String {
    let snippet = format!("<script>{script_js}</script>");
    if let Some(pos) = html.find("</head>") {
        let mut out = String::with_capacity(html.len() + snippet.len() + 1);
        out.push_str(&html[..pos]);
        out.push_str(&snippet);
        out.push_str(&html[pos..]);
        out
    } else if let Some(pos) = html.find("<head>") {
        let idx = pos + "<head>".len();
        let mut out = String::with_capacity(html.len() + snippet.len() + 1);
        out.push_str(&html[..idx]);
        out.push_str(&snippet);
        out.push_str(&html[idx..]);
        out
    } else {
        format!("{snippet}{html}")
    }
}

#[cfg(not(feature = "web-console"))]
async fn proxy_companion_ui_asset(
    st: &UnifiedDesktopState,
    rel_path: &str,
    req_headers: &HeaderMap,
) -> Response {
    let base = resolve_companion_console_base(st);
    let url = format!("{base}{rel_path}");
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .no_proxy()
        .build()
    else {
        return StatusCode::BAD_GATEWAY.into_response();
    };
    let mut builder = client.get(&url);
    if let Some(ae) = req_headers.get(header::ACCEPT_ENCODING) {
        builder = builder.header(header::ACCEPT_ENCODING, ae);
    }
    if let Some(inm) = req_headers.get(header::IF_NONE_MATCH) {
        builder = builder.header(header::IF_NONE_MATCH, inm);
    }
    let Ok(resp) = builder.send().await else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "error": format!("companion moralink-console UI unreachable at {base}")
            })),
        )
            .into_response();
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::OK);
    let mut out_headers = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_ENCODING,
        header::CACHE_CONTROL,
        header::ETAG,
        header::VARY,
    ] {
        if let Some(val) = resp.headers().get(&name) {
            out_headers.insert(name, val.clone());
        }
    }
    let bytes = resp.bytes().await.unwrap_or_default();
    (status, out_headers, bytes).into_response()
}

async fn lan_serve_favicon(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    #[cfg(feature = "web-console")]
    {
        let _ = st;
        serve_local_favicon(headers).await
    }
    #[cfg(not(feature = "web-console"))]
    {
        proxy_companion_ui_asset(&st, "/favicon.svg", &headers).await
    }
}

async fn lan_serve_favicon_ico(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    #[cfg(feature = "web-console")]
    {
        let _ = st;
        serve_local_favicon_ico(headers).await
    }
    #[cfg(not(feature = "web-console"))]
    {
        proxy_companion_ui_asset(&st, "/favicon.ico", &headers).await
    }
}

async fn lan_serve_manifest(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    #[cfg(feature = "web-console")]
    {
        let _ = st;
        serve_local_manifest(headers).await
    }
    #[cfg(not(feature = "web-console"))]
    {
        proxy_companion_ui_asset(&st, "/manifest.webmanifest", &headers).await
    }
}

async fn lan_serve_asset(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Response {
    if path.contains("..") || path.contains('\\') || path.contains('?') || path.contains('#') {
        return StatusCode::BAD_REQUEST.into_response();
    }
    #[cfg(feature = "web-console")]
    {
        let _ = st;
        serve_local_asset(Path(path), headers).await
    }
    #[cfg(not(feature = "web-console"))]
    {
        proxy_companion_ui_asset(&st, &format!("/assets/{path}"), &headers).await
    }
}

async fn lan_serve_index(
    State(st): State<Arc<UnifiedDesktopState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let host_name = self_host_display_name(&st);
    let same_host = is_same_host_ip(peer.ip());
    let authenticated = check_lan_auth(&st, &headers, None);
    let meta = json!({
        "lan_web": true,
        "host_name": host_name,
        "same_host": same_host,
        "authenticated": authenticated,
    });
    let inject = format!("window.__MORALINK_LAN_REMOTE__ = {meta};");
    #[cfg(feature = "web-console")]
    {
        serve_embedded_index(&inject)
    }
    #[cfg(not(feature = "web-console"))]
    {
        let base = resolve_companion_console_base(&st);
        let url = format!("{base}/__ui/index.html");
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .no_proxy()
            .build()
        else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let raw_html = resp.text().await.unwrap_or_default();
                let body = inject_head_script(&raw_html, &inject);
                (
                    [
                        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                        (header::CACHE_CONTROL, "no-store"),
                    ],
                    body,
                )
                    .into_response()
            }
            _ => (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                format!(
                    "<!doctype html><html><body style=\"font-family:system-ui;background:#0f1117;color:#e5e7eb;padding:32px\">\
                     <h3>MoraLink 控制台正在启动中…</h3>\
                     <p>请确认同机 <code>moralink-console</code> 服务（{base}）已运行后刷新页面。</p>\
                     </body></html>"
                ),
            )
                .into_response(),
        }
    }
}

async fn lan_api_info(
    State(st): State<Arc<UnifiedDesktopState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Json<Value> {
    Json(json!({
        "ok": true,
        "lan_web": true,
        "host_name": self_host_display_name(&st),
        "same_host": is_same_host_ip(peer.ip()),
        "authenticated": check_lan_auth(&st, &headers, None),
    }))
}

#[derive(Deserialize)]
struct LanLoginBody {
    password: String,
}

async fn lan_api_login(
    State(st): State<Arc<UnifiedDesktopState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(body): Json<LanLoginBody>,
) -> Response {
    let peer_ip = peer.ip().to_canonical();
    if let Err(wait_secs) = st.lan_web.check_rate_limit(peer_ip) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({
                "ok": false,
                "error": format!("密码错误次数过多，请 {wait_secs} 秒后重试")
            })),
        )
            .into_response();
    }

    let hash_opt = st.config.read().unwrap().lan_web_password_hash.clone();
    let Some(hash) = hash_opt.filter(|h| !h.trim().is_empty()) else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "宿主机尚未配置局域网访问密码" })),
        )
            .into_response();
    };

    let pw = body.password.trim().to_string();
    let ok = tokio::task::spawn_blocking(move || verify_lan_password(&pw, &hash))
        .await
        .unwrap_or(false);
    if !ok {
        st.lan_web.record_auth_failure(peer_ip);
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "局域网访问密码错误" })),
        )
            .into_response();
    }

    st.lan_web.clear_auth_failure(peer_ip);
    let token = st.lan_web.issue_session();
    let same_host = is_same_host_ip(peer_ip);
    let host_name = self_host_display_name(&st);
    let cookie = format!(
        "{LAN_SESSION_COOKIE}={token}; Path=/; Max-Age={LAN_SESSION_TTL_SECS}; HttpOnly; SameSite=Strict"
    );
    let mut resp = Json(json!({
        "ok": true,
        "lan_token": token,
        "host_name": host_name,
        "same_host": same_host,
    }))
    .into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn lan_api_logout(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if let Some(tok) = extract_lan_token(&headers, None) {
        st.lan_web.revoke_session(&tok);
    }
    let clear_cookie = format!("{LAN_SESSION_COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict");
    let mut resp = Json(json!({ "ok": true })).into_response();
    if let Ok(val) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn lan_api_status(
    State(st): State<Arc<UnifiedDesktopState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    let same_host = is_same_host_ip(peer.ip());
    let live = st.live_node.read().unwrap().clone();
    let ns = st.node_state.read().unwrap().clone();
    let host_name = self_host_display_name(&st);
    let virtual_ip = live
        .as_ref()
        .and_then(|l| l.virtual_ip.clone())
        .or_else(|| ns.as_ref().map(|n| n.virtual_ip.clone()).filter(|v| !v.is_empty()));

    Json(json!({
        "ok": true,
        "mode": "lan-remote",
        "unified_app": false,
        "lan_remote": true,
        "lan_same_host": same_host,
        "client_is_local": false,
        "viewer_supported": false,
        "native_viewers": [],
        "web_control_supported": true,
        "forwards_supported": false,
        "exit_supported": false,
        "self_node_id": st.keys.node_id(),
        "self_node_name": host_name,
        "self_virtual_ip": virtual_ip,
        "server_configured": true,
        "has_access_key": true,
        "stream_host_running": st.stream_port.is_some(),
        "stream_port": st.stream_port,
        "tun_enabled": live.as_ref().is_some_and(|l| l.tun_router.read().unwrap().is_some()),
        "node_running": live.is_some(),
        "joined": ns.is_some(),
        "acp_supported": true,
        "acp_available_count": st.acp_chat.available_count(),
        "app_version_name": astmora_control_proto::app_version_name(),
        "app_version_code": astmora_control_proto::app_version_code(),
        "update_available_version": st.updater.available_version_name(),
        "releases_base_url": st.updater.snapshot().releases_base_url,
    }))
    .into_response()
}

async fn lan_api_update_get(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    let mut snap = st.updater.snapshot();
    // Remote LAN visitors may view host update status but never trigger host binary restarts.
    snap.supports_auto_apply = false;
    Json(snap).into_response()
}

async fn lan_api_topology(
    State(st): State<Arc<UnifiedDesktopState>>,
    headers: HeaderMap,
) -> Response {
    if !check_lan_auth(&st, &headers, None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }
    let live = st.live_node.read().unwrap().clone();
    let Some(live) = live else {
        return Json(json!({ "ok": true, "peers": [] })).into_response();
    };
    crate::local_console::local_api_topology_inner(live, st.current_access_key()).await
}

fn synthetic_self_asset_json(st: &UnifiedDesktopState) -> Value {
    let platform = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let mut actions = vec![json!({
        "name": "node.status",
        "description": "Host node status",
        "dangerous": false,
        "required_cap": "observe"
    })];
    if st.stream_port.is_some() {
        actions.push(json!({
            "name": "stream.moralink",
            "description": "MoraLink LAN real-time remote desktop host",
            "dangerous": false,
            "required_cap": "observe"
        }));
    }
    json!({
        "id": LAN_SELF_SYNTHETIC_ASSET_ID,
        "kind": if cfg!(target_os = "linux") { "server" } else { "desktop" },
        "name": self_host_display_name(st),
        "alias": "lan-host",
        "host_node_id": st.keys.node_id(),
        "host_platform": platform,
        "is_primary_node": true,
        "online": true,
        "virtual_ip": "LAN",
        "target_proto": "tcp",
        "actions": actions,
        "acp_agents": st.acp_chat.list_agents(),
        "tags": ["lan-host"],
        "groups": [],
    })
}

async fn lan_proxy_control_plane_api(
    State(st): State<Arc<UnifiedDesktopState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(path): Path<String>,
    mut req: Request,
) -> Response {
    if !check_lan_auth(&st, req.headers(), None) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "lan_auth_required" })),
        )
            .into_response();
    }

    // Validate subpath against traversal / slash smuggling BEFORE blocklists or self-loop checks!
    if let Err(reason) = crate::console_common::validate_proxy_subpath(&path) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }
    if let Some(raw_subpath) = req.uri().path().strip_prefix("/api/v1/")
        && let Err(reason) = crate::console_common::validate_proxy_subpath(raw_subpath)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }

    // Block master key & group-membership mutations from remote LAN sessions.
    if is_lan_forbidden_mutation_path(&path) && req.method() != axum::http::Method::GET {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "局域网访客模式禁止修改主控访问码或设备分组权限" })),
        )
            .into_response();
    }

    // Enforce OS-level same-host self-loop guard on remote-control invoke actions.
    if is_same_host_ip(peer.ip())
        && req.method() == axum::http::Method::POST
        && is_self_control_invoke_path(&st, &path)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "为防止本机控制本机陷入死循环，已禁止在本机浏览器向当前宿主机发送远控指令"
            })),
        )
            .into_response();
    }

    let norm_sub = path.trim_start_matches('/');
    if norm_sub == "ops/local-bridge" || norm_sub.starts_with("ops/local-bridge/") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "禁止直接访问内部桥接接口" })),
        )
            .into_response();
    }
    let is_releases_summary_get =
        path == "releases/summary" && req.method() == axum::http::Method::GET;
    let server_url_opt = st.current_server_url();
    let access_key_opt = st.current_access_key();

    // Pure-LAN offline fallback: even if Computer A hasn't logged into a Control Server yet,
    // Computer B can still discover and 60fps-control Computer A directly over LAN!
    if server_url_opt.is_none() || access_key_opt.is_none() {
        if path == "health" {
            return Json(json!({
                "ok": true,
                "bundle_id": astmora_identity::APP_BUNDLE_ID,
                "domain_id": "lan.local",
                "server_root_pubkey": "",
                "relay_addrs": [],
                "online_nodes": 1,
                "releases_base_url": st.updater.snapshot().releases_base_url,
            }))
            .into_response();
        }
        if path == "assets" {
            return Json(json!([synthetic_self_asset_json(&st)])).into_response();
        }
        if is_releases_summary_get {
            return fetch_lan_releases_summary(&st).await;
        }
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "error": "宿主机尚未登录控制面，当前仅支持局域网直连控制宿主机本身"
            })),
        )
            .into_response();
    }

    let mut server_url = server_url_opt.unwrap();
    let access_key = access_key_opt.unwrap();

    // Inject Computer A's control-plane Bearer token server-side so Computer B never sees it.
    if let Ok(val) = HeaderValue::from_str(&format!("Bearer {access_key}")) {
        req.headers_mut().insert(header::AUTHORIZATION, val);
    }

    // Follow Active Server cluster failover if primary is down.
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

    let is_assets_list_get = path == "assets" && req.method() == axum::http::Method::GET;
    #[cfg(feature = "local-ops")]
    let upstream_base = if crate::local_ops::is_local_data_ops_subpath(&path) {
        format!("http://127.0.0.1:{}", st.local_api_port)
    } else {
        server_url.clone()
    };
    #[cfg(not(feature = "local-ops"))]
    let upstream_base = server_url.clone();

    let st_boost = st.clone();
    let resp = proxy_control_plane_api_with_boost(
        &st.http_client,
        &upstream_base,
        &path,
        req,
        move |asset_id: String| {
            let st_inner = st_boost.clone();
            async move {
                let live_opt = st_inner.live_node.read().unwrap().clone();
                if let Some(live) = live_opt {
                    let asset = live
                        .catalog
                        .read()
                        .unwrap()
                        .iter()
                        .find(|a| a.id == asset_id)
                        .cloned();
                    let dst_node_id = asset.as_ref().and_then(|a| a.host_node_id);
                    let vip = asset.as_ref().and_then(|a| a.virtual_ip.as_deref());
                    let name_hint = asset.as_ref().map(|a| a.name.clone());
                    let ips = collect_node_candidate_ips(&live, dst_node_id, vip).await;
                    return maybe_boost_android_shell_host_async(
                        asset_id,
                        ips,
                        name_hint,
                        true,
                        Duration::from_millis(2800),
                    )
                    .await;
                }
                maybe_boost_android_shell_host_async(
                    asset_id,
                    Vec::new(),
                    None,
                    true,
                    Duration::from_millis(2800),
                )
                .await
            }
        },
    )
    .await;

    // Even if Computer A logged into Control Server without joining as a mesh node yet,
    // prepend its synthetic LAN host entry so Computer B can control BOTH Computer A and all other machines.
    if is_assets_list_get && resp.status().is_success() && st.stream_port.is_some() {
        let (parts, body) = resp.into_parts();
        if let Ok(bytes) = axum::body::to_bytes(body, 8 * 1024 * 1024).await {
            if let Ok(Value::Array(mut arr)) = serde_json::from_slice::<Value>(&bytes) {
                let self_nid = st.keys.node_id().to_string();
                let has_self = arr.iter().any(|item| {
                    item.get("host_node_id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|nid| nid == self_nid)
                });
                if !has_self {
                    arr.insert(0, synthetic_self_asset_json(&st));
                    return Json(Value::Array(arr)).into_response();
                }
            }
            return Response::from_parts(parts, axum::body::Body::from(bytes));
        }
        return StatusCode::BAD_GATEWAY.into_response();
    }

    // If an older control server does not yet expose `/api/v1/releases/summary`, serve the
    // release-hub summary directly from this host so LAN visitors still see update metadata cleanly.
    if is_releases_summary_get && resp.status() == StatusCode::NOT_FOUND {
        return fetch_lan_releases_summary(&st).await;
    }

    resp
}

async fn lan_ws_ops_proxy(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(path): Path<String>,
    Query(mut query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let q_tok = query
        .get("lan_token")
        .or_else(|| query.get("token"))
        .cloned();
    if !check_lan_auth(&st, &headers, q_tok.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "lan_auth_required").into_response();
    }
    if let Err(reason) = crate::console_common::validate_proxy_subpath(&path) {
        return (StatusCode::BAD_REQUEST, reason).into_response();
    }
    let Some(server_url) = st.current_server_url() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "server_not_configured").into_response();
    };
    let Some(access_key) = st.current_access_key() else {
        return (StatusCode::UNAUTHORIZED, "host_not_logged_in").into_response();
    };
    query.remove("lan_token");
    query.insert("token".into(), access_key);
    #[cfg(feature = "local-ops")]
    let ws_upstream = if crate::local_ops::is_local_ws_ops_subpath(&path) {
        format!("http://127.0.0.1:{}", st.local_api_port)
    } else {
        server_url
    };
    #[cfg(not(feature = "local-ops"))]
    let ws_upstream = server_url;
    local_ws_ops_proxy_to(ws_upstream, path, query, ws)
}

async fn lan_ws_asset_acp_proxy(
    State(st): State<Arc<UnifiedDesktopState>>,
    Path(asset_id): Path<String>,
    Query(mut query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let q_tok = query
        .get("lan_token")
        .or_else(|| query.get("token"))
        .cloned();
    if !check_lan_auth(&st, &headers, q_tok.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "lan_auth_required").into_response();
    }
    let Some(server_url) = st.current_server_url() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "server_not_configured").into_response();
    };
    let Some(access_key) = st.current_access_key() else {
        return (StatusCode::UNAUTHORIZED, "host_not_logged_in").into_response();
    };
    query.remove("lan_token");
    query.insert("token".into(), access_key);
    local_ws_asset_acp_proxy_to(server_url, asset_id, query, ws)
}

async fn lan_ws_asset_stream(
    State(st): State<Arc<UnifiedDesktopState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path(asset_id): Path<String>,
    Query(mut query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let q_tok = query
        .get("lan_token")
        .or_else(|| query.get("token"))
        .cloned();
    if !check_lan_auth(&st, &headers, q_tok.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "lan_auth_required").into_response();
    }
    let ws = match ws {
        Ok(w) => w,
        Err(e) => return e.into_response(),
    };
    query.remove("lan_token");

    let same_host = is_same_host_ip(peer.ip());
    let allow_self_stream = !same_host;

    // Direct pure-LAN self-host stream (works even before Computer A joins a Control Server,
    // AND when Computer B controls Computer A!).
    if is_self_asset_id(&st, &asset_id) {
        return ws.on_upgrade(move |mut client_ws| async move {
            if !allow_self_stream {
                send_ws_fatal_error(
                    &mut client_ws,
                    "为防止本机控制本机陷入死循环，已禁止从本机浏览器远控当前宿主机；请从局域网其他电脑或手机打开此地址",
                )
                .await;
                return;
            }
            let Some(base_port) = st.stream_port else {
                send_ws_fatal_error(
                    &mut client_ws,
                    "宿主机未开启内置实时远控引擎（--no-stream）",
                )
                .await;
                return;
            };
            let stream_port = crate::local_console::query_stream_port_override(&query, base_port);
            let target = build_bridge_target(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), stream_port),
                &query,
                false, // Remote Computer B controlling Computer A -> NOT a self-loop!
            );
            handle_ws_stream(client_ws, target, st.ws_sessions.clone(), None, None).await;
        });
    }

    // Remote machine stream through Computer A's mesh / TUN / LAN / PeerLink Ch1 gateway.
    let Some(access_key) = st.current_access_key() else {
        return (StatusCode::UNAUTHORIZED, "host_not_logged_in").into_response();
    };
    if let Some(live) = st.live_node.read().unwrap().clone() {
        return ws.on_upgrade(move |socket| {
            handle_local_stream_ws_with_policy(
                socket,
                live,
                asset_id,
                access_key,
                query,
                allow_self_stream,
            )
        });
    }
    let Some(server_url) = st.current_server_url() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "server_not_configured").into_response();
    };
    ws.on_upgrade(move |mut client_ws| async move {
        let ws_base = crate::local_console::build_server_ws_fallback_url(
            &server_url,
            &asset_id,
            &access_key,
            &query,
        );
        match tokio_tungstenite::connect_async_with_config(&ws_base, None, true).await {
            Ok((upstream_ws, _)) => {
                crate::local_console::bridge_ws_streams(client_ws, upstream_ws).await;
            }
            Err(e) => {
                send_ws_fatal_error(
                    &mut client_ws,
                    &format!("无法通过宿主机连接远端设备串流: {e}"),
                )
                .await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_forbidden_mutation_paths_block_keys_groups_and_asset_groups() {
        for blocked in [
            "keys",
            "keys/key_123",
            "groups",
            "groups/grp_1",
            "groups/grp_1/assets",
            "groups/grp_1/assets/ast_1",
            "assets/external",
            "assets/ast_1",
            "assets/ast_1/groups",
            "assets/ast_1/groups/grp_1",
        ] {
            assert!(
                is_lan_forbidden_mutation_path(blocked),
                "expected {blocked} mutation to be blocked on LAN web"
            );
        }
        for allowed in [
            "health",
            "assets",
            "assets/ast_1/invoke",
            "assets/ast_1/acp/probe",
            "assets/ast_1/acp/close",
            "releases/summary",
            "ops/ssh/ast_1/exec",
        ] {
            assert!(
                !is_lan_forbidden_mutation_path(allowed),
                "expected {allowed} to not be blocked as key/group mutation"
            );
        }
    }
}

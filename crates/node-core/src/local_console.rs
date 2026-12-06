//! Local loopback console HTTP server, built-in native MoraLink viewer launcher,
//! built-in zero-async WS↔UDP media bridge (`/internal/ws/stream`),
//! control-plane `/api/v1/*` reverse proxy, and P2P WebSocket stream router.
//!
//! 100% self-contained inside Astmora Link (`astmora-node`) — zero external project dependencies.

use crate::actions::ActionRegistry;
use crate::android_shell_boost::{AndroidBoostReport, maybe_boost_android_shell_host_async};
use crate::client::ControlClient;
use crate::console_common::{
    ResolvedUdpStreamTarget, SELF_LOOP_WS_ERROR_MSG, SelfNodeIdentity, advertised_stream_udp_port,
    boost_android_phone_before_stream, build_internal_stream_uri, build_remote_window_title,
    effective_stream_udp_port, enrich_topology_response, execute_android_boost, execute_rdp_launch,
    extract_asset_invoke_id, extract_control_key, extract_ws_access_token,
    forwards_create_response, forwards_delete_response, forwards_list_response,
    forwards_toggle_response, handle_skills_get, handle_skills_install, handle_skills_sync_profile,
    handle_skills_uninstall, is_self_remote_target, launch_native_moralink_viewer,
    prepare_rdp_launch, probe_udp_stream_reachable, recommended_stream_params, resolve_bridge_port,
    resolve_remote_mode, resolve_stream_udp_port, self_invoke_forbidden_response,
    self_loop_open_error_response, spawn_ephemeral_tcp_tunnel, terminate_previous_viewers,
    unauthorized_response, viewer_keys_for_port,
};
use crate::exit_network::{ExitNetworkManager, ExitNetworkUpdate};
use crate::latency::LatencyProber;
use crate::port_forward::{CreatePortForwardRequest, PortForwardManager};
use crate::udp_tunnel::LocalCh1UdpTunnel;
use crate::ws_bridge::{WebSessionRegistry, handle_ws_stream};
use astmora_control_proto::AssetSummary;
use astmora_identity::{
    Capability, CapabilitySet, NodeId, NodeKeypair, PortProtocol, TargetRule,
};
use astmora_p2p::{ConnectConfig, PeerLink, PeerPathKind, StreamHeader, StreamKind};
use astmora_tun::TunRouter;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::{any, delete, get, post};
use rand::RngCore;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tracing::{debug, warn};

// Re-export shared symbols so external callers (`apps/node`, `lan_web.rs`, `acp_chat.rs`,
// `runtime.rs`, `ctl_phone.rs`, and tests) remain 100% source-compatible.
pub use crate::console_common::{
    DEFAULT_LOCAL_API_PORT, DEFAULT_STREAM_UDP_PORT, actions_with_stream, detect_native_viewers,
};
pub(crate) use crate::console_common::{
    AndroidBoostRequest, OpenNativeRemoteRequest, SkillManageBody, TogglePortForwardRequest,
    bridge_ws_streams, build_bridge_target, build_server_ws_fallback_url, check_bearer,
    enforce_loopback_guard, generate_local_token, internal_ws_stream_with,
    local_ws_asset_acp_proxy_to, local_ws_ops_proxy_to, proxy_control_plane_api_with_boost,
    query_stream_port_override, send_ws_fatal_error, serve_embedded_index, serve_local_asset,
    serve_local_favicon, serve_local_favicon_ico, serve_local_manifest,
};
#[cfg(feature = "ctl-cli")]
pub(crate) use crate::console_common::response_needs_android_shell_boost;

/// Returns a cryptographically random per-process boot identifier (`boot_<32 hex chars>`).
/// Stays constant across reconnects within the same OS process and changes immediately after a
/// self-update restart so `/api/local/ping` callers can reliably detect the upgraded instance.
pub fn process_boot_id() -> String {
    static BOOT_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BOOT_ID
        .get_or_init(|| {
            let mut raw = [0u8; 16];
            rand::rngs::OsRng.fill_bytes(&mut raw);
            let mut out = String::with_capacity(37);
            out.push_str("boot_");
            for b in raw {
                use std::fmt::Write;
                let _ = write!(&mut out, "{b:02x}");
            }
            out
        })
        .clone()
}

/// Shared state for the node's local loopback HTTP/WS console API and built-in media bridge.
pub struct LocalConsoleState {
    pub boot_id: String,
    pub node_id: NodeId,
    pub node_name: String,
    pub server_url: String,
    pub udp_addr: SocketAddr,
    pub local_api_port: u16,
    pub virtual_ip: Option<String>,
    pub proxy_addr: Option<SocketAddr>,
    pub stream_port: Option<u16>,
    pub native_viewer_supported: bool,
    pub token: String,
    pub keys: Arc<NodeKeypair>,
    pub control: Arc<ControlClient>,
    pub endpoint: Arc<astmora_p2p::PeerLinkEndpoint>,
    pub actions: ActionRegistry,
    pub port_forwards: Arc<PortForwardManager>,
    pub exit_manager: Arc<ExitNetworkManager>,
    pub tun_router: Arc<RwLock<Option<Arc<TunRouter>>>>,
    pub catalog: Arc<RwLock<Vec<AssetSummary>>>,
    pub latency: Arc<LatencyProber>,
    pub ws_sessions: Arc<WebSessionRegistry>,
    pub active_viewers: std::sync::Mutex<HashMap<String, u32>>,
    pub http_client: reqwest::Client,
    pub updater: Arc<crate::updater::SelfUpdater>,
    pub netcap: Arc<astmora_netcap::NetcapManager>,
}

pub fn build_local_console_router(state: Arc<LocalConsoleState>) -> Router {
    let router = Router::new()
        .route("/", get(serve_local_index))
        .route("/favicon.svg", get(serve_local_favicon))
        .route("/favicon.ico", get(serve_local_favicon_ico))
        .route("/manifest.webmanifest", get(serve_local_manifest))
        .route("/assets/{*path}", get(serve_local_asset))
        .route("/api/local/ping", get(local_api_ping))
        .route("/api/local/status", get(local_api_status))
        .route("/api/local/update", get(local_api_update_get))
        .route("/api/local/update/check", post(local_api_update_check))
        .route("/api/local/update/apply", post(local_api_update_apply))
        .route("/api/local/remote/open", post(local_api_remote_open))
        .route("/api/local/android/boost", post(local_api_android_boost))
        .route(
            "/api/local/forwards",
            get(local_api_forwards_list).post(local_api_forwards_create),
        )
        .route(
            "/api/local/forwards/{id}/toggle",
            post(local_api_forwards_toggle),
        )
        .route("/api/local/forwards/{id}", delete(local_api_forwards_delete))
        .route(
            "/api/local/exit",
            get(local_api_exit_get)
                .post(local_api_exit_update)
                .put(local_api_exit_update),
        )
        .route("/api/local/topology", get(local_api_topology))
        .route("/api/local/latency", get(local_api_latency))
        .route("/api/local/skills", get(local_api_skills_get))
        .route("/api/local/skills/install", post(local_api_skills_install))
        .route(
            "/api/local/skills/uninstall",
            post(local_api_skills_uninstall),
        )
        .route(
            "/api/local/skills/sync-profile",
            post(local_api_skills_sync_profile),
        )
        .route("/internal/ws/stream", get(internal_ws_stream))
        .route("/ws/v1/assets/{asset_id}/stream", get(local_ws_asset_stream))
        .route("/ws/v1/assets/{asset_id}/acp", get(local_ws_asset_acp_proxy))
        .route("/ws/v1/ops/{*path}", get(local_ws_ops_proxy))
        .route(
            "/api/v1/{*path}",
            any(proxy_control_plane_api).layer(DefaultBodyLimit::disable()),
        )
        .with_state(state.clone());

    #[cfg(feature = "local-ops")]
    let router = {
        let weak = Arc::downgrade(&state);
        let server_url = state.server_url.clone();
        let backend = crate::local_ops::LocalNodeOpsBackend::new(
            state.http_client.clone(),
            state.node_id,
            state.keys.clone(),
            Arc::new(move || Some(server_url.clone())),
            Arc::new(move || weak.upgrade()),
        );
        router.merge(astmora_ops::build_local_data_ops_router(
            astmora_ops::OpsState::new(backend),
        ))
    };

    let paddr = state.proxy_addr.map(|a| a.to_string());
    let router = router.merge(crate::netcap_api::build_bearer_netcap_router(
        state.netcap.clone(),
        state.token.clone(),
        Arc::new(move || paddr.clone()),
    ));
    let remote_pool = Arc::new(crate::netcap_remote::RemoteNetcapPool::new());
    let weak_remote = Arc::downgrade(&state);
    let remote_dial: crate::netcap_remote::NetcapRemoteDialFn =
        Arc::new(move |asset_id, _access_key| {
            let weak = weak_remote.clone();
            Box::pin(async move {
                let st = weak
                    .upgrade()
                    .ok_or_else(|| "local console closed".to_string())?;
                let catalog = st.catalog.read().unwrap().clone();
                crate::netcap_remote::dial_live_node_for_netcap(
                    &st.control,
                    &st.endpoint,
                    &st.keys,
                    st.node_id,
                    &catalog,
                    &asset_id,
                )
                .await
            })
        });
    let router = router.merge(crate::netcap_remote::build_bearer_remote_netcap_router(
        remote_pool,
        state.token.clone(),
        remote_dial,
    ));

    router.layer(axum::middleware::from_fn(enforce_loopback_guard))
}

async fn serve_local_index(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
) -> Response {
    #[cfg(not(feature = "web-console"))]
    {
        let wants_html = headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .map(|a| a.contains("text/html") || a.contains("*/*"))
            .unwrap_or(true);
        let host_is_console = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|h| h.ends_with(":16889"));
        if wants_html
            && !host_is_console
            && tokio::time::timeout(
                Duration::from_millis(150),
                tokio::net::TcpStream::connect("127.0.0.1:16889"),
            )
            .await
            .is_ok_and(|r| r.is_ok())
        {
            return axum::response::Redirect::temporary("http://127.0.0.1:16889").into_response();
        }
    }
    let _ = headers;
    let token_json = serde_json::to_string(&st.token).unwrap_or_else(|_| "\"\"".into());
    serve_embedded_index(&format!("window.__MORALINK_LOCAL_TOKEN__={token_json};"))
}

async fn local_api_ping(State(st): State<Arc<LocalConsoleState>>) -> impl IntoResponse {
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
            "mode": "desktop-node",
            "client_is_local": true,
            "local_ops": cfg!(feature = "local-ops"),
            "boot_id": st.boot_id,
            "bundle_id": astmora_identity::APP_BUNDLE_ID,
        })),
    )
}

async fn local_api_status(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let tun_enabled = st.tun_router.read().unwrap().is_some();
    let native_viewers = detect_native_viewers(st.native_viewer_supported);
    let forwards_count = st.port_forwards.list().await.len();
    let exit_status = st.exit_manager.status();
    Json(json!({
        "ok": true,
        "boot_id": st.boot_id,
        "bundle_id": astmora_identity::APP_BUNDLE_ID,
        "client_is_local": true,
        "node_id": st.node_id,
        "self_node_id": st.node_id,
        "name": st.node_name,
        "self_node_name": st.node_name,
        "udp_addr": st.udp_addr,
        "virtual_ip": st.virtual_ip,
        "self_virtual_ip": st.virtual_ip,
        "server_url": st.server_url,
        "tun_enabled": tun_enabled,
        "proxy_addr": st.proxy_addr,
        "stream_port": st.stream_port,
        "viewer_supported": !native_viewers.is_empty(),
        "native_viewers": native_viewers,
        "web_control_supported": true,
        "forwards_supported": true,
        "forwards_count": forwards_count,
        "exit_supported": true,
        "exit_advertise": exit_status.config.advertise_exit,
        "exit_mode": exit_status.config.mode,
        "exit_active_node_name": exit_status.effective_exit_node_name,
        "exit_tun_active": exit_status.tun_exit_active,
        "exit_proxy_active": exit_status.proxy_enabled,
        "ch1_udp_stream_supported": true,
        "app_version_name": astmora_control_proto::app_version_name(),
        "app_version_code": astmora_control_proto::app_version_code(),
        "update_available_version": st.updater.available_version_name(),
        "releases_base_url": st.updater.snapshot().releases_base_url,
        "actions": actions_with_stream(&st.actions, Some(st.local_api_port), st.stream_port),
    }))
    .into_response()
}

#[derive(serde::Deserialize, Default)]
struct LocalUpdateCheckBody {
    #[serde(default)]
    releases_base_url: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct LocalUpdateApplyBody {
    #[serde(default)]
    force: bool,
}

async fn local_api_update_get(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    Json(st.updater.snapshot()).into_response()
}

async fn local_api_update_check(
    State(st): State<Arc<LocalConsoleState>>,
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

async fn local_api_update_apply(
    State(st): State<Arc<LocalConsoleState>>,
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

async fn local_api_topology(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    let control_key = extract_control_key(&headers, &query, None);
    local_api_topology_inner(st, control_key).await
}

pub(crate) async fn local_api_topology_inner(
    st: Arc<LocalConsoleState>,
    control_key: Option<String>,
) -> Response {
    // Asking for the topology is also what keeps latency probing going.
    st.latency.poll();
    let forwards = st.port_forwards.list().await;
    let exit_status = st.exit_manager.status();
    let (tun_active, mut active_peers_map): (bool, HashMap<String, Value>) = {
        let guard = st.tun_router.read().unwrap();
        match guard.as_ref() {
            Some(router) => {
                let mut m = HashMap::new();
                for (nid, snap) in router.active_peer_snapshots() {
                    let nid_s = nid.to_string();
                    m.insert(
                        nid_s.clone(),
                        json!({
                            "node_id": nid_s,
                            "path_kind": match snap.kind {
                                PeerPathKind::Direct => "direct",
                                PeerPathKind::Relay => "relay",
                            },
                            "rtt_ms": snap.rtt_ms,
                            "active_addr": snap.active_addr.to_string(),
                            "source": "tun",
                        }),
                    );
                }
                (true, m)
            }
            None => (false, HashMap::new()),
        }
    };
    for f in &forwards {
        if !f.enabled {
            continue;
        }
        let nid_s = f.dst_node_id.to_string();
        if let Some(ref pkind) = f.path_kind {
            active_peers_map.entry(nid_s.clone()).or_insert_with(|| {
                json!({
                    "node_id": nid_s,
                    "path_kind": pkind,
                    "rtt_ms": f.rtt_ms.unwrap_or(0),
                    "active_addr": f.bound_addr.as_deref().unwrap_or(&f.listen_addr),
                    "source": "forward",
                })
            });
        }
    }
    let active_peers: Vec<Value> = active_peers_map.into_values().collect();
    let local_meta = json!({
        "self_node_id": st.node_id.to_string(),
        "self_node_name": st.node_name,
        "self_virtual_ip": st.virtual_ip,
        "proxy_addr": st.proxy_addr.map(|a| a.to_string()),
        "controller_only": false,
        "tun_active": tun_active,
        "exit": exit_status,
        "active_peers": active_peers,
        "forwards": forwards,
    });

    enrich_topology_response(
        &st.http_client,
        Some(st.server_url.as_str()),
        control_key.as_deref(),
        local_meta,
    )
    .await
}

async fn local_api_skills_get(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    handle_skills_get(&headers, &st.token)
}

async fn local_api_skills_install(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    body: Option<Json<SkillManageBody>>,
) -> impl IntoResponse {
    handle_skills_install(&headers, &st.token, body, Some(st.server_url.clone()), None)
}

async fn local_api_skills_uninstall(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    body: Option<Json<SkillManageBody>>,
) -> impl IntoResponse {
    handle_skills_uninstall(&headers, &st.token, body)
}

async fn local_api_skills_sync_profile(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    Json(req): Json<SkillManageBody>,
) -> impl IntoResponse {
    handle_skills_sync_profile(&headers, &st.token, req, Some(st.server_url.clone()), None)
}

async fn local_api_exit_get(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    st.latency.poll();
    Json(st.exit_manager.status()).into_response()
}

async fn local_api_latency(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    Json(latency_report(&st)).into_response()
}

/// Latency to every online peer; also what keeps the prober going.
pub(crate) fn latency_report(st: &LocalConsoleState) -> Value {
    let report = st.latency.poll();
    let peers: HashMap<String, crate::latency::PeerLatency> = report
        .iter()
        .map(|peer| (peer.node_id.to_string(), peer.clone()))
        .collect();
    json!({
        "ok": true,
        "self_node_id": st.node_id.to_string(),
        "peers": peers,
    })
}

async fn local_api_exit_update(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    Json(req): Json<ExitNetworkUpdate>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    match st.exit_manager.update_config(req) {
        Ok(status) => Json(status).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

async fn local_api_forwards_list(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    forwards_list_response(&st.port_forwards).await
}

async fn local_api_forwards_create(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    Json(req): Json<CreatePortForwardRequest>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    forwards_create_response(&st.port_forwards, req).await
}

async fn local_api_forwards_toggle(
    State(st): State<Arc<LocalConsoleState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Option<Json<TogglePortForwardRequest>>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    forwards_toggle_response(&st.port_forwards, &id, body).await
}

async fn local_api_forwards_delete(
    State(st): State<Arc<LocalConsoleState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    forwards_delete_response(&st.port_forwards, id).await
}

async fn local_api_android_boost(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    Json(req): Json<AndroidBoostRequest>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    local_api_android_boost_inner(st, req, None).await
}

pub(crate) async fn local_api_android_boost_inner(
    st: Arc<LocalConsoleState>,
    req: AndroidBoostRequest,
    fallback_access_key: Option<String>,
) -> Response {
    let catalog_asset = req.asset_id.as_deref().and_then(|aid| {
        st.catalog
            .read()
            .unwrap()
            .iter()
            .find(|a| a.id == aid)
            .cloned()
    });
    let dst_node_id = req
        .dst_node_id
        .as_deref()
        .and_then(|s| s.trim().parse::<NodeId>().ok())
        .or_else(|| catalog_asset.as_ref().and_then(|a| a.host_node_id));
    let name_hint = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| catalog_asset.as_ref().map(|a| a.name.clone()));
    let vip = req
        .virtual_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| catalog_asset.as_ref().and_then(|a| a.virtual_ip.as_deref()));
    let cache_key = req
        .asset_id
        .clone()
        .or_else(|| dst_node_id.map(|n| n.to_string()))
        .or_else(|| name_hint.clone())
        .unwrap_or_default();

    let ips = collect_node_candidate_ips(&st, dst_node_id, vip).await;
    let ctl_key = req
        .control_access_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_access_key);

    execute_android_boost(
        &st.http_client,
        Some(st.server_url.as_str()),
        req.asset_id.as_deref(),
        ctl_key.as_deref(),
        cache_key,
        ips,
        name_hint,
        req.force.unwrap_or(true),
    )
    .await
}

async fn local_api_remote_open(
    State(st): State<Arc<LocalConsoleState>>,
    headers: HeaderMap,
    Json(req): Json<OpenNativeRemoteRequest>,
) -> impl IntoResponse {
    if !check_bearer(&headers, &st.token) {
        return unauthorized_response();
    }
    local_api_remote_open_inner(st, req, None, None).await
}

pub(crate) async fn local_api_remote_open_inner(
    st: Arc<LocalConsoleState>,
    req: OpenNativeRemoteRequest,
    fallback_access_key: Option<String>,
    extra_viewers: Option<&std::sync::Mutex<HashMap<String, u32>>>,
) -> Response {
    let catalog_asset = req.asset_id.as_deref().and_then(|aid| {
        st.catalog
            .read()
            .unwrap()
            .iter()
            .find(|a| a.id == aid)
            .cloned()
    });
    let req_nid = req
        .dst_node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let req_vip = req
        .virtual_ip
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| catalog_asset.as_ref().and_then(|a| a.virtual_ip.as_deref()));

    // Strict anti-self-loop protection (shared across node and controller-only modes).
    let identity = SelfNodeIdentity {
        node_id: st.node_id,
        virtual_ip: st.virtual_ip.as_deref(),
        primary_asset_id: None,
    };
    if is_self_remote_target(
        &identity,
        req.asset_id.as_deref(),
        req_nid,
        req_vip,
        catalog_asset.as_ref().and_then(|a| a.host_node_id),
    ) {
        return self_loop_open_error_response();
    }

    let tun_enabled = st.tun_router.read().unwrap().is_some();
    let has_native_viewer =
        crate::console_common::find_native_viewer_executable(st.native_viewer_supported).is_some();
    let title = build_remote_window_title(&req, "Remote");
    let resolved_mode = resolve_remote_mode(req.mode.as_deref(), has_native_viewer);
    let dst_node_id = req_nid
        .and_then(|s| s.parse::<NodeId>().ok())
        .or_else(|| catalog_asset.as_ref().and_then(|a| a.host_node_id));

    if resolved_mode == "moralink" {
        if !has_native_viewer {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "viewer_not_compiled",
                    "error": "未检测到 moralink-console 原生 GPU 窗口程序，请安装 moralink-console 或使用「Web 流畅串流」"
                })),
            )
                .into_response();
        }

        let port = req
            .port
            .unwrap_or_else(|| resolve_stream_udp_port(catalog_asset.as_ref()));
        let is_phone = catalog_asset
            .as_ref()
            .is_some_and(|a| matches!(a.kind, astmora_control_proto::AssetKind::Phone));

        // Opportunistically ensure Android UID 2000 ShellHostMain is active BEFORE opening UDP :16890
        // so the phone never falls back to the MediaProjection screen-recording confirmation dialog.
        if is_phone {
            let ips = collect_node_candidate_ips(&st, dst_node_id, req_vip).await;
            let cache_key = req
                .asset_id
                .clone()
                .or_else(|| dst_node_id.map(|n| n.to_string()))
                .unwrap_or_default();
            let name_hint = catalog_asset
                .as_ref()
                .map(|a| a.name.clone())
                .or_else(|| req.name.clone());
            boost_android_phone_before_stream(cache_key, ips, name_hint).await;
        }

        let Some(primary) =
            resolve_node_udp_stream_target(&st, tun_enabled, req_vip, dst_node_id, port).await
        else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "stream_unreachable",
                    "error": if is_phone {
                        format!("无法连接手机串流端口 :{port}（已尝试直连与 P2P Ch1 隧道，请确认手机已启动 MoraLink 串流引擎，或改用「Web 流畅串流」）")
                    } else {
                        format!("无法连接目标串流端口 :{port}（已尝试 TUN/局域网直连与 P2P Ch1 加密 UDP 隧道，请确认目标已启动串流引擎或改用「Web 流畅串流」）")
                    }
                })),
            )
                .into_response();
        };

        let st_sec = st.clone();
        let vip_owned = req_vip.map(str::to_string);
        return launch_native_moralink_viewer(
            &req,
            &title,
            port,
            is_phone,
            dst_node_id,
            &st.active_viewers,
            extra_viewers,
            primary,
            move |sec_port| {
                let st_c = st_sec.clone();
                let vip_c = vip_owned.clone();
                async move {
                    resolve_node_udp_stream_target(
                        &st_c,
                        tun_enabled,
                        vip_c.as_deref(),
                        dst_node_id,
                        sec_port,
                    )
                    .await
                    .map(|ep| (ep.target, ep.ch1_tunnel))
                }
            },
        )
        .await;
    }

    // Native system RDP path (TUN direct + automatic fallback to TUN-less encrypted PeerLink Ch2).
    let plan = match prepare_rdp_launch(
        &st.http_client,
        &st.server_url,
        &req,
        fallback_access_key.as_deref(),
    )
    .await
    {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let rdp_port = req.port.unwrap_or(3389);

    // Prefer TUN direct when TCP reaches target cleanly; otherwise seamlessly fall back to
    // encrypted PeerLink Ch2 loopback tunnel (works without TUN and even if firewall blocks TUN!).
    let mut target_pair: Option<(String, Option<crate::console_common::EphemeralTcpTunnel>)> = None;
    if tun_enabled
        && let Some(vip) = req_vip
    {
        let tun_target = format!("{vip}:{rdp_port}");
        let reachable = tokio::time::timeout(
            Duration::from_millis(1600),
            tokio::net::TcpStream::connect(&tun_target),
        )
        .await
        .is_ok_and(|res| res.is_ok());
        if reachable {
            target_pair = Some((tun_target, None));
        } else {
            debug!(%tun_target, "TUN direct TCP probe timed out/refused; trying PeerLink Ch2 loopback tunnel");
        }
    }

    if target_pair.is_none()
        && let Some(nid) = dst_node_id
    {
        match dial_peer_for_loopback_port(&st, nid, rdp_port).await {
            Ok(link) => match spawn_ephemeral_tcp_tunnel(link.clone(), rdp_port).await {
                Ok(tunnel) => {
                    target_pair = Some((tunnel.local_addr().to_string(), Some(tunnel)));
                }
                Err(e) => {
                    link.close().await;
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({
                            "ok": false,
                            "error": format!("启动本地 RDP 映射失败: {e}")
                        })),
                    )
                        .into_response();
                }
            },
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "ok": false,
                        "error": format!("无法建立加密 RDP 隧道到目标端口 {rdp_port}: {e}")
                    })),
                )
                    .into_response();
            }
        }
    }

    let Some((target, tunnel)) = target_pair else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "error": format!("无法连接目标 RDP 端口 {rdp_port}，请确认目标 Windows 已开启「远程桌面」且在线")
            })),
        )
            .into_response();
    };

    execute_rdp_launch(plan, target, &title, tunnel).await
}

/// 3-tier zero-HoL UDP streaming path selection for a joined node:
/// 1) TUN direct (if TUN is active and reachable)
/// 2) Same-LAN direct UDP (0.3ms RTT without TUN/VPN)
/// 3) Encrypted PeerLink Ch1 zero-HoL UDP tunnel (works cross-WAN with NO TUN!)
async fn resolve_node_udp_stream_target(
    st: &LocalConsoleState,
    tun_enabled: bool,
    req_vip: Option<&str>,
    dst_node_id: Option<NodeId>,
    port: u16,
) -> Option<ResolvedUdpStreamTarget> {
    if tun_enabled
        && let Some(vip) = req_vip
        && let Ok(vip_v4) = vip.parse::<Ipv4Addr>()
    {
        let tun_addr = SocketAddr::new(IpAddr::V4(vip_v4), port);
        if probe_udp_stream_reachable(tun_addr, Duration::from_millis(200)).await {
            return Some(ResolvedUdpStreamTarget {
                target: tun_addr.to_string(),
                lan_direct: false,
                transport: "tun_direct",
                path_snap: None,
                ch1_tunnel: None,
            });
        }
    }
    if let Some(nid) = dst_node_id
        && let Some(lan_addr) = resolve_direct_lan_stream_addr(st, nid, port).await
    {
        return Some(ResolvedUdpStreamTarget {
            target: lan_addr.to_string(),
            lan_direct: true,
            transport: "lan_direct",
            path_snap: None,
            ch1_tunnel: None,
        });
    }
    if let Some(nid) = dst_node_id {
        match open_ch1_stream_udp_tunnel(st, nid, port, Some(Duration::from_secs(60))).await {
            Ok(tunnel) => {
                let snap = tunnel.link().path_snapshot();
                let local_addr = tunnel.local_addr();
                return Some(ResolvedUdpStreamTarget {
                    target: local_addr.to_string(),
                    lan_direct: false,
                    transport: "p2p_ch1_udp",
                    path_snap: Some(snap),
                    ch1_tunnel: Some(tunnel),
                });
            }
            Err(err) => {
                debug!(%nid, port, "Ch1 zero-HoL UDP stream tunnel probe failed: {err}");
            }
        }
    }
    None
}

/// Built-in loopback WebSocket ↔ UDP media bridge (`GET /internal/ws/stream`).
async fn internal_ws_stream(
    State(st): State<Arc<LocalConsoleState>>,
    Query(query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> Response {
    internal_ws_stream_with(st.stream_port, st.ws_sessions.clone(), query, ws)
}

async fn dial_peer_for_target(
    st: &LocalConsoleState,
    dst_node_id: NodeId,
    caps: CapabilitySet,
    target_rule: TargetRule,
) -> Result<Arc<PeerLink>, String> {
    let session_id = rand::rngs::OsRng.next_u64();
    let grant = st
        .control
        .request_connect_node(session_id, dst_node_id, None, caps, vec![target_rule])
        .await
        .map_err(|e| e.to_string())?;

    let direct_candidates: Vec<SocketAddr> =
        grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
    let link = st
        .endpoint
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
        .map_err(|e| e.to_string())?;

    Ok(Arc::new(link))
}

async fn dial_peer_for_ch1_stream(
    st: &LocalConsoleState,
    dst_node_id: NodeId,
    stream_port: u16,
) -> Result<Arc<PeerLink>, String> {
    let target_rule =
        TargetRule::local_port(PortProtocol::Udp, stream_port).map_err(|e| e.to_string())?;
    dial_peer_for_target(
        st,
        dst_node_id,
        CapabilitySet::from_iter([Capability::Observe, Capability::PortForward]),
        target_rule,
    )
    .await
}

async fn open_ch1_stream_udp_tunnel(
    st: &LocalConsoleState,
    dst_node_id: NodeId,
    stream_port: u16,
    idle_timeout: Option<Duration>,
) -> Result<LocalCh1UdpTunnel, String> {
    let link = dial_peer_for_ch1_stream(st, dst_node_id, stream_port).await?;
    let tunnel = LocalCh1UdpTunnel::start_loopback(
        link,
        "127.0.0.1:0".parse().unwrap(),
        stream_port,
        idle_timeout,
        true,
    )
    .await
    .map_err(|e| e.to_string())?;

    if probe_udp_stream_reachable(tunnel.local_addr(), Duration::from_millis(800)).await {
        // Allow fast domestic Relay -> Direct hot-upgrade (~10-150ms) to finish before selecting bitrate.
        let _ = tunnel
            .link()
            .wait_for_direct(Duration::from_millis(450))
            .await;
        Ok(tunnel)
    } else {
        tunnel.stop().await;
        Err(format!(
            "remote stream port :{stream_port} did not answer Ping over PeerLink Ch1"
        ))
    }
}

async fn resolve_direct_lan_stream_addr(
    st: &LocalConsoleState,
    dst_node_id: NodeId,
    port: u16,
) -> Option<SocketAddr> {
    let session_id = rand::rngs::OsRng.next_u64();
    let grant = st
        .control
        .request_connect_node(
            session_id,
            dst_node_id,
            None,
            CapabilitySet::from_iter([Capability::Observe]),
            Vec::new(),
        )
        .await
        .ok()?;
    let mut seen = std::collections::HashSet::new();
    for ep in grant.dst_endpoints {
        if let IpAddr::V4(ip) = ep.addr.ip()
            && !ip.is_loopback()
            && !ip.is_unspecified()
            && seen.insert(ip)
        {
            let cand = SocketAddr::new(IpAddr::V4(ip), port);
            if probe_udp_stream_reachable(cand, Duration::from_millis(180)).await {
                return Some(cand);
            }
        }
    }
    None
}

async fn dial_peer_for_loopback_port(
    st: &LocalConsoleState,
    dst_node_id: NodeId,
    remote_port: u16,
) -> Result<Arc<PeerLink>, String> {
    let target_rule =
        TargetRule::local_port(PortProtocol::Tcp, remote_port).map_err(|e| e.to_string())?;
    dial_peer_for_target(
        st,
        dst_node_id,
        CapabilitySet::from_iter([Capability::PortForward]),
        target_rule,
    )
    .await
}

fn peer_ip_cache() -> &'static std::sync::Mutex<HashMap<NodeId, (Instant, Vec<String>)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<NodeId, (Instant, Vec<String>)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

pub(crate) async fn collect_node_candidate_ips(
    st: &LocalConsoleState,
    dst_node_id: Option<NodeId>,
    virtual_ip: Option<&str>,
) -> Vec<String> {
    let mut ips: Vec<String> = Vec::new();
    if let Some(nid) = dst_node_id {
        let cached = {
            let guard = peer_ip_cache().lock().unwrap();
            guard
                .get(&nid)
                .filter(|(ts, _)| ts.elapsed() < Duration::from_secs(60))
                .map(|(_, list)| list.clone())
        };
        if let Some(list) = cached {
            ips.extend(list);
        } else {
            let session_id = rand::rngs::OsRng.next_u64();
            if let Ok(Ok(grant)) = tokio::time::timeout(
                Duration::from_millis(750),
                st.control.request_connect_node(
                    session_id,
                    nid,
                    None,
                    CapabilitySet::from_iter([Capability::Observe]),
                    Vec::new(),
                ),
            )
            .await
            {
                let mut discovered = Vec::new();
                for ep in grant.dst_endpoints {
                    let ip = ep.addr.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        let s = ip.to_string();
                        if !discovered.contains(&s) {
                            discovered.push(s);
                        }
                    }
                }
                if !discovered.is_empty() {
                    peer_ip_cache()
                        .lock()
                        .unwrap()
                        .insert(nid, (Instant::now(), discovered.clone()));
                    ips.extend(discovered);
                }
            }
        }
    }
    if let Some(vip) = virtual_ip.map(str::trim).filter(|s| !s.is_empty())
        && !ips.iter().any(|x| x == vip)
    {
        ips.push(vip.to_string());
    }
    ips
}

pub(crate) async fn boost_android_for_live_node(
    live: Arc<LocalConsoleState>,
    asset_id: String,
) -> AndroidBoostReport {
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
    maybe_boost_android_shell_host_async(asset_id, ips, name_hint, true, Duration::from_millis(2800))
        .await
}

/// Transparently proxies `/api/v1/*` requests from the local loopback console to `astmora-server`.
async fn proxy_control_plane_api(
    State(st): State<Arc<LocalConsoleState>>,
    Path(path): Path<String>,
    req: Request,
) -> Response {
    let norm_path = path.trim_start_matches('/');
    if norm_path == "ops/local-bridge" || norm_path.starts_with("ops/local-bridge/") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "禁止直接访问内部桥接接口" })),
        )
            .into_response();
    }
    // Same self-control invoke protection as `desktop_console.rs`: prevent loopback desktop
    // console from remotely controlling itself into a recursive feedback loop.
    if req.method() == axum::http::Method::POST
        && let Some(aid) = extract_asset_invoke_id(&path)
    {
        let is_self = aid == crate::lan_web::LAN_SELF_SYNTHETIC_ASSET_ID
            || st
                .catalog
                .read()
                .unwrap()
                .iter()
                .any(|a| a.id == aid && a.host_node_id == Some(st.node_id));
        if is_self {
            return self_invoke_forbidden_response();
        }
    }

    let st_boost = st.clone();
    proxy_control_plane_api_with_boost(
        &st.http_client,
        &st.server_url,
        &path,
        req,
        move |asset_id: String| boost_android_for_live_node(st_boost, asset_id),
    )
    .await
}

/// Transparently proxies `/ws/v1/ops/*` WebSocket sessions (e.g. interactive SSH PTY) from the
/// local loopback console to `astmora-server`.
async fn local_ws_ops_proxy(
    State(st): State<Arc<LocalConsoleState>>,
    Path(path): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    local_ws_ops_proxy_to(st.server_url.clone(), path, query, ws)
}

/// Transparently proxies `/ws/v1/assets/{asset_id}/acp` WebSocket sessions to `astmora-server`.
async fn local_ws_asset_acp_proxy(
    State(st): State<Arc<LocalConsoleState>>,
    Path(asset_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    local_ws_asset_acp_proxy_to(st.server_url.clone(), asset_id, query, ws)
}

/// Local node WebSocket stream endpoint (`GET /ws/v1/assets/{asset_id}/stream`).
///
/// 1. Self node -> blocked on loopback (or direct loopback UDP for remote LAN Computer B).
/// 2. Remote mesh peer -> zero-HoL TUN / LAN / PeerLink Ch1 UDP, or PeerLink Ch2 WS bridge.
/// 3. Fallback -> central `astmora-server` `/ws/v1/assets/{asset_id}/stream`.
async fn local_ws_asset_stream(
    State(st): State<Arc<LocalConsoleState>>,
    Path(asset_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    let Some(access_key) = extract_ws_access_token(&query, &headers, None) else {
        return (StatusCode::UNAUTHORIZED, "missing access token").into_response();
    };
    let ws = match ws {
        Ok(w) => w,
        Err(e) => return e.into_response(),
    };
    ws.on_upgrade(move |socket| handle_local_stream_ws(socket, st, asset_id, access_key, query))
}

pub(crate) async fn handle_local_stream_ws(
    client_ws: WebSocket,
    st: Arc<LocalConsoleState>,
    asset_id: String,
    access_key: String,
    query: HashMap<String, String>,
) {
    // Loopback console strictly forbids self-streaming to prevent recursive hall-of-mirrors loops.
    handle_local_stream_ws_with_policy(client_ws, st, asset_id, access_key, query, false).await;
}

pub(crate) async fn handle_local_stream_ws_with_policy(
    mut client_ws: WebSocket,
    st: Arc<LocalConsoleState>,
    asset_id: String,
    access_key: String,
    query: HashMap<String, String>,
    allow_self_stream: bool,
) {
    // Resolve target asset from synced catalog first, falling back to Server REST lookup.
    let asset = {
        let cached = st
            .catalog
            .read()
            .unwrap()
            .iter()
            .find(|a| a.id == asset_id)
            .cloned();
        if cached.is_some() {
            cached
        } else {
            let url = format!("{}/api/v1/assets", st.server_url.trim_end_matches('/'));
            match st
                .http_client
                .get(url)
                .bearer_auth(&access_key)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => resp
                    .json::<Vec<AssetSummary>>()
                    .await
                    .ok()
                    .and_then(|list| list.into_iter().find(|a| a.id == asset_id)),
                _ => None,
            }
        }
    };

    // Resolve target UDP stream port (supports parallel Android VirtualDisplay app windows 16891..16898).
    let effective_udp_port = effective_stream_udp_port(&query, asset.as_ref());

    // Close any local native viewer targeting the EXACT same host:port so Web & native never fight,
    // without closing sibling parallel Android app windows on other ports (16891..16898).
    let kill_port = effective_udp_port.unwrap_or_else(|| {
        asset
            .as_ref()
            .and_then(advertised_stream_udp_port)
            .unwrap_or(DEFAULT_STREAM_UDP_PORT)
    });
    let kill_keys = viewer_keys_for_port(
        Some(&asset_id),
        asset.as_ref().and_then(|a| a.host_node_id),
        asset.as_ref().and_then(|a| a.virtual_ip.as_deref()),
        None,
        kill_port,
    );
    if terminate_previous_viewers(&st.active_viewers, &kill_keys) {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // Path 1: Target is THIS host node -> block if same-host self-loop, or stream directly at
    // 60fps over local loopback UDP when accessed by a remote LAN browser (Computer B)!
    let identity = SelfNodeIdentity {
        node_id: st.node_id,
        virtual_ip: st.virtual_ip.as_deref(),
        primary_asset_id: None,
    };
    if is_self_remote_target(
        &identity,
        Some(&asset_id),
        None,
        asset.as_ref().and_then(|a| a.virtual_ip.as_deref()),
        asset.as_ref().and_then(|a| a.host_node_id),
    ) {
        if !allow_self_stream {
            send_ws_fatal_error(&mut client_ws, SELF_LOOP_WS_ERROR_MSG).await;
            return;
        }
        if let Some(base_port) = st.stream_port {
            let stream_port = query_stream_port_override(&query, base_port);
            let target = build_bridge_target(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), stream_port),
                &query,
                false,
            );
            handle_ws_stream(client_ws, target, st.ws_sessions.clone(), None, None).await;
            return;
        }
        send_ws_fatal_error(
            &mut client_ws,
            "本机 astmora-node 未开启内置实时远控宿主机（--no-stream 或无头模式），可切换轻量点控",
        )
        .await;
        return;
    }

    // Opportunistically ensure Android UID 2000 ShellHostMain is running before opening Web stream
    // so the phone doesn't pop up the MediaProjection screen-recording dialog.
    if let Some(a) = asset.as_ref()
        && matches!(a.kind, astmora_control_proto::AssetKind::Phone)
    {
        let ips = collect_node_candidate_ips(&st, a.host_node_id, a.virtual_ip.as_deref()).await;
        boost_android_phone_before_stream(a.id.clone(), ips, Some(a.name.clone())).await;
    }

    // Path 1.5a (Zero-HoL Direct TUN UDP Fast Path)
    let tun_enabled = st.tun_router.read().unwrap().is_some();
    if tun_enabled
        && let Some(a) = asset.as_ref()
        && let Some(vip) = a
            .virtual_ip
            .as_deref()
            .and_then(|s| s.parse::<Ipv4Addr>().ok())
        && let Some(udp_port) = effective_udp_port
    {
        let udp_addr = SocketAddr::new(IpAddr::V4(vip), udp_port);
        if probe_udp_stream_reachable(udp_addr, Duration::from_millis(200)).await {
            debug!(%udp_addr, "local Web stream using zero-HoL direct TUN UDP ws_bridge");
            let target = build_bridge_target(udp_addr, &query, false);
            handle_ws_stream(client_ws, target, st.ws_sessions.clone(), None, None).await;
            return;
        }
    }

    // Path 1.5b (Zero-HoL Direct LAN UDP Fast Path)
    if let Some(a) = asset.as_ref()
        && let Some(dst_node_id) = a.host_node_id
        && let Some(udp_port) = effective_udp_port
        && let Some(lan_addr) = resolve_direct_lan_stream_addr(&st, dst_node_id, udp_port).await
    {
        debug!(%lan_addr, "local Web stream using zero-HoL direct LAN UDP ws_bridge");
        let target = build_bridge_target(lan_addr, &query, false);
        handle_ws_stream(client_ws, target, st.ws_sessions.clone(), None, None).await;
        return;
    }

    // Path 1.5c (Zero-HoL PeerLink Ch1 Encrypted UDP Fast Path)
    if let Some(dst_node_id) = asset.as_ref().and_then(|a| a.host_node_id)
        && let Some(udp_port) = effective_udp_port
    {
        let _ = client_ws
            .send(AxumWsMsg::Text(
                json!({ "t": "status", "message": "正在建立零队头阻塞 P2P Ch1 加密串流通道…" })
                    .to_string()
                    .into(),
            ))
            .await;
        match open_ch1_stream_udp_tunnel(&st, dst_node_id, udp_port, Some(Duration::from_secs(120)))
            .await
        {
            Ok(tunnel) => {
                let snap = tunnel.link().path_snapshot();
                let local_udp = tunnel.local_addr();
                let path_label = match snap.kind {
                    PeerPathKind::Direct => "P2P 直连",
                    PeerPathKind::Relay => "Relay 中继",
                };
                let _ = client_ws
                    .send(AxumWsMsg::Text(
                        json!({
                            "t": "status",
                            "message": format!("已通过 Ch1 加密 UDP 通道连接（{path_label} · {}ms）…", snap.rtt_ms)
                        })
                        .to_string()
                        .into(),
                    ))
                    .await;
                debug!(%dst_node_id, udp_port, ?snap, "local Web stream using zero-HoL PeerLink Ch1 UDP ws_bridge");
                let mut target = build_bridge_target(local_udp, &query, false);
                if !query.contains_key("bitrate_mbps") {
                    let is_phone = asset
                        .as_ref()
                        .is_some_and(|a| matches!(a.kind, astmora_control_proto::AssetKind::Phone));
                    let (rec_bps, rec_parity) =
                        recommended_stream_params(false, Some(&snap), is_phone);
                    target.bitrate = rec_bps;
                    target.parity = rec_parity;
                }
                target.display_addr = format!("{dst_node_id}:{udp_port} (Ch1 {path_label})");
                target.host_key = format!("node:{dst_node_id}:{udp_port}");
                handle_ws_stream(client_ws, target, st.ws_sessions.clone(), None, None).await;
                tunnel.stop().await;
                return;
            }
            Err(e) => {
                debug!(%dst_node_id, udp_port, "Ch1 UDP tunnel skipped, falling back to Ch2 WS bridge: {e}");
            }
        }
    }

    let _ = client_ws
        .send(AxumWsMsg::Text(
            json!({ "t": "status", "message": "正在建立 MoraLink 加密流媒体通道…" })
                .to_string()
                .into(),
        ))
        .await;

    let bridge_port = resolve_bridge_port(&query, asset.as_ref());
    let upstream_ws_uri = build_internal_stream_uri(bridge_port, &query);

    // Path 2: Direct P2P encrypted PeerLink Ch2 to remote node's `/internal/ws/stream`.
    if let Some(dst_node_id) = asset.as_ref().and_then(|a| a.host_node_id) {
        let _ = client_ws
            .send(AxumWsMsg::Text(
                json!({ "t": "status", "message": "正在 P2P 直连目标节点内置串流引擎…" })
                    .to_string()
                    .into(),
            ))
            .await;
        match dial_peer_for_loopback_port(&st, dst_node_id, bridge_port).await {
            Ok(link) => {
                let hdr = StreamHeader {
                    stream: StreamKind::PortForward {
                        host: "127.0.0.1".into(),
                        proto: PortProtocol::Tcp,
                        port: bridge_port,
                    },
                };
                match link.open_stream(hdr).await {
                    Ok(peer_stream) => {
                        match tokio_tungstenite::client_async(&upstream_ws_uri, peer_stream).await {
                            Ok((upstream_ws, _)) => {
                                debug!(%dst_node_id, bridge_port, "local P2P WS stream bridge live");
                                bridge_ws_streams(client_ws, upstream_ws).await;
                                link.close().await;
                                return;
                            }
                            Err(e) => {
                                link.close().await;
                                send_ws_fatal_error(
                                    &mut client_ws,
                                    &format!(
                                        "目标节点未开启 MoraLink 实时远控引擎 (127.0.0.1:{bridge_port}: {e})，可切换「轻量截屏点控」"
                                    ),
                                )
                                .await;
                                return;
                            }
                        }
                    }
                    Err(e) => {
                        link.close().await;
                        debug!(%dst_node_id, "P2P Ch2 open_stream failed, falling back to Server: {e}");
                    }
                }
            }
            Err(e) => {
                debug!(%dst_node_id, "P2P dial skipped/failed, falling back to Server WS bridge: {e}");
            }
        }
    }

    // Path 3: Fallback to central `astmora-server` WS stream bridge.
    let server_ws_url = build_server_ws_fallback_url(&st.server_url, &asset_id, &access_key, &query);
    match tokio_tungstenite::connect_async_with_config(&server_ws_url, None, true).await {
        Ok((upstream_ws, _)) => {
            bridge_ws_streams(client_ws, upstream_ws).await;
        }
        Err(e) => {
            warn!(%asset_id, "server WS stream fallback failed: {e}");
            send_ws_fatal_error(
                &mut client_ws,
                &format!("无法连接远控串流通道（目标可能离线或为无头节点）: {e}"),
            )
            .await;
        }
    }
}

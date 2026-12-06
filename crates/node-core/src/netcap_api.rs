//! Shared HTTP/WS handlers, `Router` builder, and `TunRouter` `PacketTap` adapter for
//! `astmora-netcap`, reused uniformly across `local_console.rs`, `desktop_console.rs`,
//! `lan_web.rs`, and `mobile-bridge`.

use std::{
    collections::HashMap,
    net::{Ipv4Addr, UdpSocket},
    sync::Arc,
};

use astmora_netcap::{
    CaptureListQuery, NetcapConfigPatch, NetcapError, NetcapManager, ReplayRequestOverride,
};
use astmora_tun::{PacketTap, TunPacketDir};
use axum::{
    Router,
    extract::{
        DefaultBodyLimit, Path, Query, State,
        ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;

use crate::console_common::{constant_time_eq, unauthorized_response};

struct NetcapTunTap(Arc<NetcapManager>);

impl PacketTap for NetcapTunTap {
    fn is_active(&self) -> bool {
        self.0.should_capture_tun()
    }

    fn on_packet(&self, dir: TunPacketDir, pkt: &[u8]) {
        self.0
            .record_tun_packet(dir == TunPacketDir::Egress, pkt);
    }
}

pub fn make_tun_tap(netcap: Arc<NetcapManager>) -> Arc<dyn PacketTap> {
    Arc::new(NetcapTunTap(netcap))
}

pub type NetcapAuthFn = Arc<dyn Fn(&HeaderMap, Option<&str>) -> bool + Send + Sync>;
pub type NetcapProxyAddrFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

#[derive(Clone)]
struct NetcapRouteState {
    netcap: Arc<NetcapManager>,
    auth_fn: NetcapAuthFn,
    can_control: bool,
    proxy_addr_fn: NetcapProxyAddrFn,
}

impl NetcapRouteState {
    fn authorized(&self, headers: &HeaderMap, query_token: Option<&str>) -> bool {
        (self.auth_fn)(headers, query_token)
    }

    fn userspace_proxy_addr(&self) -> Option<String> {
        (self.proxy_addr_fn)()
    }
}

fn forbidden_control_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "ok": false,
            "error": "permission denied: requires Control capability"
        })),
    )
        .into_response()
}

pub fn build_bearer_netcap_router(
    netcap: Arc<NetcapManager>,
    token: String,
    proxy_addr_fn: NetcapProxyAddrFn,
) -> Router {
    let auth_fn: NetcapAuthFn = Arc::new(move |headers, query_token| {
        check_bearer_or_query_token_str(headers, query_token, &token)
    });
    build_netcap_router_with_control(netcap, auth_fn, true, proxy_addr_fn)
}

pub fn build_netcap_router(
    netcap: Arc<NetcapManager>,
    auth_fn: NetcapAuthFn,
    proxy_addr_fn: NetcapProxyAddrFn,
) -> Router {
    build_netcap_router_with_control(netcap, auth_fn, true, proxy_addr_fn)
}

/// Builds a `netcap_api` router authenticated externally via `PeerLink` Noise IK + Ticket +
/// `LocalSovereigntyPolicy` (no local bearer token required; mutating routes gated on `can_control`).
pub fn build_peer_netcap_router(
    netcap: Arc<NetcapManager>,
    can_control: bool,
    proxy_addr_fn: NetcapProxyAddrFn,
) -> Router {
    let auth_fn: NetcapAuthFn = Arc::new(|_, _| true);
    build_netcap_router_with_control(netcap, auth_fn, can_control, proxy_addr_fn)
}

fn build_netcap_router_with_control(
    netcap: Arc<NetcapManager>,
    auth_fn: NetcapAuthFn,
    can_control: bool,
    proxy_addr_fn: NetcapProxyAddrFn,
) -> Router {
    let st = Arc::new(NetcapRouteState {
        netcap,
        auth_fn,
        can_control,
        proxy_addr_fn,
    });
    Router::new()
        .route("/api/local/netcap/status", get(route_status))
        .route("/api/local/netcap/config", post(route_config))
        .route("/api/local/netcap/entries", get(route_entries))
        .route("/api/local/netcap/entries/{id}", get(route_entry_detail))
        .route(
            "/api/local/netcap/replay/{id}",
            post(route_replay).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/api/local/netcap/clear", post(route_clear))
        .route("/api/local/netcap/flows", get(route_flows))
        .route("/api/local/netcap/ca", get(route_ca_download))
        .route("/api/local/netcap/ca/regenerate", post(route_ca_regenerate))
        .route("/api/local/netcap/export/har", get(route_export_har))
        .route("/api/local/netcap/export/pcap", get(route_export_pcap))
        .route("/ws/local/netcap", get(route_ws))
        .with_state(st)
}

/// Serves an authenticated `PeerLink Ch2` stream (`StreamKind::Netcap`) over HTTP/1.1 + WebSocket
/// using the exact same `netcap_api` Axum router.
pub async fn serve_peer_netcap_stream(router: Router, stream: astmora_p2p::PeerStream) {
    let svc = hyper_util::service::TowerToHyperService::new(router);
    if let Err(err) = hyper::server::conn::http1::Builder::new()
        .keep_alive(true)
        .serve_connection(hyper_util::rt::TokioIo::new(stream), svc)
        .with_upgrades()
        .await
    {
        tracing::debug!("peer netcap HTTP/WS stream ended: {err}");
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ClearNetcapBody {
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct EntryDetailQuery {
    #[serde(default)]
    pub redact: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
pub struct FlowsQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub struct CaDownloadQuery {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ExportQuery {
    #[serde(default)]
    pub redact: Option<bool>,
    #[serde(default)]
    pub token: Option<String>,
}

pub fn check_bearer_or_query_token_str(
    headers: &HeaderMap,
    query_token: Option<&str>,
    expected: &str,
) -> bool {
    if let Some(bearer) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && constant_time_eq(bearer.as_bytes(), expected.as_bytes())
    {
        return true;
    }
    if let Some(tok) = query_token.map(str::trim).filter(|s| !s.is_empty()) {
        return constant_time_eq(tok.as_bytes(), expected.as_bytes());
    }
    false
}

/// Enumerates local non-loopback, non-overlay IPv4 addresses for LAN phone proxy setup hints.
pub fn local_lan_ipv4_addrs() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    #[cfg(unix)]
    {
        let mut addrs: *mut libc::ifaddrs = std::ptr::null_mut();
        if unsafe { libc::getifaddrs(&mut addrs) } == 0 && !addrs.is_null() {
            let mut cur = addrs;
            while !cur.is_null() {
                let ifa = unsafe { &*cur };
                if !ifa.ifa_addr.is_null() {
                    let sa_family = unsafe { (*ifa.ifa_addr).sa_family } as i32;
                    if sa_family == libc::AF_INET {
                        let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        if is_useful_lan_ipv4(ip) {
                            let s = ip.to_string();
                            if !out.contains(&s) {
                                out.push(s);
                            }
                        }
                    }
                }
                cur = ifa.ifa_next;
            }
            unsafe { libc::freeifaddrs(addrs) };
        }
    }
    if out.is_empty() {
        for probe in ["223.5.5.5:53", "192.168.1.1:53", "10.0.0.1:53"] {
            if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
                && sock.connect(probe).is_ok()
                && let Ok(std::net::SocketAddr::V4(v4)) = sock.local_addr()
            {
                let ip = *v4.ip();
                if is_useful_lan_ipv4(ip) {
                    let s = ip.to_string();
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
        }
    }
    out
}

fn is_useful_lan_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() || ip.is_multicast() {
        return false;
    }
    let [a, b, _, _] = ip.octets();
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    true
}

async fn route_status(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    handle_status(st.netcap.clone(), st.userspace_proxy_addr()).await
}

async fn route_config(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Json(patch): Json<NetcapConfigPatch>,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    if !st.can_control {
        return forbidden_control_response();
    }
    handle_config(st.netcap.clone(), patch, st.userspace_proxy_addr()).await
}

async fn route_entries(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Query(query): Query<CaptureListQuery>,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    handle_entries(st.netcap.clone(), query)
}

async fn route_entry_detail(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<EntryDetailQuery>,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    handle_entry_detail(st.netcap.clone(), id, q.redact)
}

async fn route_replay(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: Option<Json<ReplayRequestOverride>>,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    if !st.can_control {
        return forbidden_control_response();
    }
    handle_replay(
        st.netcap.clone(),
        id,
        body.map(|b| b.0).unwrap_or_default(),
    )
    .await
}

async fn route_clear(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    body: Option<Json<ClearNetcapBody>>,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    if !st.can_control {
        return forbidden_control_response();
    }
    let scope = body.and_then(|b| b.0.scope);
    handle_clear(st.netcap.clone(), scope)
}

async fn route_flows(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Query(q): Query<FlowsQuery>,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    handle_flows(st.netcap.clone(), q.limit)
}

async fn route_ca_download(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Query(q): Query<CaDownloadQuery>,
) -> Response {
    if !st.authorized(&headers, q.token.as_deref()) {
        return unauthorized_response();
    }
    handle_ca_download(st.netcap.clone(), q.format)
}

async fn route_ca_regenerate(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
) -> Response {
    if !st.authorized(&headers, None) {
        return unauthorized_response();
    }
    if !st.can_control {
        return forbidden_control_response();
    }
    handle_ca_regenerate(st.netcap.clone())
}

async fn route_export_har(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Query(q): Query<ExportQuery>,
) -> Response {
    if !st.authorized(&headers, q.token.as_deref()) {
        return unauthorized_response();
    }
    handle_export_har(st.netcap.clone(), q.redact)
}

async fn route_export_pcap(
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Query(q): Query<ExportQuery>,
) -> Response {
    if !st.authorized(&headers, q.token.as_deref()) {
        return unauthorized_response();
    }
    handle_export_pcap(st.netcap.clone())
}

async fn route_ws(
    ws: WebSocketUpgrade,
    State(st): State<Arc<NetcapRouteState>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let q_tok = q.get("token").map(String::as_str);
    if !st.authorized(&headers, q_tok) {
        return unauthorized_response();
    }
    upgrade_ws(ws, st.netcap.clone(), st.userspace_proxy_addr())
}

pub async fn handle_status(
    netcap: Arc<NetcapManager>,
    userspace_proxy_addr: Option<String>,
) -> Response {
    let lan_ips = local_lan_ipv4_addrs();
    let snap = netcap.status(lan_ips, userspace_proxy_addr).await;
    Json(snap).into_response()
}

pub async fn handle_config(
    netcap: Arc<NetcapManager>,
    patch: NetcapConfigPatch,
    userspace_proxy_addr: Option<String>,
) -> Response {
    let _ = netcap.apply_config_patch(patch).await;
    handle_status(netcap, userspace_proxy_addr).await
}

pub fn handle_entries(netcap: Arc<NetcapManager>, query: CaptureListQuery) -> Response {
    let items = netcap.list_entries(&query);
    let latest_id = items.last().map(|e| e.id).unwrap_or(0);
    Json(json!({
        "ok": true,
        "entries": items,
        "latest_id": latest_id,
    }))
    .into_response()
}

pub fn handle_entry_detail(
    netcap: Arc<NetcapManager>,
    id: u64,
    redact: Option<bool>,
) -> Response {
    match netcap.get_entry(id, redact) {
        Some(entry) => Json(json!({ "ok": true, "entry": entry })).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "entry not found" })),
        )
            .into_response(),
    }
}

pub async fn handle_replay(
    netcap: Arc<NetcapManager>,
    id: u64,
    override_req: ReplayRequestOverride,
) -> Response {
    match netcap.replay_entry(id, override_req).await {
        Ok(entry) => Json(json!({ "ok": true, "entry": entry })).into_response(),
        Err(NetcapError::NotFound(_)) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "entry not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub fn handle_clear(netcap: Arc<NetcapManager>, scope: Option<String>) -> Response {
    let s = scope.unwrap_or_else(|| "all".to_string());
    netcap.clear(&s);
    Json(json!({ "ok": true, "scope": s })).into_response()
}

pub fn handle_flows(netcap: Arc<NetcapManager>, limit: Option<usize>) -> Response {
    let (flows, dns) = netcap.flows_and_dns(limit.unwrap_or(300));
    let stats = netcap.pcap_stats();
    Json(json!({
        "ok": true,
        "flows": flows,
        "dns": dns,
        "pcap_bytes": stats.total_bytes,
        "pcap_packets": stats.packet_count,
    }))
    .into_response()
}

pub fn handle_ca_download(netcap: Arc<NetcapManager>, format: Option<String>) -> Response {
    let info = netcap.ca_info();
    let fmt = format
        .as_deref()
        .unwrap_or("pem")
        .trim()
        .to_ascii_lowercase();
    match fmt.as_str() {
        "der" => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/pkix-cert".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"MoraLink-Capture-CA.der\"".to_string(),
                ),
            ],
            netcap.ca_der(),
        )
            .into_response(),
        "android" | "0" => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/x-pem-file".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}\"", info.android_filename),
                ),
            ],
            netcap.ca_pem().into_bytes(),
        )
            .into_response(),
        _ => (
            StatusCode::OK,
            [
                (
                    header::CONTENT_TYPE,
                    "application/x-x509-ca-cert".to_string(),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"MoraLink-Capture-CA.crt\"".to_string(),
                ),
            ],
            netcap.ca_pem().into_bytes(),
        )
            .into_response(),
    }
}

pub fn handle_ca_regenerate(netcap: Arc<NetcapManager>) -> Response {
    match netcap.regenerate_ca() {
        Ok(ca) => Json(json!({ "ok": true, "ca": ca })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

pub fn handle_export_har(netcap: Arc<NetcapManager>, redact: Option<bool>) -> Response {
    let har = netcap.export_har(redact);
    let body = serde_json::to_vec_pretty(&har).unwrap_or_else(|_| b"{}".to_vec());
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"moralink-capture.har\"",
            ),
        ],
        body,
    )
        .into_response()
}

pub fn handle_export_pcap(netcap: Arc<NetcapManager>) -> Response {
    let bytes = netcap.export_pcap();
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/vnd.tcpdump.pcap"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"moralink-capture.pcap\"",
            ),
        ],
        bytes,
    )
        .into_response()
}

pub fn upgrade_ws(
    ws: WebSocketUpgrade,
    netcap: Arc<NetcapManager>,
    userspace_proxy_addr: Option<String>,
) -> Response {
    ws.on_upgrade(move |socket| serve_ws_socket(socket, netcap, userspace_proxy_addr))
}

async fn serve_ws_socket(
    socket: WebSocket,
    netcap: Arc<NetcapManager>,
    userspace_proxy_addr: Option<String>,
) {
    let mut rx = netcap.subscribe();
    let (mut sink, mut stream) = socket.split();

    let lan_ips = local_lan_ipv4_addrs();
    let snap = netcap.status(lan_ips, userspace_proxy_addr).await;
    let init_msg = json!({
        "type": "init",
        "status": snap,
    });
    if sink
        .send(AxumWsMsg::Text(init_msg.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    loop {
        tokio::select! {
            ev = rx.recv() => {
                match ev {
                    Ok(event) => {
                        if let Ok(txt) = serde_json::to_string(&event)
                            && sink.send(AxumWsMsg::Text(txt.into())).await.is_err()
                        {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        let lag = json!({ "type": "lagged", "skipped": skipped });
                        if sink.send(AxumWsMsg::Text(lag.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            inbound = stream.next() => {
                match inbound {
                    Some(Ok(AxumWsMsg::Ping(p))) => {
                        if sink.send(AxumWsMsg::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn netcap_router_enforces_auth_and_serves_status_config_ca_and_exports() {
        let mgr = NetcapManager::new(None).unwrap();
        let router = build_bearer_netcap_router(
            mgr.clone(),
            "secret_tok_123".to_string(),
            Arc::new(|| Some("127.0.0.1:10808".to_string())),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");

        let unauth = client
            .get(format!("{base}/api/local/netcap/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        let st: serde_json::Value = client
            .get(format!("{base}/api/local/netcap/status"))
            .bearer_auth("secret_tok_123")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st["ok"], true);
        assert_eq!(st["config"]["enabled"], false);
        assert_eq!(st["userspace_proxy_addr"], "127.0.0.1:10808");

        let patched: serde_json::Value = client
            .post(format!("{base}/api/local/netcap/config"))
            .bearer_auth("secret_tok_123")
            .json(&json!({ "enabled": true, "proxy_listen": "127.0.0.1:0" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(patched["config"]["enabled"], true);
        assert!(patched["proxy_bound_addr"].as_str().is_some());

        let ca_pem = client
            .get(format!("{base}/api/local/netcap/ca?format=pem&token=secret_tok_123"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(ca_pem.contains("BEGIN CERTIFICATE"));

        let pcap_bytes = client
            .get(format!("{base}/api/local/netcap/export/pcap?token=secret_tok_123"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(&pcap_bytes[0..4], &0xa1b2c3d4u32.to_le_bytes());

        mgr.shutdown().await;
        srv.abort();
    }
}

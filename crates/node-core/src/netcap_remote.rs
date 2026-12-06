//! Cross-device collaborative packet capture proxy over `PeerLink Ch2` (`StreamKind::Netcap`).
//!
//! Proxies local console HTTP requests (`/api/local/netcap/remote/{asset_id}/{*subpath}`) and
//! real-time WebSocket streams (`/ws/local/netcap/remote/{asset_id}`) over cached encrypted
//! `PeerLink` sessions without ever forwarding to remote loopback console ports or leaking local
//! bearer tokens.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use astmora_control_proto::AssetSummary;
use astmora_identity::{Capability, CapabilitySet, NodeId, NodeKeypair};
use astmora_p2p::{ConnectConfig, PeerLink, PeerLinkEndpoint, PeerStream, StreamHeader, StreamKind};
use axum::{
    Router,
    body::Body,
    extract::{
        DefaultBodyLimit, Path, Query, Request, State,
        ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Json, Response},
    routing::{any, get},
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper_util::rt::TokioIo;
use rand::RngCore;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tracing::{debug, warn};

use crate::client::ControlClient;
use crate::console_common::unauthorized_response;
use crate::netcap_api::{NetcapAuthFn, check_bearer_or_query_token_str};

const MAX_REMOTE_BODY_BYTES: usize = 16 * 1024 * 1024;
const POOL_IDLE_TTL: Duration = Duration::from_secs(180);
const PEER_IDLE_TIMEOUT: Duration = Duration::from_secs(600);
const DIAL_TIMEOUT: Duration = Duration::from_secs(20);

pub type NetcapRemoteDialFn = Arc<
    dyn Fn(
            String,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = Result<Arc<PeerLink>, String>> + Send>>
        + Send
        + Sync,
>;

struct CachedPeerLink {
    link: Arc<PeerLink>,
    last_used: Instant,
}

/// Caches warm `PeerLink` sessions per target `asset_id` so interactive browsing, detail fetches,
/// and WebSocket live sync reuse the same encrypted P2P/Relay tunnel instead of re-handshaking.
pub struct RemoteNetcapPool {
    links: tokio::sync::Mutex<HashMap<String, CachedPeerLink>>,
    dial_locks: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Default for RemoteNetcapPool {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteNetcapPool {
    pub fn new() -> Self {
        Self {
            links: tokio::sync::Mutex::new(HashMap::new()),
            dial_locks: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    async fn per_key_dial_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.dial_locks.lock().await;
        if let Some(lock) = guard.get(key) {
            return lock.clone();
        }
        // Bound lock map size if many transient invalid keys were probed.
        if guard.len() > 256 {
            guard.retain(|_, v| Arc::strong_count(v) > 1);
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        guard.insert(key.to_string(), lock.clone());
        lock
    }

    pub async fn invalidate(&self, asset_id: &str) {
        let mut links = self.links.lock().await;
        links.remove(asset_id);
    }

    pub async fn open_stream(
        &self,
        asset_id: &str,
        access_key: Option<String>,
        dial: &NetcapRemoteDialFn,
    ) -> Result<PeerStream, String> {
        let cached = {
            let mut links = self.links.lock().await;
            links.retain(|_, v| v.last_used.elapsed() <= POOL_IDLE_TTL && !v.link.is_closed());
            links.get(asset_id).map(|v| v.link.clone())
        };
        if let Some(link) = cached {
            if let Ok(stream) = link
                .open_stream(StreamHeader {
                    stream: StreamKind::Netcap,
                })
                .await
            {
                let mut links = self.links.lock().await;
                if let Some(entry) = links.get_mut(asset_id)
                    && Arc::ptr_eq(&entry.link, &link)
                {
                    entry.last_used = Instant::now();
                }
                return Ok(stream);
            }
            let mut links = self.links.lock().await;
            if let Some(entry) = links.get(asset_id)
                && Arc::ptr_eq(&entry.link, &link)
            {
                links.remove(asset_id);
            }
        }

        let key_lock = self.per_key_dial_lock(asset_id).await;
        let _dial_guard = key_lock.lock().await;

        // Re-check in case a concurrent caller already dialed while we waited.
        let raced = {
            let links = self.links.lock().await;
            links
                .get(asset_id)
                .filter(|v| !v.link.is_closed())
                .map(|v| v.link.clone())
        };
        if let Some(link) = raced {
            if let Ok(stream) = link
                .open_stream(StreamHeader {
                    stream: StreamKind::Netcap,
                })
                .await
            {
                let mut links = self.links.lock().await;
                if let Some(entry) = links.get_mut(asset_id)
                    && Arc::ptr_eq(&entry.link, &link)
                {
                    entry.last_used = Instant::now();
                }
                return Ok(stream);
            }
            self.links.lock().await.remove(asset_id);
        }

        let fresh = tokio::time::timeout(DIAL_TIMEOUT, dial(asset_id.to_string(), access_key))
            .await
            .map_err(|_| format!("连接远端抓包节点 {asset_id} 超时"))??;
        let stream = fresh
            .open_stream(StreamHeader {
                stream: StreamKind::Netcap,
            })
            .await
            .map_err(|e| format!("打开 PeerLink Netcap 流失败: {e}"))?;

        self.links.lock().await.insert(
            asset_id.to_string(),
            CachedPeerLink {
                link: fresh,
                last_used: Instant::now(),
            },
        );
        Ok(stream)
    }
}

#[derive(Clone)]
struct RemoteNetcapState {
    pool: Arc<RemoteNetcapPool>,
    auth_fn: NetcapAuthFn,
    dial: NetcapRemoteDialFn,
}

impl RemoteNetcapState {
    fn authorized(&self, headers: &HeaderMap, query_token: Option<&str>) -> bool {
        (self.auth_fn)(headers, query_token)
    }
}

pub fn build_bearer_remote_netcap_router(
    pool: Arc<RemoteNetcapPool>,
    token: String,
    dial: NetcapRemoteDialFn,
) -> Router {
    let auth_fn: NetcapAuthFn = Arc::new(move |headers, query_token| {
        check_bearer_or_query_token_str(headers, query_token, &token)
    });
    build_remote_netcap_router(pool, auth_fn, dial)
}

pub fn build_remote_netcap_router(
    pool: Arc<RemoteNetcapPool>,
    auth_fn: NetcapAuthFn,
    dial: NetcapRemoteDialFn,
) -> Router {
    let st = Arc::new(RemoteNetcapState {
        pool,
        auth_fn,
        dial,
    });
    Router::new()
        .route(
            "/api/local/netcap/remote/{asset_id}/{*subpath}",
            any(route_remote_http).layer(DefaultBodyLimit::max(MAX_REMOTE_BODY_BYTES)),
        )
        .route("/ws/local/netcap/remote/{asset_id}", get(route_remote_ws))
        .with_state(st)
}

/// Dials a live peer `NodeRuntime` over `PeerLink` for collaborative netcap (`Observe + Control`).
pub async fn dial_live_node_for_netcap(
    control: &Arc<ControlClient>,
    endpoint: &Arc<PeerLinkEndpoint>,
    keys: &Arc<NodeKeypair>,
    self_node_id: NodeId,
    catalog: &[AssetSummary],
    asset_id: &str,
) -> Result<Arc<PeerLink>, String> {
    let target = asset_id.trim();
    if target.is_empty() {
        return Err("目标设备 ID 不能为空".into());
    }

    let matched = catalog.iter().find(|a| {
        a.id == target
            || target
                .parse::<NodeId>()
                .ok()
                .is_some_and(|nid| a.host_node_id == Some(nid))
    });
    let dst_node_id = if let Some(asset) = matched {
        asset.host_node_id.ok_or_else(|| {
            format!(
                "资产 {} 不是可抓包的在线节点（无 host_node_id）",
                asset.name
            )
        })?
    } else {
        target
            .parse::<NodeId>()
            .map_err(|_| format!("未找到可协同抓包的目标节点: {target}"))?
    };

    if dst_node_id == self_node_id {
        return Err("目标即本机节点，请直接选择「本机」抓包".into());
    }

    let session_id = rand::rngs::OsRng.next_u64();
    let grant = control
        .request_connect_node(
            session_id,
            dst_node_id,
            None,
            CapabilitySet::from_iter([Capability::Observe, Capability::Control]),
            Vec::new(),
        )
        .await
        .map_err(|e| format!("向控制面申请连接远端节点失败: {e}"))?;

    let direct_candidates = grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
    let link = endpoint
        .connect(ConnectConfig {
            session_id: grant.session_id,
            local_keys: keys.clone(),
            remote_node_id: grant.dst_node_id,
            remote_ed25519_pub: grant.dst_ed25519_pub,
            remote_x25519_pub: grant.dst_x25519_pub,
            direct_candidates,
            relay_addr: grant.relay_addrs.first().copied(),
            signed_ticket: grant.ticket,
            signed_relay_ticket: Some(grant.relay_ticket),
            is_ai_automation: false,
            idle_timeout: Some(PEER_IDLE_TIMEOUT),
        })
        .await
        .map_err(|e| format!("建立 PeerLink 加密隧道失败: {e}"))?;

    Ok(Arc::new(link))
}

fn validate_asset_id_param(asset_id: &str) -> Result<String, &'static str> {
    let trimmed = asset_id.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("invalid asset_id");
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("invalid asset_id characters");
    }
    Ok(trimmed.to_string())
}

fn validate_netcap_subpath(subpath: &str) -> Result<String, &'static str> {
    let trimmed = subpath.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.ends_with('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('%')
    {
        return Err("invalid remote netcap subpath");
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    let allowed = match parts.as_slice() {
        ["status"]
        | ["config"]
        | ["entries"]
        | ["clear"]
        | ["flows"]
        | ["ca"]
        | ["ca", "regenerate"]
        | ["export", "har"]
        | ["export", "pcap"] => true,
        ["entries", id] | ["replay", id] => {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
        }
        _ => false,
    };
    if !allowed {
        return Err("unsupported remote netcap endpoint");
    }
    Ok(trimmed.to_string())
}

fn query_param(raw_query: Option<&str>, key: &str) -> Option<String> {
    let q = raw_query?;
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k.eq_ignore_ascii_case(key) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn sanitize_remote_query(raw_query: Option<&str>) -> String {
    let Some(q) = raw_query else {
        return String::new();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| {
            if pair.is_empty() {
                return false;
            }
            let k = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
            !k.eq_ignore_ascii_case("token") && !k.eq_ignore_ascii_case("access_key")
        })
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

fn extract_remote_access_key(headers: &HeaderMap, query_val: Option<&str>) -> Option<String> {
    headers
        .get("x-moralink-access-key")
        .or_else(|| headers.get("x-control-key"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            query_val
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
}

fn bad_gateway(msg: impl Into<String>) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({ "ok": false, "error": msg.into() })),
    )
        .into_response()
}

fn bad_request(msg: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "ok": false, "error": msg.into() })),
    )
        .into_response()
}

async fn send_http_over_peer_stream(
    stream: PeerStream,
    method: axum::http::Method,
    target_uri: &str,
    content_type: Option<&HeaderValue>,
    body_bytes: Bytes,
) -> Result<hyper::Response<hyper::body::Incoming>, String> {
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| format!("HTTP/1 handshake failed: {e}"))?;
    tokio::spawn(async move {
        if let Err(err) = conn.await {
            debug!("remote netcap client conn closed: {err}");
        }
    });

    let mut builder = hyper::Request::builder()
        .method(method)
        .uri(target_uri)
        .header(header::HOST, "netcap.local")
        .header(header::CONNECTION, "close");
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    let req = builder
        .body(Full::new(body_bytes))
        .map_err(|e| format!("build upstream request failed: {e}"))?;

    sender
        .send_request(req)
        .await
        .map_err(|e| format!("send upstream request failed: {e}"))
}

async fn route_remote_http(
    State(st): State<Arc<RemoteNetcapState>>,
    Path((asset_id, subpath)): Path<(String, String)>,
    req: Request,
) -> Response {
    let (parts, body) = req.into_parts();
    let raw_query = parts.uri.query();
    let q_token = query_param(raw_query, "token");
    if !st.authorized(&parts.headers, q_token.as_deref()) {
        return unauthorized_response();
    }

    let clean_asset_id = match validate_asset_id_param(&asset_id) {
        Ok(id) => id,
        Err(msg) => return bad_request(msg),
    };
    let clean_subpath = match validate_netcap_subpath(&subpath) {
        Ok(p) => p,
        Err(msg) => return bad_request(msg),
    };
    let clean_query = sanitize_remote_query(raw_query);
    let upstream_uri = format!("/api/local/netcap/{clean_subpath}{clean_query}");

    let q_ak = query_param(raw_query, "access_key");
    let access_key = extract_remote_access_key(&parts.headers, q_ak.as_deref());
    let content_type = parts.headers.get(header::CONTENT_TYPE).cloned();
    let method = parts.method;

    let body_bytes = match axum::body::to_bytes(body, MAX_REMOTE_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => return bad_request(format!("request body too large or unreadable: {e}")),
    };

    let mut attempt = 0u8;
    let up_resp = loop {
        attempt += 1;
        let stream = match st
            .pool
            .open_stream(&clean_asset_id, access_key.clone(), &st.dial)
            .await
        {
            Ok(s) => s,
            Err(err) => return bad_gateway(err),
        };
        match send_http_over_peer_stream(
            stream,
            method.clone(),
            &upstream_uri,
            content_type.as_ref(),
            body_bytes.clone(),
        )
        .await
        {
            Ok(resp) => break resp,
            Err(err) if attempt == 1 => {
                debug!(asset_id = %clean_asset_id, "remote netcap first attempt failed ({err}), redialing once");
                st.pool.invalidate(&clean_asset_id).await;
            }
            Err(err) => return bad_gateway(err),
        }
    };

    let status = up_resp.status();
    let up_headers = up_resp.headers().clone();
    let mut out_resp = Response::builder().status(status);
    for hdr_name in [
        header::CONTENT_TYPE,
        header::CONTENT_DISPOSITION,
        header::CACHE_CONTROL,
        header::CONTENT_LENGTH,
    ] {
        if let Some(val) = up_headers.get(&hdr_name) {
            out_resp = out_resp.header(hdr_name, val.clone());
        }
    }
    match out_resp.body(Body::new(up_resp.into_body())) {
        Ok(r) => r,
        Err(e) => bad_gateway(format!("failed to build proxy response: {e}")),
    }
}

async fn send_ws_remote_error(ws: &mut WebSocket, message: &str) {
    let _ = ws
        .send(AxumWsMsg::Text(
            json!({ "type": "remote_error", "error": message })
                .to_string()
                .into(),
        ))
        .await;
    let _ = ws.close().await;
}

async fn route_remote_ws(
    ws: WebSocketUpgrade,
    State(st): State<Arc<RemoteNetcapState>>,
    Path(asset_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let q_tok = query.get("token").map(String::as_str);
    if !st.authorized(&headers, q_tok) {
        return unauthorized_response();
    }
    let clean_asset_id = match validate_asset_id_param(&asset_id) {
        Ok(id) => id,
        Err(msg) => return bad_request(msg),
    };
    let access_key = extract_remote_access_key(
        &headers,
        query.get("access_key").map(String::as_str),
    );

    ws.on_upgrade(move |mut client_ws| async move {
        let mut attempt = 0u8;
        let upstream_ws = loop {
            attempt += 1;
            let peer_stream = match st
                .pool
                .open_stream(&clean_asset_id, access_key.clone(), &st.dial)
                .await
            {
                Ok(s) => s,
                Err(err) => {
                    send_ws_remote_error(&mut client_ws, &err).await;
                    return;
                }
            };
            match tokio_tungstenite::client_async("ws://netcap.local/ws/local/netcap", peer_stream)
                .await
            {
                Ok((ws_stream, _)) => break ws_stream,
                Err(err) if attempt == 1 => {
                    debug!(
                        asset_id = %clean_asset_id,
                        "remote netcap WS handshake failed ({err}), redialing once"
                    );
                    st.pool.invalidate(&clean_asset_id).await;
                }
                Err(err) => {
                    warn!(asset_id = %clean_asset_id, "remote netcap WS handshake failed: {err}");
                    send_ws_remote_error(
                        &mut client_ws,
                        &format!(
                            "远程抓包实时通道握手失败（请确认对方 MoraLink 节点已升级至支持协同抓包的版本）: {err}"
                        ),
                    )
                    .await;
                    return;
                }
            }
        };

        bridge_netcap_ws(client_ws, upstream_ws).await;
    })
}

async fn bridge_netcap_ws<S>(
    client_ws: WebSocket,
    upstream_ws: tokio_tungstenite::WebSocketStream<S>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut c_tx, mut c_rx) = client_ws.split();
    let (mut u_tx, mut u_rx) = upstream_ws.split();
    let mut keepalive = tokio::time::interval(Duration::from_secs(25));
    keepalive.tick().await;

    loop {
        tokio::select! {
            up = u_rx.next() => {
                match up {
                    Some(Ok(TungMsg::Text(t))) => {
                        if c_tx.send(AxumWsMsg::Text(t.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Binary(b))) => {
                        if c_tx.send(AxumWsMsg::Binary(b.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(TungMsg::Ping(p))) => {
                        let _ = u_tx.send(TungMsg::Pong(p)).await;
                    }
                    Some(Ok(TungMsg::Pong(_))) => {}
                    Some(Ok(TungMsg::Close(_))) | None => {
                        let _ = c_tx.send(AxumWsMsg::Close(None)).await;
                        break;
                    }
                    Some(Ok(_)) | Some(Err(_)) => break,
                }
            }
            cli = c_rx.next() => {
                match cli {
                    Some(Ok(AxumWsMsg::Text(t))) => {
                        if u_tx.send(TungMsg::Text(t.to_string())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Binary(b))) => {
                        if u_tx.send(TungMsg::Binary(b.to_vec())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(AxumWsMsg::Ping(p))) => {
                        let _ = u_tx.send(TungMsg::Ping(p.to_vec())).await;
                    }
                    Some(Ok(AxumWsMsg::Pong(_))) => {}
                    Some(Ok(AxumWsMsg::Close(_))) | None => {
                        let _ = u_tx.send(TungMsg::Close(None)).await;
                        break;
                    }
                    Some(Err(_)) => break,
                }
            }
            _ = keepalive.tick() => {
                if u_tx.send(TungMsg::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
        }
    }
}

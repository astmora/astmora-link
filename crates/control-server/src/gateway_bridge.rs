//! Bridges `astmora-gateway` directly onto `ControlHub`:
//! - Persists routes, encrypted SSL keys, and encrypted Spaceship DNS credentials in `ControlStore`
//! - Authenticates management APIs & the MoraLink Gateway login portal via `ControlEngine`
//! - Dials `peerlink` gateway upstreams directly over encrypted `PeerLink Ch2 (PortForward)` streams

use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock},
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use astmora_control_proto::{LoginRequest, Platform, ServerToClient};
use astmora_gateway::{
    BoxedGatewayIo, DiscoveredPort, GatewayBackend, GatewayCert, GatewayDnsProvider, GatewayError,
    GatewayFuture, GatewayRoute, RouteAuthConfig,
    models::{parse_lsof_listening_ports, parse_ss_listening_ports, parse_windows_netstat_ports},
};
use astmora_identity::{NodeId, PortProtocol};
use astmora_p2p::{ConnectConfig, PeerLink, PeerStream, StreamHeader, StreamKind};
use bytes::Bytes;
use http_body_util::Empty;
use hyper_util::rt::TokioIo;
use rand::RngCore;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tracing::warn;

/// Holds the underlying pooled `PeerLink` alive for the full lifetime of its opened `PeerStream`.
struct PooledPeerStream {
    _link: Arc<PeerLink>,
    stream: PeerStream,
}

impl AsyncRead for PooledPeerStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for PooledPeerStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GatewayPoolKey {
    owner_id: String,
    dst_node_id: NodeId,
    target_host: String,
    target_port: u16,
}

struct PooledGatewayLink {
    link: Arc<PeerLink>,
    relay_exp_ts: i64,
}

#[derive(Default)]
struct GatewayLinkSlot {
    current: StdRwLock<Option<Arc<PooledGatewayLink>>>,
    connect_lock: tokio::sync::Mutex<()>,
}

/// Persistent singleflight pool of encrypted `PeerLink` sessions for Gateway `peerlink` upstreams.
///
/// Reuses one warm KCP+yamux `PeerLink` per `(owner, target_node, target_host, target_port)` so
/// concurrent browser/API requests multiplex over `open_stream()` with 0ms handshake overhead
/// and preserve per-link Direct/Relay path health & failover backoff state.
#[derive(Default)]
pub struct GatewayPeerLinkPool {
    slots: StdMutex<HashMap<GatewayPoolKey, Arc<GatewayLinkSlot>>>,
}

impl GatewayPeerLinkPool {
    fn normalize_host(host: &str) -> String {
        let trimmed = host.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("127.0.0.1")
            || trimmed.eq_ignore_ascii_case("localhost")
            || trimmed == "::1"
        {
            "127.0.0.1".to_owned()
        } else {
            trimmed.to_ascii_lowercase()
        }
    }

    fn slot(&self, key: GatewayPoolKey) -> Arc<GatewayLinkSlot> {
        let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(key)
            .or_insert_with(|| Arc::new(GatewayLinkSlot::default()))
            .clone()
    }

    /// Evicts and closes all cached gateway `PeerLink` sessions targeting `node_id`
    /// (called on node disconnect or reconnect).
    pub fn evict_node(&self, node_id: &NodeId) {
        let slots: Vec<Arc<GatewayLinkSlot>> = {
            let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<GatewayPoolKey> = map
                .keys()
                .filter(|k| k.dst_node_id == *node_id)
                .cloned()
                .collect();
            keys.into_iter().filter_map(|k| map.remove(&k)).collect()
        };
        for slot in slots {
            if let Some(old) = slot.current.write().unwrap().take() {
                tokio::spawn(async move {
                    old.link.close().await;
                });
            }
        }
    }

    /// Evicts and closes every cached gateway `PeerLink` session (called on cluster step-down
    /// or key/node revocation broadcasts).
    pub fn clear_all(&self) {
        let slots: Vec<Arc<GatewayLinkSlot>> = {
            let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, v)| v).collect()
        };
        for slot in slots {
            if let Some(old) = slot.current.write().unwrap().take() {
                tokio::spawn(async move {
                    old.link.close().await;
                });
            }
        }
    }
}

use crate::{
    cluster::CLUSTER_TOKEN_HEADER,
    error::ServerError,
    http::ControlHub,
    store::{GatewayCertRecord, GatewayDnsProviderRecord, GatewayRouteRecord},
};

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn map_server_err(err: ServerError) -> GatewayError {
    match err {
        ServerError::InvalidCredentials
        | ServerError::InvalidAccessKey
        | ServerError::WrongAccessKeyKind { .. } => GatewayError::Unauthorized(err.to_string()),
        ServerError::AccountDisabled
        | ServerError::AccessDenied { .. }
        | ServerError::NodeDisabled(_)
        | ServerError::AssetDisabled(_) => GatewayError::Forbidden(err.to_string()),
        ServerError::NodeNotFound(_)
        | ServerError::AssetNotFound(_)
        | ServerError::GroupNotFound(_)
        | ServerError::AccessKeyNotFound(_) => GatewayError::NotFound(err.to_string()),
        ServerError::InvalidInput(msg) => GatewayError::Validation(msg),
        other => GatewayError::Internal(other.to_string()),
    }
}

fn route_from_record(r: GatewayRouteRecord) -> GatewayRoute {
    GatewayRoute {
        id: r.id,
        owner_id: r.owner_id,
        name: r.name,
        domains: serde_json::from_str(&r.domains_json).unwrap_or_default(),
        path_prefix: r.path_prefix,
        strip_prefix: r.strip_prefix,
        upstream_kind: r.upstream_kind,
        upstream_scheme: r.upstream_scheme,
        upstream_host: r.upstream_host,
        upstream_port: r.upstream_port,
        upstream_node_id: r.upstream_node_id,
        upstream_tls_insecure: r.upstream_tls_insecure,
        cert_id: r.cert_id,
        force_https: r.force_https,
        websocket_enabled: r.websocket_enabled,
        preserve_host: r.preserve_host,
        custom_headers: serde_json::from_str(&r.custom_headers_json).unwrap_or_default(),
        auth_mode: r.auth_mode,
        auth_config: serde_json::from_str::<RouteAuthConfig>(&r.auth_config_json)
            .unwrap_or_default(),
        enabled: r.enabled,
        created_at: r.created_at,
        updated_at: r.updated_at,
    }
}

fn route_to_record(r: &GatewayRoute) -> GatewayRouteRecord {
    GatewayRouteRecord {
        id: r.id.clone(),
        owner_id: r.owner_id.clone(),
        name: r.name.clone(),
        domains_json: serde_json::to_string(&r.domains).unwrap_or_else(|_| "[]".to_owned()),
        path_prefix: r.path_prefix.clone(),
        strip_prefix: r.strip_prefix,
        upstream_kind: r.upstream_kind.clone(),
        upstream_scheme: r.upstream_scheme.clone(),
        upstream_host: r.upstream_host.clone(),
        upstream_port: r.upstream_port,
        upstream_node_id: r.upstream_node_id.clone(),
        upstream_tls_insecure: r.upstream_tls_insecure,
        cert_id: r.cert_id.clone(),
        force_https: r.force_https,
        websocket_enabled: r.websocket_enabled,
        preserve_host: r.preserve_host,
        custom_headers_json: serde_json::to_string(&r.custom_headers)
            .unwrap_or_else(|_| "{}".to_owned()),
        auth_mode: r.auth_mode.clone(),
        auth_config_json: serde_json::to_string(&r.auth_config)
            .unwrap_or_else(|_| "{}".to_owned()),
        enabled: r.enabled,
        created_at: r.created_at,
        updated_at: r.updated_at,
    }
}

fn cert_from_record(c: GatewayCertRecord) -> GatewayCert {
    GatewayCert {
        id: c.id,
        owner_id: c.owner_id,
        name: c.name,
        domains: serde_json::from_str(&c.domains_json).unwrap_or_default(),
        source: c.source,
        dns_provider_id: c.dns_provider_id,
        acme_email: c.acme_email,
        acme_staging: c.acme_staging,
        cert_pem: c.cert_pem,
        key_pem_enc: c.key_pem_enc,
        not_before: c.not_before,
        not_after: c.not_after,
        issuer: c.issuer,
        auto_renew: c.auto_renew,
        last_error: c.last_error,
        created_at: c.created_at,
        updated_at: c.updated_at,
    }
}

fn cert_to_record(c: &GatewayCert) -> GatewayCertRecord {
    GatewayCertRecord {
        id: c.id.clone(),
        owner_id: c.owner_id.clone(),
        name: c.name.clone(),
        domains_json: serde_json::to_string(&c.domains).unwrap_or_else(|_| "[]".to_owned()),
        source: c.source.clone(),
        dns_provider_id: c.dns_provider_id.clone(),
        acme_email: c.acme_email.clone(),
        acme_staging: c.acme_staging,
        cert_pem: c.cert_pem.clone(),
        key_pem_enc: c.key_pem_enc.clone(),
        not_before: c.not_before,
        not_after: c.not_after,
        issuer: c.issuer.clone(),
        auto_renew: c.auto_renew,
        last_error: c.last_error.clone(),
        created_at: c.created_at,
        updated_at: c.updated_at,
    }
}

fn dns_from_record(p: GatewayDnsProviderRecord) -> GatewayDnsProvider {
    GatewayDnsProvider {
        id: p.id,
        owner_id: p.owner_id,
        name: p.name,
        provider: p.provider,
        api_base_url: p.api_base_url,
        credentials_enc: p.credentials_enc,
        created_at: p.created_at,
        updated_at: p.updated_at,
    }
}

fn dns_to_record(p: &GatewayDnsProvider) -> GatewayDnsProviderRecord {
    GatewayDnsProviderRecord {
        id: p.id.clone(),
        owner_id: p.owner_id.clone(),
        name: p.name.clone(),
        provider: p.provider.clone(),
        api_base_url: p.api_base_url.clone(),
        credentials_enc: p.credentials_enc.clone(),
        created_at: p.created_at,
        updated_at: p.updated_at,
    }
}

impl GatewayBackend for ControlHub {
    fn master_secret_bytes(&self) -> Vec<u8> {
        self.server_keypair().ed25519_secret_bytes().to_vec()
    }

    fn is_cluster_active(&self) -> bool {
        self.cluster().is_active()
    }

    fn active_peer_http_url(&self) -> Option<String> {
        if self.cluster().is_active() {
            None
        } else {
            self.cluster().active_server_url()
        }
    }

    fn resolve_account_id<'a>(&'a self, raw_key: &'a str) -> GatewayFuture<'a, String> {
        Box::pin(async move {
            let now = unix_now_secs();
            let eng = self.engine();
            let (account, _key) = eng
                .authorize_console_ops_account(raw_key, now)
                .map_err(map_server_err)?;
            Ok(account.id)
        })
    }

    fn login_for_gateway<'a>(
        &'a self,
        username: &'a str,
        password: &'a str,
    ) -> GatewayFuture<'a, String> {
        Box::pin(async move {
            let now = unix_now_secs();
            let eng = self.engine();
            let req = LoginRequest {
                username: username.to_owned(),
                password: password.to_owned(),
                label: "gateway-auth".to_owned(),
            };
            let res = eng
                .login_with_password(&req, now)
                .map_err(map_server_err)?;
            Ok(res.access_key)
        })
    }

    fn dial_peerlink_tcp<'a>(
        &'a self,
        owner_id: &'a str,
        node_id: &'a str,
        target_host: &'a str,
        target_port: u16,
    ) -> GatewayFuture<'a, BoxedGatewayIo> {
        Box::pin(async move {
            let dst_node_id: NodeId = node_id
                .trim()
                .parse()
                .map_err(|e| GatewayError::Validation(format!("无效节点 ID `{node_id}`: {e}")))?;

            if !self.is_node_online(&dst_node_id) {
                if !self.cluster().is_active()
                    && let Some(active_url) = self.cluster().active_server_url()
                    && let Some(cfg) = self.cluster().config()
                {
                    return dial_peerlink_via_active_peer(
                        &active_url,
                        &cfg.cluster_secret,
                        owner_id,
                        node_id,
                        target_host,
                        target_port,
                    )
                    .await;
                }
                return Err(GatewayError::Upstream(format!(
                    "目标 PeerLink 节点 `{node_id}` 当前不在线"
                )));
            }

            let norm_host = GatewayPeerLinkPool::normalize_host(target_host);
            let hdr = StreamHeader {
                stream: StreamKind::PortForward {
                    host: if target_host.trim().is_empty() {
                        "127.0.0.1".to_owned()
                    } else {
                        target_host.trim().to_owned()
                    },
                    proto: PortProtocol::Tcp,
                    port: target_port,
                },
            };

            // Always enforce active node + ownership authorization before reusing or dialing.
            self.engine()
                .verify_gateway_node_forward(owner_id, &dst_node_id, target_port)
                .map_err(map_server_err)?;

            let slot = self.gateway_peer_links().slot(GatewayPoolKey {
                owner_id: owner_id.to_owned(),
                dst_node_id,
                target_host: norm_host,
                target_port,
            });

            // Fast path: reuse warm pooled PeerLink with 0ms handshake and full KCP+yamux multiplexing.
            let now = unix_now_secs();
            let cached = slot.current.read().unwrap().clone();
            if let Some(entry) = cached {
                if !entry.link.is_closed() && now + 600 < entry.relay_exp_ts {
                    match entry.link.open_stream(hdr.clone()).await {
                        Ok(stream) => {
                            return Ok(Box::pin(PooledPeerStream {
                                _link: entry.link.clone(),
                                stream,
                            }) as BoxedGatewayIo);
                        }
                        Err(e) => {
                            warn!(
                                %dst_node_id,
                                "pooled gateway PeerLink open_stream failed; evicting and redialing: {e}"
                            );
                            let mut guard = slot.current.write().unwrap();
                            if guard
                                .as_ref()
                                .is_some_and(|cur| Arc::ptr_eq(cur, &entry))
                            {
                                *guard = None;
                            }
                            drop(guard);
                            let stale = entry.link.clone();
                            tokio::spawn(async move {
                                stale.close().await;
                            });
                        }
                    }
                }
            }

            // Cold start with per-target singleflight so concurrent browser requests share ONE handshake.
            let link_entry = {
                let _connect_guard = slot.connect_lock.lock().await;
                let now = unix_now_secs();
                if let Some(existing) = slot.current.read().unwrap().clone()
                    && !existing.link.is_closed()
                    && now + 600 < existing.relay_exp_ts
                {
                    existing
                } else {
                    let session_id = rand::rngs::OsRng.next_u64();
                    let grant = self
                        .engine()
                        .authorize_gateway_node_forward(
                            owner_id,
                            &dst_node_id,
                            target_host,
                            target_port,
                            session_id,
                            now,
                        )
                        .map_err(map_server_err)?;

                    let relay_exp_ts = now + astmora_identity::DEFAULT_RELAY_TICKET_TTL_SECS;
                    let relay_addrs = self.relay_addrs();
                    let direct_candidates = self.server_dial_candidates(&dst_node_id);
                    let server_kp = self.server_keypair();
                    let hint = ServerToClient::IncomingHint {
                        session_id: grant.session_id,
                        src_node_id: server_kp.node_id(),
                        src_ed25519_pub: server_kp.ed25519_public(),
                        src_x25519_pub: server_kp.x25519_public(),
                        src_endpoints: Vec::new(),
                        relay_addrs: relay_addrs.clone(),
                        relay_ticket: grant.signed_relay_ticket.clone(),
                    };
                    self.notify_incoming_hint(
                        &dst_node_id,
                        hint,
                        grant.session_id,
                        relay_addrs.first().copied(),
                        &grant.signed_relay_ticket,
                        Vec::new(),
                    )
                    .await;

                    tokio::time::sleep(Duration::from_millis(10)).await;

                    let link = PeerLink::connect(ConnectConfig {
                        session_id: grant.session_id,
                        local_keys: server_kp,
                        remote_node_id: grant.dst_node_id,
                        remote_ed25519_pub: grant.dst_ed25519_pub,
                        remote_x25519_pub: grant.dst_x25519_pub,
                        direct_candidates,
                        relay_addr: relay_addrs.first().copied(),
                        signed_ticket: grant.signed_ticket,
                        signed_relay_ticket: Some(grant.signed_relay_ticket),
                        is_ai_automation: false,
                        idle_timeout: Some(Duration::from_secs(300)),
                    })
                    .await
                    .map_err(|e| {
                        warn!(%dst_node_id, "gateway PeerLink::connect failed: {e}");
                        GatewayError::Upstream(format!("经 PeerLink 节点建立隧道失败: {e}"))
                    })?;

                    let pooled = Arc::new(PooledGatewayLink {
                        link: Arc::new(link),
                        relay_exp_ts,
                    });
                    if let Some(old) = slot.current.write().unwrap().replace(pooled.clone()) {
                        tokio::spawn(async move {
                            old.link.close().await;
                        });
                    }
                    pooled
                }
            };

            let stream = link_entry.link.open_stream(hdr).await.map_err(|e| {
                let mut guard = slot.current.write().unwrap();
                if guard
                    .as_ref()
                    .is_some_and(|cur| Arc::ptr_eq(cur, &link_entry))
                {
                    *guard = None;
                }
                GatewayError::Upstream(format!("打开 PeerLink 端口流失败: {e}"))
            })?;

            Ok(Box::pin(PooledPeerStream {
                _link: link_entry.link.clone(),
                stream,
            }) as BoxedGatewayIo)
        })
    }

    fn discover_listening_ports<'a>(
        &'a self,
        owner_id: &'a str,
        node_id: Option<&'a str>,
    ) -> GatewayFuture<'a, Vec<DiscoveredPort>> {
        Box::pin(async move {
            match node_id {
                None => {
                    // Scan the Server host itself (`127.0.0.1` / `0.0.0.0` listening ports)
                    let output = tokio::process::Command::new("ss")
                        .args(["-tlnp"])
                        .output()
                        .await
                        .map_err(|e| {
                            GatewayError::Internal(format!("执行本机端口扫描 `ss -tlnp` 失败: {e}"))
                        })?;
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let mut ports = parse_ss_listening_ports(&stdout);
                    // Filter out astmora-server's own gateway/service/console ports on the server host
                    let service_port = self.http_port();
                    let console_port = self.console_port();
                    ports.retain(|p| {
                        !matches!(p.port, 80 | 443 | astmora_control_proto::DEFAULT_SERVER_PORT)
                            && Some(p.port) != service_port
                            && Some(p.port) != console_port
                    });
                    Ok(ports)
                }
                Some(nid_str) => {
                    let dst_node_id: NodeId = nid_str.trim().parse().map_err(|e| {
                        GatewayError::Validation(format!("无效节点 ID `{nid_str}`: {e}"))
                    })?;
                    let platform = {
                        let eng = self.engine();
                        let node = eng
                            .store()
                            .get_node(&dst_node_id)
                            .map_err(map_server_err)?
                            .ok_or_else(|| {
                                GatewayError::NotFound(format!("未找到节点 `{nid_str}`"))
                            })?;
                        if node.owner_id != owner_id {
                            return Err(GatewayError::Forbidden(
                                "无权扫描其他账号的节点".to_owned(),
                            ));
                        }
                        node.platform
                    };

                    let (prog, args): (&str, Vec<String>) = match platform {
                        Platform::Windows => (
                            "netstat",
                            vec!["-ano".into(), "-p".into(), "tcp".into()],
                        ),
                        Platform::Macos => (
                            "lsof",
                            vec![
                                "-iTCP".into(),
                                "-sTCP:LISTEN".into(),
                                "-n".into(),
                                "-P".into(),
                            ],
                        ),
                        _ => ("ss", vec!["-tlnp".into()]),
                    };

                    let stdout = self
                        .invoke_node_sys_exec(owner_id, &dst_node_id, prog, args, 8_000)
                        .await
                        .map_err(map_server_err)?;

                    let mut ports = match platform {
                        Platform::Windows => parse_windows_netstat_ports(&stdout),
                        Platform::Macos => parse_lsof_listening_ports(&stdout),
                        _ => parse_ss_listening_ports(&stdout),
                    };
                    // Hide local moralink-node / moralink-console / astmora-node internal ports by default
                    ports.retain(|p| {
                        !matches!(
                            p.process.as_str(),
                            "astmora-node" | "moralink-node" | "moralink-console"
                        )
                    });
                    Ok(ports)
                }
            }
        })
    }

    fn get_meta<'a>(&'a self, key: &'a str) -> GatewayFuture<'a, Option<String>> {
        Box::pin(async move {
            self.engine()
                .store()
                .get_server_meta(key)
                .map_err(map_server_err)
        })
    }

    fn set_meta<'a>(&'a self, key: &'a str, value: &'a str) -> GatewayFuture<'a, ()> {
        Box::pin(async move {
            self.engine()
                .store()
                .set_server_meta(key, value)
                .map_err(map_server_err)
        })
    }

    fn list_all_routes<'a>(&'a self) -> GatewayFuture<'a, Vec<GatewayRoute>> {
        Box::pin(async move {
            let rows = self
                .engine()
                .store()
                .list_all_gateway_routes()
                .map_err(map_server_err)?;
            Ok(rows.into_iter().map(route_from_record).collect())
        })
    }

    fn list_owner_routes<'a>(&'a self, owner_id: &'a str) -> GatewayFuture<'a, Vec<GatewayRoute>> {
        Box::pin(async move {
            let rows = self
                .engine()
                .store()
                .list_owner_gateway_routes(owner_id)
                .map_err(map_server_err)?;
            Ok(rows.into_iter().map(route_from_record).collect())
        })
    }

    fn get_owner_route<'a>(
        &'a self,
        owner_id: &'a str,
        id: &'a str,
    ) -> GatewayFuture<'a, Option<GatewayRoute>> {
        Box::pin(async move {
            let row = self
                .engine()
                .store()
                .get_owner_gateway_route(owner_id, id)
                .map_err(map_server_err)?;
            Ok(row.map(route_from_record))
        })
    }

    fn save_route<'a>(&'a self, route: GatewayRoute) -> GatewayFuture<'a, GatewayRoute> {
        Box::pin(async move {
            let rec = route_to_record(&route);
            self.engine()
                .store()
                .upsert_gateway_route(&rec)
                .map_err(map_server_err)?;
            Ok(route)
        })
    }

    fn delete_route<'a>(&'a self, owner_id: &'a str, id: &'a str) -> GatewayFuture<'a, bool> {
        Box::pin(async move {
            self.engine()
                .store()
                .delete_gateway_route(owner_id, id)
                .map_err(map_server_err)
        })
    }

    fn list_all_certs<'a>(&'a self) -> GatewayFuture<'a, Vec<GatewayCert>> {
        Box::pin(async move {
            let rows = self
                .engine()
                .store()
                .list_all_gateway_certs()
                .map_err(map_server_err)?;
            Ok(rows.into_iter().map(cert_from_record).collect())
        })
    }

    fn list_owner_certs<'a>(&'a self, owner_id: &'a str) -> GatewayFuture<'a, Vec<GatewayCert>> {
        Box::pin(async move {
            let rows = self
                .engine()
                .store()
                .list_owner_gateway_certs(owner_id)
                .map_err(map_server_err)?;
            Ok(rows.into_iter().map(cert_from_record).collect())
        })
    }

    fn get_owner_cert<'a>(
        &'a self,
        owner_id: &'a str,
        id: &'a str,
    ) -> GatewayFuture<'a, Option<GatewayCert>> {
        Box::pin(async move {
            let row = self
                .engine()
                .store()
                .get_owner_gateway_cert(owner_id, id)
                .map_err(map_server_err)?;
            Ok(row.map(cert_from_record))
        })
    }

    fn save_cert<'a>(&'a self, cert: GatewayCert) -> GatewayFuture<'a, GatewayCert> {
        Box::pin(async move {
            let rec = cert_to_record(&cert);
            self.engine()
                .store()
                .upsert_gateway_cert(&rec)
                .map_err(map_server_err)?;
            Ok(cert)
        })
    }

    fn delete_cert<'a>(&'a self, owner_id: &'a str, id: &'a str) -> GatewayFuture<'a, bool> {
        Box::pin(async move {
            self.engine()
                .store()
                .delete_gateway_cert(owner_id, id)
                .map_err(map_server_err)
        })
    }

    fn list_owner_dns_providers<'a>(
        &'a self,
        owner_id: &'a str,
    ) -> GatewayFuture<'a, Vec<GatewayDnsProvider>> {
        Box::pin(async move {
            let rows = self
                .engine()
                .store()
                .list_owner_gateway_dns_providers(owner_id)
                .map_err(map_server_err)?;
            Ok(rows.into_iter().map(dns_from_record).collect())
        })
    }

    fn get_owner_dns_provider<'a>(
        &'a self,
        owner_id: &'a str,
        id: &'a str,
    ) -> GatewayFuture<'a, Option<GatewayDnsProvider>> {
        Box::pin(async move {
            let row = self
                .engine()
                .store()
                .get_owner_gateway_dns_provider(owner_id, id)
                .map_err(map_server_err)?;
            Ok(row.map(dns_from_record))
        })
    }

    fn save_dns_provider<'a>(
        &'a self,
        provider: GatewayDnsProvider,
    ) -> GatewayFuture<'a, GatewayDnsProvider> {
        Box::pin(async move {
            let rec = dns_to_record(&provider);
            self.engine()
                .store()
                .upsert_gateway_dns_provider(&rec)
                .map_err(map_server_err)?;
            Ok(provider)
        })
    }

    fn delete_dns_provider<'a>(
        &'a self,
        owner_id: &'a str,
        id: &'a str,
    ) -> GatewayFuture<'a, bool> {
        Box::pin(async move {
            self.engine()
                .store()
                .delete_gateway_dns_provider(owner_id, id)
                .map_err(map_server_err)
        })
    }
}

async fn dial_peerlink_via_active_peer(
    active_url: &str,
    cluster_secret: &str,
    owner_id: &str,
    node_id: &str,
    target_host: &str,
    target_port: u16,
) -> Result<BoxedGatewayIo, GatewayError> {
    let trimmed = active_url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let authority = rest.split('/').next().unwrap_or("");
    let (host, port) = if let Some((h, p_str)) = authority.rsplit_once(':')
        && let Ok(p) = p_str.parse::<u16>()
    {
        (h, p)
    } else {
        (authority, 80)
    };
    if host.is_empty() {
        return Err(GatewayError::Upstream(
            "Active 集群节点地址无效，无法转发 PeerLink 隧道".to_owned(),
        ));
    }

    let tcp = TcpStream::connect((host, port)).await.map_err(|e| {
        GatewayError::Upstream(format!("连接 Active 集群节点 {host}:{port} 失败: {e}"))
    })?;
    let _ = tcp.set_nodelay(true);

    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tcp))
        .await
        .map_err(|e| GatewayError::Upstream(format!("集群 PeerLink 隧道握手失败: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.with_upgrades().await;
    });

    let uri = format!(
        "/api/v1/cluster/peerlink-tunnel?owner={}&node={}&host={}&port={}",
        percent_encode(owner_id),
        percent_encode(node_id),
        percent_encode(target_host),
        target_port
    );
    let req = hyper::Request::builder()
        .method("GET")
        .uri(&uri)
        .header("host", format!("{host}:{port}"))
        .header("connection", "Upgrade")
        .header("upgrade", "astmora-tunnel")
        .header(CLUSTER_TOKEN_HEADER, cluster_secret)
        .body(Empty::<Bytes>::new())
        .map_err(|e| GatewayError::Upstream(e.to_string()))?;

    let resp = sender
        .send_request(req)
        .await
        .map_err(|e| GatewayError::Upstream(format!("向 Active 请求 PeerLink 隧道失败: {e}")))?;
    if resp.status() != hyper::StatusCode::SWITCHING_PROTOCOLS {
        return Err(GatewayError::Upstream(format!(
            "Active 集群节点拒绝 PeerLink 隧道 (HTTP {})",
            resp.status().as_u16()
        )));
    }
    let upgraded = hyper::upgrade::on(resp)
        .await
        .map_err(|e| GatewayError::Upstream(format!("升级集群 PeerLink 隧道失败: {e}")))?;
    Ok(Box::pin(TokioIo::new(upgraded)) as BoxedGatewayIo)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

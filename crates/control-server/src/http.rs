//! Axum 0.8 HTTP REST + WebSocket Control Plane (`astmora-server`),
//! real-time `<1s` revocation fan-out, and built-in Server-side Connector for unregistered assets.

use crate::cluster::{
    CLUSTER_TOKEN_HEADER, ClusterConfig, ClusterState, ClusterStatusPayload,
    spawn_cluster_coordinator, spawn_relay_health_monitor,
};
use crate::engine::ControlEngine;
use crate::error::ServerError;
use astmora_control_proto::{
    AccessKeyKind, ActionInvokeResponse, ActionSpec, AssetKind, ClientToServer, DenyCode,
    EndpointCandidate, EndpointKind, GroupTopology, JoinNodeRequest, LinkDestination,
    LinkDirection, LinkPrincipal, LoginRequest, Platform, RevokePush, RuleEffect, ServerToClient,
};
pub use astmora_control_proto::{WS_AUTH_SIGN_DOMAIN, ws_auth_challenge};
use astmora_identity::{
    Capability, CapabilitySet, LocalSovereigntyPolicy, NodeId, NodeKeypair, PortProtocol,
    TargetRule,
};
use astmora_p2p::{ConnectConfig, PeerLink, PeerLinkEndpoint, RelayServer, StreamHeader, StreamKind};
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Json};
use axum::routing::{delete, get, patch, post, put};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tracing::{debug, info, warn};
use uuid::Uuid;

struct OnlineNode {
    conn_id: u64,
    owner_id: String,
    auth_key: Option<crate::store::AccessKeyRecord>,
    ws_tx: mpsc::UnboundedSender<ServerToClient>,
    endpoints: Vec<EndpointCandidate>,
    advertise_exit: bool,
    advertise_routes: Vec<String>,
    acp_agents: Vec<Value>,
}

struct ConsoleWaiter {
    conn_id: u64,
    tx: oneshot::Sender<ActionInvokeResponse>,
}

#[derive(Debug, Clone)]
struct AcpProbeReply {
    agent: Option<Value>,
    acp_agents: Vec<Value>,
    error: Option<String>,
}

struct AcpProbeWaiter {
    conn_id: u64,
    tx: oneshot::Sender<AcpProbeReply>,
}

struct ActiveAcpTurn {
    conn_id: u64,
    node_id: NodeId,
    owner_ws_id: u64,
    out_tx: mpsc::UnboundedSender<Value>,
    done_tx: mpsc::UnboundedSender<String>,
}

/// Shared live state for the Control Plane HTTP/WS hub.
pub struct ControlHub {
    engine: Mutex<ControlEngine>,
    server_kp: RwLock<Arc<NodeKeypair>>,
    online_nodes: RwLock<HashMap<NodeId, OnlineNode>>,
    relay_addrs: RwLock<Vec<SocketAddr>>,
    server_connector: Option<Arc<PeerLinkEndpoint>>,
    next_conn: AtomicU64,
    console_waiters: Mutex<HashMap<String, ConsoleWaiter>>,
    acp_probe_waiters: Mutex<HashMap<String, AcpProbeWaiter>>,
    acp_turns: Mutex<HashMap<String, ActiveAcpTurn>>,
    cluster: ClusterState,
    http_port: AtomicU16,
    console_port: AtomicU16,
    console_upstream: RwLock<Option<String>>,
    console_http: reqwest::Client,
    stepdown_tx: watch::Sender<u64>,
    #[cfg(feature = "gateway")]
    gateway: OnceLock<Arc<astmora_gateway::GatewayManager<ControlHub>>>,
    #[cfg(feature = "gateway")]
    gateway_peer_links: crate::gateway_bridge::GatewayPeerLinkPool,
}

impl ControlHub {
    pub fn new(
        engine: ControlEngine,
        relay_addrs: Vec<SocketAddr>,
        server_connector: Option<Arc<PeerLinkEndpoint>>,
    ) -> Arc<Self> {
        Self::new_with_cluster(engine, relay_addrs, server_connector, None)
    }

    pub fn new_with_cluster(
        engine: ControlEngine,
        relay_addrs: Vec<SocketAddr>,
        server_connector: Option<Arc<PeerLinkEndpoint>>,
        cluster_cfg: Option<ClusterConfig>,
    ) -> Arc<Self> {
        let server_kp = Arc::new(NodeKeypair::from_secret_bytes(
            *engine.store().server_key().ed25519_secret_bytes(),
            *engine.store().server_key().x25519_secret_bytes(),
        ));
        let (stepdown_tx, _) = watch::channel(0u64);
        let hub = Arc::new(Self {
            engine: Mutex::new(engine),
            server_kp: RwLock::new(server_kp),
            online_nodes: RwLock::new(HashMap::new()),
            relay_addrs: RwLock::new(relay_addrs),
            server_connector,
            next_conn: AtomicU64::new(1),
            console_waiters: Mutex::new(HashMap::new()),
            acp_probe_waiters: Mutex::new(HashMap::new()),
            acp_turns: Mutex::new(HashMap::new()),
            cluster: ClusterState::from_config(cluster_cfg),
            http_port: AtomicU16::new(0),
            console_port: AtomicU16::new(0),
            console_upstream: RwLock::new(None),
            console_http: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            stepdown_tx,
            #[cfg(feature = "gateway")]
            gateway: OnceLock::new(),
            #[cfg(feature = "gateway")]
            gateway_peer_links: crate::gateway_bridge::GatewayPeerLinkPool::default(),
        });
        #[cfg(feature = "gateway")]
        {
            let _ = hub
                .gateway
                .set(astmora_gateway::GatewayManager::new(hub.clone()));
        }
        hub
    }

    #[cfg(feature = "gateway")]
    pub fn gateway_manager(&self) -> Arc<astmora_gateway::GatewayManager<ControlHub>> {
        self.gateway
            .get()
            .expect("gateway manager initialized in ControlHub::new_with_cluster")
            .clone()
    }

    #[cfg(feature = "gateway")]
    pub(crate) fn gateway_peer_links(&self) -> &crate::gateway_bridge::GatewayPeerLinkPool {
        &self.gateway_peer_links
    }

    pub fn set_bound_ports(&self, http_port: u16, console_port: Option<u16>) {
        self.http_port.store(http_port, Ordering::Release);
        self.console_port
            .store(console_port.unwrap_or(0), Ordering::Release);
    }

    pub fn set_console_upstream(&self, upstream: Option<String>) {
        let cleaned = upstream
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        *self
            .console_upstream
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cleaned;
    }

    pub fn console_upstream(&self) -> Option<String> {
        self.console_upstream
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn http_port(&self) -> Option<u16> {
        let p = self.http_port.load(Ordering::Acquire);
        (p != 0).then_some(p)
    }

    /// Dedicated console port if explicitly bound separately; otherwise the unified HTTP service port.
    pub fn console_port(&self) -> Option<u16> {
        let dedicated = self.console_port.load(Ordering::Acquire);
        if dedicated != 0 {
            Some(dedicated)
        } else {
            self.http_port()
        }
    }

    /// Canonical Web Console URL derived from `active_server_url` and actual bound console port.
    pub fn console_url(&self) -> Option<String> {
        let active = self.cluster().active_server_url()?;
        let dedicated = self.console_port.load(Ordering::Acquire);
        let http = self.http_port.load(Ordering::Acquire);
        if dedicated != 0 && dedicated != http {
            if let Ok(mut parsed) = reqwest::Url::parse(&active) {
                if parsed.set_port(Some(dedicated)).is_ok() {
                    return Some(parsed.to_string().trim_end_matches('/').to_string());
                }
            }
        }
        Some(active)
    }

    fn fail_console_waiters(&self, conn_id: u64) {
        let pending: Vec<(String, ConsoleWaiter)> = {
            let mut guard = self
                .console_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, waiter)| waiter.conn_id == conn_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| guard.remove(&id).map(|w| (id, w)))
                .collect()
        };
        for (request_id, waiter) in pending {
            let _ = waiter.tx.send(ActionInvokeResponse {
                request_id,
                ok: false,
                result: None,
                error: Some("node disconnected during remote control".into()),
                duration_ms: 0,
            });
        }

        let pending_probes: Vec<AcpProbeWaiter> = {
            let mut guard = self
                .acp_probe_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, waiter)| waiter.conn_id == conn_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter().filter_map(|id| guard.remove(&id)).collect()
        };
        for waiter in pending_probes {
            let _ = waiter.tx.send(AcpProbeReply {
                agent: None,
                acp_agents: Vec::new(),
                error: Some("node disconnected during ACP probe".into()),
            });
        }

        let dropped_turns: Vec<(String, ActiveAcpTurn)> = {
            let mut guard = self.acp_turns.lock().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, turn)| turn.conn_id == conn_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| guard.remove(&id).map(|t| (id, t)))
                .collect()
        };
        for (turn_id, turn) in dropped_turns {
            let _ = turn.done_tx.send(turn_id.clone());
            let _ = turn.out_tx.send(json!({
                "type": "acp_turn_done",
                "turnId": turn_id,
                "ok": false,
                "error": "node disconnected during remote ACP turn",
            }));
        }
    }

    fn update_node_acp_agents(&self, node_id: &NodeId, conn_id: u64, agents: Vec<Value>) {
        if let Some(entry) = self.online_nodes.write().unwrap().get_mut(node_id)
            && entry.conn_id == conn_id
        {
            entry.acp_agents = agents;
        }
    }

    fn upsert_node_acp_agent(&self, node_id: &NodeId, conn_id: u64, agent: &Value) {
        let Some(agent_id) = agent.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            return;
        };
        if let Some(entry) = self.online_nodes.write().unwrap().get_mut(node_id)
            && entry.conn_id == conn_id
        {
            if let Some(slot) = entry
                .acp_agents
                .iter_mut()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(agent_id))
            {
                *slot = agent.clone();
            } else {
                entry.acp_agents.push(agent.clone());
            }
        }
    }

    fn online_node_acp_agents(&self, node_id: &NodeId) -> Option<Vec<Value>> {
        self.online_nodes
            .read()
            .unwrap()
            .get(node_id)
            .map(|n| n.acp_agents.clone())
    }

    async fn probe_node_acp(
        &self,
        node_id: &NodeId,
        acp_agent: Option<String>,
        refresh: bool,
        granted_caps: CapabilitySet,
        ai: bool,
        timeout: Duration,
    ) -> Result<AcpProbeReply, String> {
        let request_id = Uuid::now_v7().simple().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let nodes = self.online_nodes.read().unwrap();
            let Some(node) = nodes.get(node_id) else {
                return Err("目标节点不在线".into());
            };
            self.acp_probe_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    request_id.clone(),
                    AcpProbeWaiter {
                        conn_id: node.conn_id,
                        tx,
                    },
                );
            let sent = node.ws_tx.send(ServerToClient::AcpProbe {
                request_id: request_id.clone(),
                acp_agent,
                refresh,
                granted_caps,
                ai,
            });
            if sent.is_err() {
                self.acp_probe_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                return Err("目标节点不在线".into());
            }
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err("ACP 探测请求被取消".into()),
            Err(_) => {
                self.acp_probe_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                Err("节点 ACP 探测超时".into())
            }
        }
    }

    pub fn engine(&self) -> std::sync::MutexGuard<'_, ControlEngine> {
        self.engine.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn relay_addrs(&self) -> Vec<SocketAddr> {
        self.relay_addrs.read().unwrap().clone()
    }

    pub fn set_relay_addrs(&self, addrs: Vec<SocketAddr>) {
        *self.relay_addrs.write().unwrap() = addrs;
    }

    pub fn cluster(&self) -> &ClusterState {
        &self.cluster
    }

    pub fn stepdown_rx(&self) -> watch::Receiver<u64> {
        self.stepdown_tx.subscribe()
    }

    /// Force-closes all active control WebSocket sessions (used when stepping down to Standby
    /// so every connected device immediately reconnects to the Active leader).
    pub fn disconnect_all_sessions(&self) {
        self.online_nodes.write().unwrap().clear();
        #[cfg(feature = "gateway")]
        self.gateway_peer_links.clear_all();
        let next = self.stepdown_tx.borrow().wrapping_add(1);
        let _ = self.stepdown_tx.send(next);
    }

    /// Atomically hot-reloads the underlying SQLite `ControlStore` from a verified cluster snapshot.
    pub fn reload_store_snapshot(&self, bytes: &[u8]) -> Result<String, ServerError> {
        let mut eng = self.engine();
        let fp = eng.store_mut().replace_from_snapshot(bytes)?;
        let fresh_kp = Arc::new(NodeKeypair::from_secret_bytes(
            *eng.store().server_key().ed25519_secret_bytes(),
            *eng.store().server_key().x25519_secret_bytes(),
        ));
        *self.server_kp.write().unwrap() = fresh_kp;
        Ok(fp)
    }

    pub fn online_count(&self) -> usize {
        self.online_nodes.read().unwrap().len()
    }

    pub fn is_node_online(&self, node_id: &NodeId) -> bool {
        self.online_nodes.read().unwrap().contains_key(node_id)
    }

    pub fn server_keypair(&self) -> Arc<NodeKeypair> {
        self.server_kp.read().unwrap().clone()
    }

    pub fn get_node_endpoints(&self, node_id: &NodeId) -> Vec<EndpointCandidate> {
        self.node_endpoints(node_id)
    }

    /// Returns direct P2P candidates safe for `astmora-server` itself to dial, excluding:
    /// - MoraLink overlay virtual IPs (`10.123.45.0/24`, `100.64.0.0/10`) and link-local (`169.254.0.0/16`)
    /// - Any IPv4 falling inside a node's advertised SD-WAN subnet (e.g. `192.168.31.0/24`),
    ///   preventing cloud control servers co-hosted with `astmora-node` from routing P2P UDP
    ///   back into `moralink0` (tunnel-in-tunnel!)
    /// - Any RFC1918 private LAN IPv4 that does NOT belong to one of THIS server's own physical
    ///   (non-TUN / non-virtual) interface subnets, preventing tunnel-in-tunnel through `moralink0`
    ///   or co-hosted VPN adapters (e.g. `tun0`) even when the advertising subnet router
    ///   briefly disconnects.
    pub fn server_dial_candidates(&self, dst_node_id: &NodeId) -> Vec<SocketAddr> {
        let advertised_cidrs: Vec<(u32, u32)> = self
            .online_nodes
            .read()
            .unwrap()
            .values()
            .flat_map(|n| n.advertise_routes.iter())
            .filter_map(|raw| parse_ipv4_cidr_mask(raw))
            .filter(|&(net, mask)| is_rfc1918_cidr(net, mask))
            .collect();
        let local_phys = cached_local_physical_ipv4_subnets();
        let endpoints: Vec<SocketAddr> = self
            .node_endpoints(dst_node_id)
            .into_iter()
            .map(|e| e.addr)
            .collect();
        filter_server_dial_candidates(endpoints, &advertised_cidrs, local_phys.as_deref())
    }

    pub async fn notify_incoming_hint(
        &self,
        dst_node_id: &NodeId,
        hint: ServerToClient,
        session_id: u64,
        relay_addr: Option<SocketAddr>,
        relay_ticket: &astmora_identity::SignedRelayTicket,
        src_endpoints: Vec<SocketAddr>,
    ) {
        self.send_incoming_hint(
            dst_node_id,
            hint,
            session_id,
            relay_addr,
            relay_ticket,
            src_endpoints,
        )
        .await;
    }

    /// Broadcasts a `<1s` revocation push to every currently connected node and the Server Connector.
    pub async fn broadcast_revoke(&self, push: RevokePush) {
        let targets: Vec<mpsc::UnboundedSender<ServerToClient>> = self
            .online_nodes
            .read()
            .unwrap()
            .values()
            .map(|n| n.ws_tx.clone())
            .collect();
        for tx in targets {
            let _ = tx.send(ServerToClient::Revoke(push.clone()));
        }
        #[cfg(feature = "gateway")]
        self.gateway_peer_links.clear_all();
        if let Some(conn) = &self.server_connector {
            let _ = conn.apply_revocation(push.target, push.ts).await;
        }
    }

    fn build_owner_catalog_entries(
        &self,
        owner_id: &str,
    ) -> Option<
        Vec<(
            astmora_control_proto::AssetSummary,
            Vec<(crate::store::GroupRecord, CapabilitySet)>,
        )>,
    > {
        let now = unix_now_secs();
        let mut entries = {
            let eng = self.engine();
            eng.list_owner_primary_node_assets_with_groups(owner_id, now)
                .ok()?
        };
        let online_meta: HashMap<NodeId, (bool, Vec<String>, Vec<Value>)> = {
            let guard = self.online_nodes.read().unwrap();
            guard
                .iter()
                .map(|(&nid, n)| {
                    (
                        nid,
                        (
                            n.advertise_exit,
                            n.advertise_routes.clone(),
                            n.acp_agents.clone(),
                        ),
                    )
                })
                .collect()
        };
        for (p, _) in &mut entries {
            if let Some(pnid) = p.host_node_id {
                if let Some((adv, routes, acp)) = online_meta.get(&pnid) {
                    p.online = true;
                    if p.is_primary_node {
                        p.advertise_exit = *adv;
                        p.advertise_routes = routes.clone();
                        p.acp_agents = acp.clone();
                    }
                } else {
                    p.online = false;
                    p.acp_agents.clear();
                }
            }
        }
        Some(entries)
    }

    fn filter_catalog_for_key(
        &self,
        entries: &[(
            astmora_control_proto::AssetSummary,
            Vec<(crate::store::GroupRecord, CapabilitySet)>,
        )],
        auth_key: Option<&crate::store::AccessKeyRecord>,
    ) -> Vec<astmora_control_proto::AssetSummary> {
        let Some(key) = auth_key else {
            return entries.iter().map(|(a, _)| a.clone()).collect();
        };
        let is_scoped = key.kind == AccessKeyKind::Share
            || key.scope_group_id.is_some()
            || key.scope_asset_ids.is_some();
        if !is_scoped {
            return entries.iter().map(|(a, _)| a.clone()).collect();
        }
        let now = unix_now_secs();
        let fresh_key = {
            let eng = self.engine();
            match eng.store().get_access_key_by_id(&key.id) {
                Ok(Some(rec))
                    if !rec.revoked && rec.expires_at.is_none_or(|exp| now <= exp) =>
                {
                    rec
                }
                _ => return Vec::new(),
            }
        };
        entries
            .iter()
            .filter(|(a, groups)| crate::engine::key_covers_asset(&fresh_key, &a.id, groups))
            .map(|(a, _)| {
                let mut cloned = a.clone();
                cloned.effective_caps = fresh_key.caps_mask.clone();
                cloned
            })
            .collect()
    }

    /// Pushes an updated `AssetCatalogSnapshot` to every online node belonging to `owner_id`
    /// (e.g. immediately when an exit node advertises, stops advertising, or disconnects).
    /// Share/scoped WS connections only receive assets covered by `key_covers_asset`.
    pub fn broadcast_owner_catalog(&self, owner_id: &str) {
        let Some(entries) = self.build_owner_catalog_entries(owner_id) else {
            return;
        };
        let targets: Vec<(
            mpsc::UnboundedSender<ServerToClient>,
            Option<crate::store::AccessKeyRecord>,
        )> = {
            let guard = self.online_nodes.read().unwrap();
            guard
                .values()
                .filter(|n| n.owner_id == owner_id)
                .map(|n| (n.ws_tx.clone(), n.auth_key.clone()))
                .collect()
        };
        for (tx, auth_key) in targets {
            let assets = self.filter_catalog_for_key(&entries, auth_key.as_ref());
            let _ = tx.send(ServerToClient::AssetCatalogSnapshot { assets });
        }
    }

    fn node_endpoints(&self, node_id: &NodeId) -> Vec<EndpointCandidate> {
        if let Some(n) = self.online_nodes.read().unwrap().get(node_id) {
            return n.endpoints.clone();
        }
        if let Some(conn) = &self.server_connector {
            let server_node_id = self.engine().server_root_pubkey().node_id();
            if *node_id == server_node_id {
                return vec![EndpointCandidate {
                    addr: conn.local_addr(),
                    kind: EndpointKind::Lan,
                }];
            }
        }
        Vec::new()
    }

    pub async fn invoke_node_sys_exec(
        &self,
        owner_id: &str,
        dst_node_id: &NodeId,
        program: &str,
        args: Vec<String>,
        timeout_ms: u64,
    ) -> Result<String, ServerError> {
        let node = self
            .engine()
            .store()
            .get_node(dst_node_id)?
            .ok_or_else(|| ServerError::NodeNotFound(dst_node_id.to_string()))?;
        if node.owner_id != owner_id {
            return Err(ServerError::AccessDenied {
                code: DenyCode::Unauthorized,
                reason: "node does not belong to owner".into(),
            });
        }

        let request_id = Uuid::now_v7().simple().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let nodes = self.online_nodes.read().unwrap();
            let Some(online) = nodes.get(dst_node_id) else {
                return Err(ServerError::InvalidInput("目标节点当前不在线".into()));
            };
            self.console_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(
                    request_id.clone(),
                    ConsoleWaiter {
                        conn_id: online.conn_id,
                        tx,
                    },
                );
            let sent = online.ws_tx.send(ServerToClient::ConsoleInvoke {
                request_id: request_id.clone(),
                asset_id: String::new(),
                action: "sys.exec".to_owned(),
                params: json!({ "program": program, "args": args }),
                virtual_display: None,
                timeout_ms,
                granted_caps: CapabilitySet::from_iter([Capability::Exec]),
                ai: false,
            });
            if sent.is_err() {
                self.console_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                return Err(ServerError::InvalidInput("目标节点连接已断开".into()));
            }
        }

        let resp = match tokio::time::timeout(Duration::from_millis(timeout_ms + 2_000), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => {
                return Err(ServerError::InvalidInput("节点执行被取消".into()));
            }
            Err(_) => {
                self.console_waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&request_id);
                return Err(ServerError::InvalidInput("扫描节点端口超时".into()));
            }
        };
        if !resp.ok {
            return Err(ServerError::InvalidInput(
                resp.error.unwrap_or_else(|| "节点执行扫描失败".into()),
            ));
        }
        let stdout = resp
            .result
            .as_ref()
            .and_then(|v| v.get("stdout"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Ok(stdout)
    }

    async fn send_incoming_hint(
        &self,
        dst_node_id: &NodeId,
        hint: ServerToClient,
        session_id: u64,
        relay_addr: Option<SocketAddr>,
        relay_ticket: &astmora_identity::SignedRelayTicket,
        src_endpoints: Vec<SocketAddr>,
    ) {
        if let Some(tx) = self
            .online_nodes
            .read()
            .unwrap()
            .get(dst_node_id)
            .map(|n| n.ws_tx.clone())
        {
            let _ = tx.send(hint);
            return;
        }
        if let Some(conn) = &self.server_connector {
            let server_node_id = self.engine().server_root_pubkey().node_id();
            if *dst_node_id == server_node_id {
                let _ = conn
                    .prepare_incoming(session_id, relay_addr, Some(relay_ticket), src_endpoints)
                    .await;
            }
        }
    }
}

/// Running full personal Server instance (HTTP/WS Control Plane + optional Stateless Relay + Server Connector).
pub struct RunningServer {
    pub http_addr: SocketAddr,
    pub console_addr: Option<SocketAddr>,
    pub relay_addr: Option<SocketAddr>,
    pub hub: Arc<ControlHub>,
    relay: Option<RelayServer>,
    tasks: Vec<JoinHandle<()>>,
}

impl RunningServer {
    pub async fn start(
        http_bind: SocketAddr,
        relay_bind: Option<SocketAddr>,
        advertised_relays: Vec<SocketAddr>,
        engine: ControlEngine,
    ) -> Result<Self, ServerError> {
        Self::start_with_cluster(http_bind, relay_bind, advertised_relays, engine, None).await
    }

    pub async fn start_with_cluster(
        http_bind: SocketAddr,
        relay_bind: Option<SocketAddr>,
        advertised_relays: Vec<SocketAddr>,
        engine: ControlEngine,
        cluster_cfg: Option<ClusterConfig>,
    ) -> Result<Self, ServerError> {
        #[cfg(feature = "gateway")]
        {
            Self::start_with_cluster_and_gateway(
                http_bind,
                None,
                relay_bind,
                advertised_relays,
                engine,
                cluster_cfg,
                None,
            )
            .await
        }
        #[cfg(not(feature = "gateway"))]
        {
            Self::start_inner(
                http_bind,
                None,
                Vec::new(),
                relay_bind,
                advertised_relays,
                engine,
                cluster_cfg,
            )
            .await
        }
    }

    #[cfg(feature = "gateway")]
    pub async fn start_with_cluster_and_gateway(
        http_bind: SocketAddr,
        console_bind: Option<SocketAddr>,
        relay_bind: Option<SocketAddr>,
        advertised_relays: Vec<SocketAddr>,
        engine: ControlEngine,
        cluster_cfg: Option<ClusterConfig>,
        gateway_override: Option<astmora_gateway::GatewayListenerConfig>,
    ) -> Result<Self, ServerError> {
        Self::start_with_cluster_gateway_and_compat(
            http_bind,
            console_bind,
            Vec::new(),
            relay_bind,
            advertised_relays,
            engine,
            cluster_cfg,
            gateway_override,
        )
        .await
    }

    #[cfg(feature = "gateway")]
    #[allow(clippy::too_many_arguments)]
    pub async fn start_with_cluster_gateway_and_compat(
        http_bind: SocketAddr,
        console_bind: Option<SocketAddr>,
        compat_binds: Vec<SocketAddr>,
        relay_bind: Option<SocketAddr>,
        advertised_relays: Vec<SocketAddr>,
        engine: ControlEngine,
        cluster_cfg: Option<ClusterConfig>,
        gateway_override: Option<astmora_gateway::GatewayListenerConfig>,
    ) -> Result<Self, ServerError> {
        let mut srv = Self::start_inner(
            http_bind,
            console_bind,
            compat_binds,
            relay_bind,
            advertised_relays,
            engine,
            cluster_cfg,
        )
        .await?;
        let gw = srv.hub.gateway_manager();
        gw.set_control_http_addr(srv.http_addr);
        if let Err(e) = gw.start_initial(gateway_override).await {
            warn!("gateway initial startup failed: {e}");
        }
        srv.tasks.push(gw.spawn_background_tasks());
        Ok(srv)
    }

    async fn start_inner(
        http_bind: SocketAddr,
        console_bind: Option<SocketAddr>,
        compat_binds: Vec<SocketAddr>,
        relay_bind: Option<SocketAddr>,
        advertised_relays: Vec<SocketAddr>,
        engine: ControlEngine,
        cluster_cfg: Option<ClusterConfig>,
    ) -> Result<Self, ServerError> {
        let domain_id = engine.domain_id().to_string();
        let root_pub = engine.server_root_pubkey();
        let server_kp = Arc::new(astmora_identity::NodeKeypair::from_secret_bytes(
            *engine.store().server_key().ed25519_secret_bytes(),
            *engine.store().server_key().x25519_secret_bytes(),
        ));

        let relay = match relay_bind {
            Some(addr) => Some(
                RelayServer::bind(addr, &domain_id, root_pub)
                    .await
                    .map_err(|e| ServerError::InvalidInput(e.to_string()))?,
            ),
            None => None,
        };
        let relay_addr = relay.as_ref().map(RelayServer::local_addr);

        let mut final_relays = advertised_relays;
        if final_relays.is_empty()
            && let Some(addr) = relay_addr
        {
            final_relays.push(addr);
        }

        // Built-in Server-side Connector so unregistered service assets (host_node_id == None, e.g. Server-local MySQL/Redis)
        // can be reached securely via the exact same PeerLink + Ed25519 Ticket pipeline!
        let server_connector = PeerLinkEndpoint::bind(
            "0.0.0.0:0".parse().unwrap(),
            server_kp,
            &domain_id,
            root_pub,
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .map(Arc::new)
        .map_err(|e| ServerError::InvalidInput(e.to_string()))?;

        let connector_loop_ep = server_connector.clone();
        let connector_task = tokio::spawn(async move {
            while let Some(accepted) = connector_loop_ep.accept().await {
                tokio::spawn(async move {
                    while let Some((hdr, mut stream)) = accepted.link.accept_stream().await {
                        if let StreamKind::PortForward { host, proto, port } = hdr.stream {
                            if !accepted.permissions.allows_target(&host, proto, port) {
                                warn!(%host, port, "Server connector blocked unauthorized target");
                                continue;
                            }
                            tokio::spawn(async move {
                                if let Ok(mut target) =
                                    TcpStream::connect((host.as_str(), port)).await
                                {
                                    let _ = target.set_nodelay(true);
                                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut target)
                                        .await;
                                }
                            });
                        }
                    }
                });
            }
        });

        let hub = ControlHub::new_with_cluster(
            engine,
            final_relays.clone(),
            Some(server_connector),
            cluster_cfg,
        );
        let app = build_router(hub.clone());
        let listener = TcpListener::bind(http_bind)
            .await
            .map_err(|e| ServerError::InvalidInput(e.to_string()))?;
        let http_addr = listener
            .local_addr()
            .map_err(|e| ServerError::InvalidInput(e.to_string()))?;

        let http_task = tokio::spawn(async move {
            use axum::serve::ListenerExt as _;
            let listener = listener.tap_io(|stream| {
                let _ = stream.set_nodelay(true);
            });
            if let Err(e) = axum::serve(listener, app).await {
                warn!("control HTTP server exited: {e}");
            }
        });

        let mut tasks = vec![http_task, connector_task];
        let mut console_addr = None;
        if let Some(c_bind) = console_bind
            && c_bind != http_bind
        {
            let c_listener = TcpListener::bind(c_bind)
                .await
                .map_err(|e| ServerError::InvalidInput(format!("bind console {c_bind}: {e}")))?;
            let bound = c_listener
                .local_addr()
                .map_err(|e| ServerError::InvalidInput(e.to_string()))?;
            let c_app = build_router(hub.clone());
            let c_task = tokio::spawn(async move {
                use axum::serve::ListenerExt as _;
                let c_listener = c_listener.tap_io(|stream| {
                    let _ = stream.set_nodelay(true);
                });
                if let Err(e) = axum::serve(c_listener, c_app).await {
                    warn!("console HTTP server exited: {e}");
                }
            });
            console_addr = Some(bound);
            tasks.push(c_task);
        }
        let mut bound_http_addrs = vec![http_addr];
        if let Some(bound) = console_addr {
            bound_http_addrs.push(bound);
        }
        for compat_bind in compat_binds {
            if bound_http_addrs.contains(&compat_bind)
                || compat_bind == http_bind
                || Some(compat_bind) == console_bind
            {
                continue;
            }
            let compat_listener = TcpListener::bind(compat_bind)
                .await
                .map_err(|e| ServerError::InvalidInput(format!("bind compat {compat_bind}: {e}")))?;
            let compat_bound = compat_listener
                .local_addr()
                .map_err(|e| ServerError::InvalidInput(e.to_string()))?;
            bound_http_addrs.push(compat_bound);
            let compat_app = build_router(hub.clone());
            let compat_task = tokio::spawn(async move {
                use axum::serve::ListenerExt as _;
                let compat_listener = compat_listener.tap_io(|stream| {
                    let _ = stream.set_nodelay(true);
                });
                if let Err(e) = axum::serve(compat_listener, compat_app).await {
                    warn!("compat HTTP server exited: {e}");
                }
            });
            tasks.push(compat_task);
            info!(%compat_bound, "listening on legacy compatibility HTTP/WS port");
        }
        hub.set_bound_ports(http_addr.port(), console_addr.map(|a| a.port()));
        if let Some(cluster_task) = spawn_cluster_coordinator(hub.clone()) {
            tasks.push(cluster_task);
        }
        if let Some(relay_probe_task) = spawn_relay_health_monitor(hub.clone(), final_relays) {
            tasks.push(relay_probe_task);
        }

        info!(
            %http_addr,
            ?console_addr,
            ?relay_addr,
            cluster_role = hub.cluster().role().as_str(),
            cluster_peers = hub.cluster().server_urls().len(),
            "Astmora Link personal server started"
        );

        Ok(Self {
            http_addr,
            console_addr,
            relay_addr,
            hub,
            relay,
            tasks,
        })
    }

    pub fn shutdown(self) {
        #[cfg(feature = "gateway")]
        self.hub.gateway_manager().shutdown();
        for t in self.tasks {
            t.abort();
        }
        if let Some(r) = self.relay {
            r.shutdown();
        }
    }
}

pub fn build_router(hub: Arc<ControlHub>) -> Router {
    let base = Router::new()
        .route("/", get(serve_console_index))
        .route("/favicon.svg", get(serve_console_favicon))
        .route("/favicon.ico", get(serve_console_favicon_ico))
        .route("/manifest.webmanifest", get(serve_console_manifest))
        .route("/assets/{*path}", get(serve_console_asset))
        .route("/api/v1/health", get(api_health))
        .route("/api/v1/releases/summary", get(api_releases_summary))
        .route("/api/v1/cluster/status", get(api_cluster_status))
        .route("/api/v1/cluster/snapshot", get(api_cluster_snapshot))
        .route("/api/v1/auth/login", post(api_login))
        .route("/api/v1/nodes/join", post(api_join_node))
        .route("/api/v1/assets", get(api_list_assets))
        .route("/api/v1/topology", get(api_get_topology))
        .route("/api/v1/assets/external", post(api_register_external_asset))
        .route(
            "/api/v1/assets/{asset_id}",
            patch(api_update_asset)
                .put(api_update_asset)
                .delete(api_delete_asset),
        )
        .route("/api/v1/keys", post(api_create_key))
        .route("/api/v1/keys/{key_id}/revoke", post(api_revoke_key))
        .route("/api/v1/groups", get(api_list_groups).post(api_create_group))
        .route(
            "/api/v1/groups/{group_id}",
            patch(api_update_group).delete(api_delete_group),
        )
        .route(
            "/api/v1/groups/{group_id}/assets",
            post(api_attach_group_asset),
        )
        .route(
            "/api/v1/groups/{group_id}/assets/{asset_id}",
            delete(api_detach_group_asset),
        )
        .route("/api/v1/assets/{asset_id}/groups", put(api_set_asset_groups))
        .route("/api/v1/rules", post(api_create_rule))
        .route("/api/v1/audit", get(api_list_audit))
        .route("/api/v1/assets/{asset_id}/invoke", post(api_invoke_asset))
        .route("/api/v1/assets/{asset_id}/rdp", get(api_download_rdp))
        .route(
            "/api/v1/assets/{asset_id}/acp/agents",
            get(api_list_asset_acp_agents),
        )
        .route(
            "/api/v1/assets/{asset_id}/acp/probe",
            post(api_probe_asset_acp),
        )
        .route(
            "/api/v1/assets/{asset_id}/acp/close",
            post(api_close_asset_acp),
        )
        .route("/ws/v1/assets/{asset_id}/acp", get(ws_asset_acp_upgrade))
        .route("/ws/v1/assets/{asset_id}/stream", get(ws_asset_stream_upgrade))
        .route("/ws/v1/control", get(ws_control_upgrade))
        .with_state(hub.clone());

    #[cfg(feature = "ops")]
    let merged = {
        let ops_state = astmora_ops::OpsState::new(hub.clone());
        base.merge(astmora_ops::build_ops_router(ops_state.clone()))
            .merge(crate::ops_bridge::build_local_bridge_router(ops_state))
    };
    #[cfg(not(feature = "ops"))]
    let merged = base;

    #[cfg(feature = "gateway")]
    let merged = merged
        .merge(astmora_gateway::build_gateway_router(hub.gateway_manager()))
        .route(
            "/api/v1/cluster/peerlink-tunnel",
            get(api_cluster_peerlink_tunnel).with_state(hub.clone()),
        );

    merged.layer(axum::middleware::from_fn_with_state(
        hub,
        standby_fence_middleware,
    ))
}

#[cfg(feature = "gateway")]
#[derive(Deserialize)]
struct ClusterPeerLinkTunnelQuery {
    owner: String,
    node: String,
    host: String,
    port: u16,
}

#[cfg(feature = "gateway")]
async fn api_cluster_peerlink_tunnel(
    State(hub): State<Arc<ControlHub>>,
    Query(q): Query<ClusterPeerLinkTunnelQuery>,
    req: axum::extract::Request,
) -> axum::response::Response {
    let token = req
        .headers()
        .get(CLUSTER_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !hub.cluster().verify_cluster_token(token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok": false, "error": "invalid cluster token"})),
        )
            .into_response();
    }
    let mut peer_io = match astmora_gateway::GatewayBackend::dial_peerlink_tcp(
        hub.as_ref(),
        &q.owner,
        &q.node,
        &q.host,
        q.port,
    )
    .await
    {
        Ok(io) => io,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"ok": false, "error": e.to_string()})),
            )
                .into_response();
        }
    };
    let on_upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        if let Ok(upgraded) = on_upgrade.await {
            let mut io = hyper_util::rt::TokioIo::new(upgraded);
            let _ = tokio::io::copy_bidirectional(&mut io, &mut peer_io).await;
        }
    });
    axum::http::Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "upgrade")
        .header(header::UPGRADE, "astmora-tunnel")
        .body(axum::body::Body::empty())
        .unwrap()
}

async fn standby_fence_middleware(
    State(hub): State<Arc<ControlHub>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if hub.cluster().is_active() {
        return next.run(req).await;
    }
    let path = req.uri().path();
    if path == "/"
        || path == "/favicon.svg"
        || path == "/favicon.ico"
        || path == "/manifest.webmanifest"
        || path.starts_with("/assets/")
        || path == "/api/v1/health"
        || path == "/api/v1/releases/summary"
        || path.starts_with("/api/v1/cluster/")
    {
        return next.run(req).await;
    }
    let active_url = hub.cluster().active_server_url();
    let mut resp = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({
            "ok": false,
            "error": "standby",
            "role": "standby",
            "active_server_url": active_url,
            "server_urls": hub.cluster().server_urls(),
        })),
    )
        .into_response();
    if let Some(ref active) = active_url
        && let Ok(val) = axum::http::HeaderValue::from_str(active)
    {
        resp.headers_mut().insert("x-astmora-active-server", val);
    }
    resp
}

async fn serve_console_index(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Some(upstream) = hub.console_upstream() {
        return proxy_console_upstream(&hub.console_http, &upstream, "/", &headers).await;
    }
    Json(json!({
        "ok": true,
        "service": "moralink-server",
        "role": "server",
        "web_console": false,
        "hint": "Web UI is served exclusively by moralink-console (configure --console-upstream on moralink-server or open local moralink-console web)"
    }))
    .into_response()
}

async fn serve_console_favicon(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Some(upstream) = hub.console_upstream() {
        return proxy_console_upstream(&hub.console_http, &upstream, "/favicon.svg", &headers).await;
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn serve_console_favicon_ico(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Some(upstream) = hub.console_upstream() {
        return proxy_console_upstream(&hub.console_http, &upstream, "/favicon.ico", &headers).await;
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn serve_console_manifest(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Some(upstream) = hub.console_upstream() {
        return proxy_console_upstream(
            &hub.console_http,
            &upstream,
            "/manifest.webmanifest",
            &headers,
        )
        .await;
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn serve_console_asset(
    State(hub): State<Arc<ControlHub>>,
    Path(path): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    if path.contains("..") || path.contains('\\') || path.contains('?') || path.contains('#') {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if let Some(upstream) = hub.console_upstream() {
        return proxy_console_upstream(
            &hub.console_http,
            &upstream,
            &format!("/assets/{path}"),
            &headers,
        )
        .await;
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn proxy_console_upstream(
    client: &reqwest::Client,
    upstream: &str,
    path: &str,
    req_headers: &HeaderMap,
) -> axum::response::Response {
    let url = format!("{upstream}{path}");
    let mut rb = client.get(&url);
    for h in [header::ACCEPT_ENCODING, header::IF_NONE_MATCH, header::ACCEPT] {
        if let Some(val) = req_headers.get(&h)
            && let Ok(s) = val.to_str()
        {
            rb = rb.header(h.as_str(), s);
        }
    }
    let resp = match rb.send().await {
        Ok(r) => r,
        Err(e) => {
            warn!(%url, err = %e, "console upstream unreachable");
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "error": format!("Web console upstream ({upstream}) unreachable: {e}"),
                })),
            )
                .into_response();
        }
    };
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out_headers = HeaderMap::new();
    for h in [
        header::CONTENT_TYPE,
        header::CONTENT_ENCODING,
        header::CACHE_CONTROL,
        header::ETAG,
        header::VARY,
    ] {
        if let Some(val) = resp.headers().get(h.as_str())
            && let Ok(hv) = axum::http::HeaderValue::from_bytes(val.as_bytes())
        {
            out_headers.insert(h, hv);
        }
    }
    let body = resp.bytes().await.unwrap_or_default();
    (status, out_headers, body).into_response()
}

async fn api_health(State(hub): State<Arc<ControlHub>>) -> Json<Value> {
    let (domain_id, root_pub, overlay_cidr) = {
        let eng = hub.engine();
        (
            eng.domain_id().to_string(),
            eng.server_root_pubkey(),
            eng.overlay_cidr().to_string(),
        )
    };
    let online_nodes = hub.online_count();
    Json(json!({
        "ok": true,
        "bundle_id": astmora_identity::APP_BUNDLE_ID,
        "domain_id": domain_id,
        "overlay_cidr": overlay_cidr,
        "server_root_pubkey": root_pub,
        "relay_addrs": hub.relay_addrs(),
        "online_nodes": online_nodes,
        "role": hub.cluster().role().as_str(),
        "service_port": hub.http_port(),
        "console_port": hub.console_port(),
        "console_url": hub.console_url(),
        "active_server_url": hub.cluster().active_server_url(),
        "server_urls": hub.cluster().server_urls(),
        "cluster_servers": hub.cluster().peers_snapshot(online_nodes),
        "app_version_name": astmora_control_proto::app_version_name(),
        "app_version_code": astmora_control_proto::app_version_code(),
        "releases_base_url": resolved_releases_base_url(),
    }))
}

fn resolved_releases_base_url() -> String {
    if let Ok(env_url) = std::env::var("MORALINK_RELEASES_URL") {
        let trimmed = env_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    astmora_control_proto::default_releases_base_url()
        .trim()
        .trim_end_matches('/')
        .to_string()
}

fn releases_proxy_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

async fn fetch_releases_summary_from(url: &str) -> axum::response::Response {
    let resp = match releases_proxy_client().get(url).send().await {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                [(header::CACHE_CONTROL, "no-store".to_string())],
                Json(json!({
                    "ok": false,
                    "error": format!("failed to fetch releases summary: {e}"),
                })),
            )
                .into_response();
        }
    };
    if !resp.status().is_success() {
        return (
            StatusCode::BAD_GATEWAY,
            [(header::CACHE_CONTROL, "no-store".to_string())],
            Json(json!({
                "ok": false,
                "error": format!("release center returned HTTP {}", resp.status().as_u16()),
            })),
        )
            .into_response();
    }
    match resp.json::<Value>().await {
        Ok(payload) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store".to_string())],
            Json(payload),
        )
            .into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            [(header::CACHE_CONTROL, "no-store".to_string())],
            Json(json!({
                "ok": false,
                "error": format!("invalid release center JSON payload: {e}"),
            })),
        )
            .into_response(),
    }
}

/// Server-side proxy for `{MORALINK_RELEASES_URL}/api/v1/apps/moralink` so the HTTPS Server
/// Console can query latest MoraLink releases without hitting browser Mixed Content or CORS.
async fn api_releases_summary() -> axum::response::Response {
    let base = resolved_releases_base_url();
    if base.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::CACHE_CONTROL, "no-store".to_string())],
            Json(json!({
                "ok": false,
                "error": "release center URL is not configured (set MORALINK_RELEASES_URL)",
            })),
        )
            .into_response();
    }
    let url = format!("{base}/api/v1/apps/moralink");
    fetch_releases_summary_from(&url).await
}

async fn api_cluster_status(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> Result<Json<ClusterStatusPayload>, StatusCode> {
    let token = headers
        .get(CLUSTER_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !hub.cluster().verify_cluster_token(token) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let (domain_id, root_pub, db_fingerprint) = {
        let eng = hub.engine();
        let fp = match eng.store().state_fingerprint() {
            Ok(fp) => fp,
            Err(e) => {
                warn!("api_cluster_status state_fingerprint() failed: {e}");
                String::new()
            }
        };
        (
            eng.domain_id().to_string(),
            eng.server_root_pubkey().to_base64(),
            fp,
        )
    };
    let priority = hub
        .cluster()
        .config()
        .map(|c| c.self_priority())
        .unwrap_or(0);
    Ok(Json(ClusterStatusPayload {
        ok: true,
        self_url: hub.cluster().self_url().unwrap_or_default(),
        priority,
        role: hub.cluster().role().as_str().to_string(),
        active_server_url: hub.cluster().active_server_url(),
        domain_id,
        server_root_pubkey: root_pub,
        db_fingerprint,
        online_nodes: hub.online_count(),
        last_sync_ts: hub.cluster().last_sync_ts(),
    }))
}

async fn api_cluster_snapshot(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let token = headers
        .get(CLUSTER_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !hub.cluster().verify_cluster_token(token) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let exported = {
        let eng = hub.engine();
        eng.store().export_snapshot_bytes()
    };
    match exported {
        Ok((bytes, hash)) => (
            [
                (
                    header::CONTENT_TYPE,
                    "application/octet-stream".to_string(),
                ),
                (header::CACHE_CONTROL, "no-store".to_string()),
            ],
            [("x-snapshot-blake3", hash)],
            bytes,
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_login(
    State(hub): State<Arc<ControlHub>>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<astmora_control_proto::LoginResponse>, ApiErr> {
    // 1. Short critical section: load account metadata, then immediately drop the global Mutex
    //    before running CPU-intensive Argon2 verification on Tokio's blocking threadpool.
    let account = {
        let eng = hub.engine();
        eng.begin_password_login(&req.username)?
    };
    let password = req.password.clone();
    let password_hash = account.password_hash.clone();
    let verified = tokio::task::spawn_blocking(move || {
        crate::store::verify_password(&password, &password_hash)
    })
    .await
    .map_err(|_| ServerError::InvalidCredentials)?;
    if !verified {
        return Err(ServerError::InvalidCredentials.into());
    }
    let now = unix_now_secs();
    let resp = hub
        .engine()
        .complete_password_login(&account, &req.label, now)?;
    Ok(Json(resp))
}

async fn api_join_node(
    State(hub): State<Arc<ControlHub>>,
    Json(req): Json<JoinNodeRequest>,
) -> Result<Json<astmora_control_proto::JoinNodeResponse>, ApiErr> {
    let now = unix_now_secs();
    let resp = hub.engine().join_node(&req, now)?;
    Ok(Json(resp))
}

async fn api_list_assets(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> Result<Json<Vec<astmora_control_proto::AssetSummary>>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let mut assets = hub.engine().list_visible_assets(&raw_key, now)?;
    let online_meta: HashMap<NodeId, (bool, Vec<String>, Vec<Value>)> = hub
        .online_nodes
        .read()
        .unwrap()
        .iter()
        .map(|(&nid, n)| {
            (
                nid,
                (
                    n.advertise_exit,
                    n.advertise_routes.clone(),
                    n.acp_agents.clone(),
                ),
            )
        })
        .collect();
    for a in &mut assets {
        if let Some(nid) = a.host_node_id {
            if let Some((adv, routes, acp)) = online_meta.get(&nid) {
                a.online = true;
                if a.is_primary_node {
                    a.advertise_exit = *adv;
                    a.advertise_routes = routes.clone();
                    a.acp_agents = acp.clone();
                }
            } else {
                a.online = false;
                a.acp_agents.clear();
            }
        } else {
            a.online = true;
        }
    }
    Ok(Json(assets))
}

async fn api_get_topology(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let (domain_id, is_login_key, assets, node_last_seen, groups_with_assets, all_rules) = {
        let eng = hub.engine();
        let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
        if key.kind == AccessKeyKind::Join {
            return Err(ServerError::WrongAccessKeyKind {
                expected: "login or share",
            }
            .into());
        }
        let assets = eng.list_visible_assets(&raw_key, now)?;
        let mut last_seen_map: HashMap<NodeId, i64> = HashMap::new();
        for a in &assets {
            if let Some(nid) = a.host_node_id
                && !last_seen_map.contains_key(&nid)
                && let Ok(Some(rec)) = eng.store().get_node(&nid)
            {
                last_seen_map.insert(nid, rec.last_seen_at);
            }
        }
        let groups_with_assets = eng
            .store()
            .list_groups_with_assets_by_owner(&account.id)?;
        let rules = eng.store().list_enabled_link_rules()?;
        (
            eng.domain_id().to_string(),
            key.kind == AccessKeyKind::Login,
            assets,
            last_seen_map,
            groups_with_assets,
            rules,
        )
    };

    let online_snapshot: HashMap<NodeId, (Vec<EndpointCandidate>, bool, Vec<String>)> = hub
        .online_nodes
        .read()
        .unwrap()
        .iter()
        .map(|(&nid, n)| {
            (
                nid,
                (
                    n.endpoints.clone(),
                    n.advertise_exit,
                    n.advertise_routes.clone(),
                ),
            )
        })
        .collect();

    let mut visible_asset_ids = std::collections::HashSet::new();
    let mut visible_node_ids = std::collections::HashSet::new();
    let mut nodes_json = Vec::new();
    let mut services_json = Vec::new();

    for a in assets {
        visible_asset_ids.insert(a.id.clone());
        if a.is_primary_node
            && let Some(nid) = a.host_node_id
        {
            visible_node_ids.insert(nid);
            let (online, endpoints, advertise_exit, advertise_routes) =
                match online_snapshot.get(&nid) {
                    Some((eps, adv, routes)) => (true, eps.clone(), *adv, routes.clone()),
                    None => (false, Vec::new(), a.advertise_exit, a.advertise_routes.clone()),
                };
            let mut lan_ips = Vec::new();
            let mut public_ips = Vec::new();
            let endpoints_json: Vec<Value> = endpoints
                .iter()
                .map(|ep| {
                    let kind_str = match ep.kind {
                        EndpointKind::Lan => {
                            lan_ips.push(ep.addr.to_string());
                            "lan"
                        }
                        EndpointKind::PublicIpv4 | EndpointKind::PublicIpv6 => {
                            public_ips.push(ep.addr.to_string());
                            "public"
                        }
                        EndpointKind::Mapped => {
                            public_ips.push(ep.addr.to_string());
                            "reflexive"
                        }
                    };
                    json!({
                        "addr": ep.addr.to_string(),
                        "kind": kind_str,
                    })
                })
                .collect();
            nodes_json.push(json!({
                "asset_id": a.id,
                "node_id": nid.to_string(),
                "node_code": a.host_node_code.map(|c| c.formatted()),
                "name": a.name,
                "alias": a.alias,
                "kind": a.kind.as_str(),
                "platform": a.host_platform.map(|p| p.as_str()),
                "virtual_ip": a.virtual_ip,
                "online": online,
                "advertise_exit": advertise_exit,
                "advertise_routes": advertise_routes,
                "last_seen_at": node_last_seen.get(&nid).copied().unwrap_or(0),
                "endpoints": endpoints_json,
                "lan_ips": lan_ips,
                "public_ips": public_ips,
                "groups": a.groups,
            }));
        } else {
            let online = match a.host_node_id {
                Some(nid) => online_snapshot.contains_key(&nid),
                None => true,
            };
            services_json.push(json!({
                "asset_id": a.id,
                "name": a.name,
                "alias": a.alias,
                "kind": a.kind.as_str(),
                "host_node_id": a.host_node_id.map(|n| n.to_string()),
                "target_host": a.target_host,
                "target_port": a.target_port,
                "online": online,
                "groups": a.groups,
            }));
        }
    }

    let mut visible_group_ids = std::collections::HashSet::new();
    let mut groups_json = Vec::new();
    for (grp, member_ids) in groups_with_assets {
        let filtered_members: Vec<String> = member_ids
            .into_iter()
            .filter(|aid| visible_asset_ids.contains(aid))
            .collect();
        if !is_login_key && filtered_members.is_empty() {
            continue;
        }
        visible_group_ids.insert(grp.id.clone());
        groups_json.push(json!({
            "id": grp.id,
            "name": grp.name,
            "topology": grp.topology.as_str(),
            "color": grp.color,
            "description": grp.description,
            "sort_order": grp.sort_order,
            "asset_ids": filtered_members,
            "asset_count": filtered_members.len(),
            "created_at": grp.created_at,
        }));
    }

    let rules_json: Vec<Value> = all_rules
        .into_iter()
        .filter(|r| {
            let src_ok = match &r.src {
                LinkPrincipal::Node(n) => visible_node_ids.contains(n),
                LinkPrincipal::Group(g) => visible_group_ids.contains(g),
            };
            let dst_ok = match &r.dst {
                LinkDestination::Node(n) => visible_node_ids.contains(n),
                LinkDestination::Asset(a) => visible_asset_ids.contains(a),
                LinkDestination::Group(g) => visible_group_ids.contains(g),
            };
            src_ok && dst_ok
        })
        .map(|r| {
            json!({
                "id": r.id,
                "priority": r.priority,
                "src": r.src,
                "dst": r.dst,
                "direction": r.direction.as_str(),
                "effect": r.effect.as_str(),
            })
        })
        .collect();

    let relay_addrs: Vec<String> = hub
        .relay_addrs()
        .into_iter()
        .map(|a| a.to_string())
        .collect();
    let online_visible = nodes_json
        .iter()
        .filter(|n| n.get("online").and_then(Value::as_bool).unwrap_or(false))
        .count();
    let hub_meta = json!({
        "domain_id": domain_id,
        "relay_addrs": relay_addrs,
        "online_nodes": online_visible,
    });

    Ok(Json(json!({
        "ok": true,
        "hub": hub_meta,
        "control_plane": hub_meta,
        "nodes": nodes_json,
        "services": services_json,
        "groups": groups_json,
        "rules": rules_json,
    })))
}

#[derive(Deserialize)]
struct RegisterExternalAssetBody {
    #[serde(default)]
    connector_node_id: Option<NodeId>,
    kind: AssetKind,
    name: String,
    #[serde(default)]
    alias: String,
    #[serde(default)]
    target_host: Option<String>,
    #[serde(default)]
    target_port: Option<u16>,
    #[serde(default = "default_tcp")]
    target_proto: PortProtocol,
    #[serde(default)]
    actions: Vec<ActionSpec>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    group_ids: Vec<String>,
    #[serde(default)]
    ops_config: Option<Value>,
}

fn default_tcp() -> PortProtocol {
    PortProtocol::Tcp
}

async fn api_register_external_asset(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Json(body): Json<RegisterExternalAssetBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let validated_group_ids = eng.validate_owned_group_ids(&account.id, &body.group_ids)?;
    let asset = eng.register_external_asset(
        &account.id,
        body.connector_node_id,
        body.kind,
        &body.name,
        &body.alias,
        body.target_host.as_deref(),
        body.target_port,
        body.target_proto,
        &body.actions,
        &body.tags,
        now,
    )?;
    if let Some(ops_cfg) = body.ops_config
        && ops_cfg.is_object()
        && let Ok(raw_json) = serde_json::to_string(&ops_cfg)
    {
        let _ = eng.store().upsert_asset_ops_config(&asset.id, &raw_json, now);
    }
    let attached_group_ids = if !validated_group_ids.is_empty() {
        eng.set_asset_groups(
            &account.id,
            &asset.id,
            &validated_group_ids,
            &Capability::all(),
            now,
        )?
    } else {
        Vec::new()
    };
    Ok(Json(json!({
        "id": asset.id,
        "name": asset.name,
        "kind": asset.kind,
        "host_node_id": asset.host_node_id,
        "target_host": asset.target_host,
        "target_port": asset.target_port,
        "group_ids": attached_group_ids,
    })))
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct UpdateAssetBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    target_host: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    target_port: Option<Option<u16>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    connector_node_id: Option<Option<String>>,
}

async fn api_update_asset(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path(asset_id): Path<String>,
    Json(body): Json<UpdateAssetBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let connector_arg: Option<Option<NodeId>> = match body.connector_node_id {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(None)
            } else {
                let parsed = trimmed
                    .parse::<NodeId>()
                    .map_err(|_| ServerError::InvalidInput(format!("无效的代理节点 ID: {trimmed}")))?;
                Some(Some(parsed))
            }
        }
    };
    let (owner_id, updated) = {
        let eng = hub.engine();
        let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
        if key.kind != AccessKeyKind::Login {
            return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
        }
        let host_arg = body.target_host.as_ref().map(|opt| opt.as_deref());
        let updated = eng.update_asset(
            &account.id,
            &asset_id,
            body.name.as_deref(),
            body.alias.as_deref(),
            body.tags.as_deref(),
            host_arg,
            body.target_port,
            connector_arg,
            now,
        )?;
        (account.id, updated)
    };
    hub.broadcast_owner_catalog(&owner_id);
    Ok(Json(json!({
        "ok": true,
        "asset": {
            "id": updated.id,
            "name": updated.name,
            "alias": updated.alias,
            "kind": updated.kind.as_str(),
            "is_primary_node": updated.is_primary_node,
            "host_node_id": updated.host_node_id.map(|n| n.to_string()),
            "target_host": updated.target_host,
            "target_port": updated.target_port,
            "tags": updated.tags,
        }
    })))
}

#[derive(Deserialize, Default)]
struct DeleteAssetQuery {
    #[serde(default)]
    force: bool,
}

async fn api_delete_asset(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path(asset_id): Path<String>,
    Query(query): Query<DeleteAssetQuery>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let (owner_id, deleted, deleted_node_id) = {
        let eng = hub.engine();
        let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
        if key.kind != AccessKeyKind::Login {
            return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
        }
        let Some(existing) = eng.store().get_asset(&asset_id)? else {
            return Err(ServerError::AssetNotFound(asset_id.clone()).into());
        };
        if existing.owner_id != account.id {
            return Err(ServerError::AssetNotFound(asset_id.clone()).into());
        }
        if existing.is_primary_node
            && let Some(nid) = existing.host_node_id
            && hub.is_node_online(&nid)
            && !query.force
        {
            return Err(ServerError::Conflict(
                "该设备当前在线，请先在设备端停止/解绑节点，或勾选「强制移除在线节点」".into(),
            )
            .into());
        }
        let (deleted, deleted_node_id) = eng.delete_asset(&account.id, &asset_id, now)?;
        (account.id, deleted, deleted_node_id)
    };

    if let Some(nid) = deleted_node_id {
        // Evict live WS connection (dropping ws_tx closes the control session cleanly).
        let _ = hub.online_nodes.write().unwrap().remove(&nid);
        hub.broadcast_revoke(RevokePush {
            target: astmora_identity::RevokeTarget::Node(nid),
            reason: format!("asset `{}` ({}) deleted by owner", deleted.name, deleted.id),
            ts: now,
        })
        .await;
    }
    hub.broadcast_revoke(RevokePush {
        target: astmora_identity::RevokeTarget::Asset(deleted.id.clone()),
        reason: format!("asset `{}` ({}) deleted by owner", deleted.name, deleted.id),
        ts: now,
    })
    .await;
    hub.broadcast_owner_catalog(&owner_id);

    Ok(Json(json!({
        "ok": true,
        "deleted_asset_id": deleted.id,
        "deleted_node_id": deleted_node_id.map(|n| n.to_string()),
        "name": deleted.name,
    })))
}

#[derive(Deserialize)]
struct CreateKeyBody {
    kind: AccessKeyKind,
    #[serde(default)]
    label: String,
    #[serde(default)]
    scope_group_id: Option<String>,
    #[serde(default)]
    scope_asset_ids: Option<Vec<String>>,
    #[serde(default = "astmora_identity::Capability::all")]
    caps_mask: CapabilitySet,
    #[serde(default)]
    max_uses: Option<i64>,
    #[serde(default)]
    expires_at: Option<i64>,
}

async fn api_create_key(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Json(body): Json<CreateKeyBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let (rec, secret) = eng.create_access_key(
        body.kind,
        &account.id,
        &body.label,
        body.scope_group_id.as_deref(),
        body.scope_asset_ids.as_deref(),
        &body.caps_mask,
        body.max_uses,
        body.expires_at,
        now,
    )?;
    Ok(Json(json!({
        "key_id": rec.id,
        "kind": rec.kind,
        "access_key": secret,
    })))
}

#[derive(Deserialize, Default)]
struct RevokeBody {
    #[serde(default)]
    reason: String,
}

async fn api_revoke_key(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path(key_id): Path<String>,
    body: Option<Json<RevokeBody>>,
) -> Result<Json<RevokePush>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let reason = body
        .map(|b| b.0.reason)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "revoked by owner".into());
    let push = {
        let eng = hub.engine();
        let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
        if key.kind != AccessKeyKind::Login {
            return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
        }
        eng.revoke_access_key_for_account(&account.id, &key_id, &reason, now)?
    };
    hub.broadcast_revoke(push.clone()).await;
    Ok(Json(push))
}

fn group_record_to_json(grp: &crate::store::GroupRecord, asset_ids: &[String]) -> Value {
    json!({
        "id": grp.id,
        "name": grp.name,
        "topology": grp.topology.as_str(),
        "color": grp.color,
        "description": grp.description,
        "sort_order": grp.sort_order,
        "asset_ids": asset_ids,
        "asset_count": asset_ids.len(),
        "created_at": grp.created_at,
    })
}

async fn api_list_groups(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind == AccessKeyKind::Join {
        return Err(ServerError::WrongAccessKeyKind {
            expected: "login or share",
        }
        .into());
    }
    let visible_assets = eng.list_visible_assets(&raw_key, now)?;
    let visible_asset_ids: HashSet<String> = visible_assets.into_iter().map(|a| a.id).collect();
    let is_login_key = key.kind == AccessKeyKind::Login;
    let groups_with_assets = eng
        .store()
        .list_groups_with_assets_by_owner(&account.id)?;
    let mut groups_json = Vec::with_capacity(groups_with_assets.len());
    for (grp, member_ids) in groups_with_assets {
        let filtered_members: Vec<String> = member_ids
            .into_iter()
            .filter(|aid| visible_asset_ids.contains(aid))
            .collect();
        if !is_login_key && filtered_members.is_empty() {
            continue;
        }
        groups_json.push(group_record_to_json(&grp, &filtered_members));
    }
    Ok(Json(json!({
        "ok": true,
        "groups": groups_json,
    })))
}

#[derive(Deserialize)]
struct CreateGroupBody {
    name: String,
    #[serde(default = "default_isolated")]
    topology: GroupTopology,
    #[serde(default = "astmora_identity::Capability::all")]
    default_caps: CapabilitySet,
    #[serde(default)]
    color: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    sort_order: i64,
    #[serde(default)]
    asset_ids: Vec<String>,
}

fn default_isolated() -> GroupTopology {
    GroupTopology::Isolated
}

async fn api_create_group(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Json(body): Json<CreateGroupBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let validated_asset_ids = eng.validate_owned_asset_ids(&account.id, &body.asset_ids)?;
    let grp = eng.create_group_with_meta(
        &account.id,
        &body.name,
        body.topology,
        &body.default_caps,
        &body.color,
        &body.description,
        body.sort_order,
        now,
    )?;
    if !validated_asset_ids.is_empty() {
        eng.attach_assets_to_group_owned(
            &account.id,
            &grp.id,
            &validated_asset_ids,
            &body.default_caps,
            now,
        )?;
    }
    let attached_ids: Vec<String> = eng
        .store()
        .list_groups_with_assets_by_owner(&account.id)?
        .into_iter()
        .find(|(g, _)| g.id == grp.id)
        .map(|(_, ids)| ids)
        .unwrap_or_default();
    Ok(Json(group_record_to_json(&grp, &attached_ids)))
}

#[derive(Deserialize)]
struct UpdateGroupBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    topology: Option<GroupTopology>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    sort_order: Option<i64>,
}

async fn api_update_group(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Json(body): Json<UpdateGroupBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let grp = eng.update_group(
        &account.id,
        &group_id,
        body.name.as_deref(),
        body.topology,
        body.color.as_deref(),
        body.description.as_deref(),
        body.sort_order,
        now,
    )?;
    let member_ids: Vec<String> = eng
        .store()
        .list_groups_with_assets_by_owner(&account.id)?
        .into_iter()
        .find(|(g, _)| g.id == grp.id)
        .map(|(_, ids)| ids)
        .unwrap_or_default();
    Ok(Json(group_record_to_json(&grp, &member_ids)))
}

async fn api_delete_group(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let (deleted, revoke_pushes) = {
        let eng = hub.engine();
        let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
        if key.kind != AccessKeyKind::Login {
            return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
        }
        eng.delete_group(&account.id, &group_id, now)?
    };
    let revoked_keys = revoke_pushes.len();
    for push in revoke_pushes {
        hub.broadcast_revoke(push).await;
    }
    Ok(Json(json!({
        "ok": true,
        "id": deleted.id,
        "name": deleted.name,
        "revoked_keys": revoked_keys,
    })))
}

#[derive(Deserialize)]
struct AttachGroupAssetBody {
    #[serde(default)]
    asset_id: Option<String>,
    #[serde(default)]
    asset_ids: Vec<String>,
    #[serde(default = "astmora_identity::Capability::all")]
    caps_mask: CapabilitySet,
}

async fn api_attach_group_asset(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path(group_id): Path<String>,
    Json(body): Json<AttachGroupAssetBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let mut ids = body.asset_ids;
    if let Some(single) = body.asset_id
        && !single.trim().is_empty()
    {
        ids.push(single);
    }
    if ids.is_empty() {
        return Err(ServerError::InvalidInput("请至少提供一个资产 ID".into()).into());
    }
    let attached = eng.attach_assets_to_group_owned(
        &account.id,
        &group_id,
        &ids,
        &body.caps_mask,
        now,
    )?;
    Ok(Json(json!({ "ok": true, "attached": attached })))
}

async fn api_detach_group_asset(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path((group_id, asset_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    eng.detach_asset_from_group(&account.id, &group_id, &asset_id, now)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct SetAssetGroupsBody {
    #[serde(default)]
    group_ids: Vec<String>,
}

async fn api_set_asset_groups(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Path(asset_id): Path<String>,
    Json(body): Json<SetAssetGroupsBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let group_ids = eng.set_asset_groups(
        &account.id,
        &asset_id,
        &body.group_ids,
        &Capability::all(),
        now,
    )?;
    let group_names: Vec<String> = eng
        .store()
        .list_groups_for_asset(&asset_id)?
        .into_iter()
        .map(|(g, _)| g.name)
        .collect();
    Ok(Json(json!({
        "ok": true,
        "asset_id": asset_id,
        "group_ids": group_ids,
        "groups": group_names,
    })))
}

#[derive(Deserialize)]
struct CreateRuleBody {
    #[serde(default = "default_prio")]
    priority: i32,
    src: LinkPrincipal,
    dst: LinkDestination,
    #[serde(default = "default_one_way")]
    direction: LinkDirection,
    caps: CapabilitySet,
    #[serde(default)]
    targets: Vec<TargetRule>,
    #[serde(default = "default_allow")]
    effect: RuleEffect,
}

fn default_prio() -> i32 {
    100
}
fn default_one_way() -> LinkDirection {
    LinkDirection::OneWay
}
fn default_allow() -> RuleEffect {
    RuleEffect::Allow
}

async fn api_create_rule(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Json(body): Json<CreateRuleBody>,
) -> Result<Json<astmora_control_proto::LinkRule>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let rule = eng.add_link_rule_owned(
        &account.id,
        body.priority,
        body.src,
        body.dst,
        body.direction,
        body.caps,
        body.targets,
        body.effect,
    )?;
    Ok(Json(rule))
}

#[derive(Serialize)]
struct AuditRowDto {
    id: i64,
    ts: i64,
    event: String,
    actor_id: Option<String>,
    key_id: Option<String>,
    src_node_id: Option<String>,
    dst_node_id: Option<String>,
    asset_id: Option<String>,
    detail: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AuditQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    asset_id: Option<String>,
    event: Option<String>,
    /// Inclusive lower bound on the event `ts` (unix seconds).
    since: Option<i64>,
    /// Inclusive upper bound on the event `ts` (unix seconds).
    until: Option<i64>,
}

async fn api_list_audit(
    State(hub): State<Arc<ControlHub>>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Result<Json<Vec<AuditRowDto>>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let eng = hub.engine();
    let (key, account) = eng.authenticate_access_key(&raw_key, now)?;
    if key.kind != AccessKeyKind::Login {
        return Err(ServerError::WrongAccessKeyKind { expected: "login" }.into());
    }
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);
    let offset = query.offset.unwrap_or(0).max(0);
    let rows = eng
        .store()
        .list_audit_logs_filtered(
            Some(&account.id),
            limit,
            offset,
            query.asset_id.as_deref(),
            query.event.as_deref(),
            query.since,
            query.until,
        )?
        .into_iter()
        .map(|r| AuditRowDto {
            id: r.id,
            ts: r.ts,
            event: r.event,
            actor_id: r.actor_id,
            key_id: r.key_id,
            src_node_id: r.src_node_id,
            dst_node_id: r.dst_node_id,
            asset_id: r.asset_id,
            detail: r.detail,
        })
        .collect();
    Ok(Json(rows))
}

#[derive(Debug, Deserialize)]
struct InvokeBody {
    action: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    virtual_display: Option<i32>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    ai: bool,
}

fn audit_console_action(action: &str) -> bool {
    !matches!(
        action,
        "screen.capture"
            | "node.status"
            | "clipboard.get"
            | "ui.snapshot"
            | "ui.screen"
            | "ui.capture"
            | "device.status"
            | "desktop.status"
            | "virtual.list"
            | "android.apps"
            | "android.virtual.list"
            | "android.shell.status"
            | "fs.list"
            | "fs.read"
            | "fs.read_bytes"
            | "fs.glob"
            | "fs.grep"
    )
}

/// Relays one Web-console action to the online host node over the control channel.
/// Screenshot and clipboard bodies stay in the response and are not written to the audit log.
async fn api_invoke_asset(
    State(hub): State<Arc<ControlHub>>,
    Path(asset_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<InvokeBody>,
) -> Result<Json<ActionInvokeResponse>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let timeout_ms = body.timeout_ms.unwrap_or(20_000).clamp(500, 120_000);
    let now = unix_now_secs();
    let auth = {
        let eng = hub.engine();
        eng.authorize_console_invoke(&raw_key, &asset_id, &body.action, now)?
    };
    let request_id = Uuid::now_v7().simple().to_string();
    let (tx, rx) = oneshot::channel();
    let conn_id = {
        let nodes = hub.online_nodes.read().unwrap();
        let Some(node) = nodes.get(&auth.node_id) else {
            return Ok(Json(ActionInvokeResponse {
                request_id,
                ok: false,
                result: None,
                error: Some("目标节点不在线".into()),
                duration_ms: 0,
            }));
        };
        hub.console_waiters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                request_id.clone(),
                ConsoleWaiter {
                    conn_id: node.conn_id,
                    tx,
                },
            );
        let sent = node.ws_tx.send(ServerToClient::ConsoleInvoke {
            request_id: request_id.clone(),
            asset_id: asset_id.clone(),
            action: body.action.clone(),
            params: body.params,
            virtual_display: body.virtual_display,
            timeout_ms,
            granted_caps: auth.granted_caps.clone(),
            ai: body.ai,
        });
        if sent.is_err() {
            hub.console_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id);
            return Ok(Json(ActionInvokeResponse {
                request_id,
                ok: false,
                result: None,
                error: Some("目标节点不在线".into()),
                duration_ms: 0,
            }));
        }
        node.conn_id
    };
    let _ = conn_id;

    let response = match tokio::time::timeout(Duration::from_millis(timeout_ms + 2_000), rx).await {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => ActionInvokeResponse {
            request_id: request_id.clone(),
            ok: false,
            result: None,
            error: Some("remote control request was cancelled".into()),
            duration_ms: timeout_ms,
        },
        Err(_) => {
            hub.console_waiters
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&request_id);
            ActionInvokeResponse {
                request_id: request_id.clone(),
                ok: false,
                result: None,
                error: Some("节点执行超时".into()),
                duration_ms: timeout_ms,
            }
        }
    };

    if audit_console_action(&body.action) {
        let detail = format!(
            "{} {}",
            body.action,
            if response.ok { "ok" } else { "failed" }
        );
        let eng = hub.engine();
        let _ = eng.store().record_audit(
            unix_now_secs(),
            "console.invoke",
            Some(&auth.account_id),
            Some(&auth.key_id),
            None,
            Some(&auth.node_id),
            Some(&asset_id),
            Some(&auth.granted_caps),
            Some(&detail),
        );
    }
    Ok(Json(response))
}

#[derive(Debug, Default, Deserialize)]
struct AcpAgentsQuery {
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    ai: bool,
}

async fn api_list_asset_acp_agents(
    State(hub): State<Arc<ControlHub>>,
    Path(asset_id): Path<String>,
    Query(query): Query<AcpAgentsQuery>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let auth = {
        let eng = hub.engine();
        eng.authorize_console_acp(&raw_key, &asset_id, Capability::Observe, now)?
    };
    let Some(cached) = hub.online_node_acp_agents(&auth.node_id) else {
        return Ok(Json(json!({
            "ok": true,
            "asset_id": asset_id,
            "online": false,
            "agents": [],
        })));
    };
    if query.refresh {
        match hub
            .probe_node_acp(
                &auth.node_id,
                None,
                true,
                auth.granted_caps,
                query.ai,
                Duration::from_secs(12),
            )
            .await
        {
            Ok(reply) => {
                if let Some(err) = reply.error {
                    return Ok(Json(json!({
                        "ok": false,
                        "asset_id": asset_id,
                        "online": true,
                        "error": err,
                        "agents": cached,
                    })));
                }
                let agents = if reply.acp_agents.is_empty() {
                    hub.online_node_acp_agents(&auth.node_id).unwrap_or(cached)
                } else {
                    reply.acp_agents
                };
                return Ok(Json(json!({
                    "ok": true,
                    "asset_id": asset_id,
                    "online": true,
                    "agents": agents,
                })));
            }
            Err(err) => {
                return Ok(Json(json!({
                    "ok": false,
                    "asset_id": asset_id,
                    "online": true,
                    "error": err,
                    "agents": cached,
                })));
            }
        }
    }
    Ok(Json(json!({
        "ok": true,
        "asset_id": asset_id,
        "online": true,
        "agents": cached,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct AcpProbeBody {
    #[serde(default)]
    acp_agent: Option<String>,
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    ai: bool,
}

async fn api_probe_asset_acp(
    State(hub): State<Arc<ControlHub>>,
    Path(asset_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<AcpProbeBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let auth = {
        let eng = hub.engine();
        eng.authorize_console_acp(&raw_key, &asset_id, Capability::Observe, now)?
    };
    let target_agent = body
        .acp_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    match hub
        .probe_node_acp(
            &auth.node_id,
            target_agent,
            body.refresh,
            auth.granted_caps,
            body.ai,
            Duration::from_secs(25),
        )
        .await
    {
        Ok(reply) => {
            if let Some(err) = reply.error {
                return Ok(Json(json!({
                    "ok": false,
                    "error": err,
                    "agent": reply.agent,
                    "agents": reply.acp_agents,
                })));
            }
            let agents = if reply.acp_agents.is_empty() {
                hub.online_node_acp_agents(&auth.node_id)
                    .unwrap_or_default()
            } else {
                reply.acp_agents
            };
            Ok(Json(json!({
                "ok": true,
                "agent": reply.agent,
                "agents": agents,
            })))
        }
        Err(err) => Ok(Json(json!({
            "ok": false,
            "error": err,
        }))),
    }
}

#[derive(Debug, Deserialize)]
struct AcpCloseBody {
    agent_id: String,
    window_id: String,
}

async fn api_close_asset_acp(
    State(hub): State<Arc<ControlHub>>,
    Path(asset_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<AcpCloseBody>,
) -> Result<Json<Value>, ApiErr> {
    let raw_key = extract_bearer(&headers)?;
    let now = unix_now_secs();
    let auth = {
        let eng = hub.engine();
        eng.authorize_console_acp(&raw_key, &asset_id, Capability::Exec, now)?
    };
    let sent = {
        let nodes = hub.online_nodes.read().unwrap();
        nodes.get(&auth.node_id).is_some_and(|node| {
            node.ws_tx
                .send(ServerToClient::AcpSessionClose {
                    agent_id: body.agent_id.clone(),
                    window_id: body.window_id.clone(),
                })
                .is_ok()
        })
    };
    Ok(Json(json!({ "ok": true, "delivered": sent })))
}

async fn ws_asset_acp_upgrade(
    State(hub): State<Arc<ControlHub>>,
    Path(asset_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Result<impl IntoResponse, ApiErr> {
    let raw_key = query
        .get("token")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| extract_bearer(&headers).ok())
        .ok_or(ServerError::InvalidAccessKey)?;
    let ai = query
        .get("ai")
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
    let now = unix_now_secs();
    let auth = {
        let eng = hub.engine();
        eng.authorize_console_acp(&raw_key, &asset_id, Capability::Exec, now)?
    };
    let ws = ws.map_err(|e| ServerError::InvalidInput(e.to_string()))?;
    Ok(ws.on_upgrade(move |socket| handle_asset_acp_ws(socket, hub, asset_id, auth, ai)))
}

async fn handle_asset_acp_ws(
    socket: WebSocket,
    hub: Arc<ControlHub>,
    asset_id: String,
    auth: crate::engine::ConsoleInvokeAuth,
    ai: bool,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        while let Some(val) = out_rx.recv().await {
            if let Ok(text) = serde_json::to_string(&val)
                && ws_tx.send(Message::Text(text.into())).await.is_err()
            {
                break;
            }
        }
    });

    {
        let eng = hub.engine();
        let _ = eng.store().record_audit(
            unix_now_secs(),
            "console.acp.connect",
            Some(&auth.account_id),
            Some(&auth.key_id),
            None,
            Some(&auth.node_id),
            Some(&asset_id),
            Some(&auth.granted_caps),
            Some(if ai { "ai=true" } else { "ai=false" }),
        );
    }

    let initial_agents = hub.online_node_acp_agents(&auth.node_id);
    let _ = out_tx.send(json!({
        "type": "ready",
        "assetId": asset_id,
        "online": initial_agents.is_some(),
        "agents": initial_agents.unwrap_or_default(),
    }));

    let client_ws_id = hub.next_conn.fetch_add(1, Ordering::Relaxed);
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<String>();
    let mut owned_turns: HashSet<String> = HashSet::new();
    let mut stepdown_rx = hub.stepdown_rx();

    loop {
        let frame = tokio::select! {
            _ = stepdown_rx.changed() => break,
            Some(done_tid) = done_rx.recv() => {
                owned_turns.remove(&done_tid);
                continue;
            }
            next = ws_rx.next() => match next {
                Some(Ok(f)) => f,
                _ => break,
            }
        };
        let Message::Text(text) = frame else {
            if matches!(frame, Message::Close(_)) {
                break;
            }
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let kind = val.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "ping" => {
                let _ = out_tx.send(json!({ "type": "pong" }));
            }
            "acp_turn_start" => {
                let turn_id = val
                    .get("turnId")
                    .or_else(|| val.get("turn_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("acp-turn-{}", Uuid::now_v7().simple()));
                let request = val.get("request").cloned().unwrap_or(Value::Null);
                let acp_agent_label = request
                    .get("acp_agent")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();

                enum TurnStartOutcome {
                    Started,
                    Collision,
                    Offline,
                }

                let start_outcome = {
                    let nodes = hub.online_nodes.read().unwrap();
                    if let Some(node) = nodes.get(&auth.node_id) {
                        let inserted = {
                            let mut turns =
                                hub.acp_turns.lock().unwrap_or_else(|e| e.into_inner());
                            match turns.entry(turn_id.clone()) {
                                std::collections::hash_map::Entry::Occupied(_) => false,
                                std::collections::hash_map::Entry::Vacant(slot) => {
                                    slot.insert(ActiveAcpTurn {
                                        conn_id: node.conn_id,
                                        node_id: auth.node_id,
                                        owner_ws_id: client_ws_id,
                                        out_tx: out_tx.clone(),
                                        done_tx: done_tx.clone(),
                                    });
                                    true
                                }
                            }
                        };
                        if !inserted {
                            TurnStartOutcome::Collision
                        } else {
                            let ok = node
                                .ws_tx
                                .send(ServerToClient::AcpTurnStart {
                                    turn_id: turn_id.clone(),
                                    request,
                                    granted_caps: auth.granted_caps.clone(),
                                    ai,
                                })
                                .is_ok();
                            if !ok {
                                let mut turns =
                                    hub.acp_turns.lock().unwrap_or_else(|e| e.into_inner());
                                if turns
                                    .get(&turn_id)
                                    .is_some_and(|t| t.owner_ws_id == client_ws_id)
                                {
                                    turns.remove(&turn_id);
                                }
                                TurnStartOutcome::Offline
                            } else {
                                TurnStartOutcome::Started
                            }
                        }
                    } else {
                        TurnStartOutcome::Offline
                    }
                };

                match start_outcome {
                    TurnStartOutcome::Started => {
                        owned_turns.insert(turn_id);
                        let eng = hub.engine();
                        let _ = eng.store().record_audit(
                            unix_now_secs(),
                            "console.acp.turn",
                            Some(&auth.account_id),
                            Some(&auth.key_id),
                            None,
                            Some(&auth.node_id),
                            Some(&asset_id),
                            Some(&auth.granted_caps),
                            Some(&format!("acp_agent={acp_agent_label}")),
                        );
                    }
                    TurnStartOutcome::Collision => {
                        let _ = out_tx.send(json!({
                            "type": "acp_turn_done",
                            "turnId": turn_id,
                            "ok": false,
                            "error": "turnId is already active",
                        }));
                    }
                    TurnStartOutcome::Offline => {
                        let _ = out_tx.send(json!({
                            "type": "acp_turn_done",
                            "turnId": turn_id,
                            "ok": false,
                            "error": "目标节点不在线",
                        }));
                    }
                }
            }
            "acp_turn_cancel" => {
                let turn_id = val
                    .get("turnId")
                    .or_else(|| val.get("turn_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_owned();
                if !turn_id.is_empty() && owned_turns.contains(&turn_id) {
                    let target_conn_id = {
                        let guard = hub.acp_turns.lock().unwrap_or_else(|e| e.into_inner());
                        guard
                            .get(&turn_id)
                            .filter(|t| t.owner_ws_id == client_ws_id && t.node_id == auth.node_id)
                            .map(|t| t.conn_id)
                    };
                    if let Some(turn_conn_id) = target_conn_id {
                        let nodes = hub.online_nodes.read().unwrap();
                        if let Some(node) = nodes.get(&auth.node_id)
                            && node.conn_id == turn_conn_id
                        {
                            let _ = node.ws_tx.send(ServerToClient::AcpTurnCancel { turn_id });
                        }
                    }
                }
            }
            "acp_session_close" => {
                let agent_id = val
                    .get("agentId")
                    .or_else(|| val.get("agent_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let window_id = val
                    .get("windowId")
                    .or_else(|| val.get("window_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if !agent_id.is_empty() && !window_id.is_empty() {
                    let nodes = hub.online_nodes.read().unwrap();
                    if let Some(node) = nodes.get(&auth.node_id) {
                        let _ = node.ws_tx.send(ServerToClient::AcpSessionClose {
                            agent_id,
                            window_id,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    // Cancel any still-inflight remote turns owned by this disconnected client WS.
    let stale_turns: Vec<(String, u64)> = {
        let mut guard = hub.acp_turns.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = Vec::new();
        for tid in owned_turns {
            if guard
                .get(&tid)
                .is_some_and(|t| t.owner_ws_id == client_ws_id && t.node_id == auth.node_id)
                && let Some(turn) = guard.remove(&tid)
            {
                removed.push((tid, turn.conn_id));
            }
        }
        removed
    };
    if !stale_turns.is_empty() {
        let nodes = hub.online_nodes.read().unwrap();
        if let Some(node) = nodes.get(&auth.node_id) {
            for (turn_id, turn_conn_id) in stale_turns {
                if node.conn_id == turn_conn_id {
                    let _ = node.ws_tx.send(ServerToClient::AcpTurnCancel { turn_id });
                }
            }
        }
    }

    drop(out_tx);
    let _ = writer.await;
}

/// Generates a standard Microsoft `.rdp` connection file (`GET /api/v1/assets/{asset_id}/rdp`)
/// so any pure Web browser on Windows/macOS/Linux can 1-click launch system `mstsc.exe` / RDP.
async fn api_download_rdp(
    State(hub): State<Arc<ControlHub>>,
    Path(asset_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<axum::response::Response, ApiErr> {
    let raw_key = query
        .get("token")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| extract_bearer(&headers).ok())
        .ok_or(ServerError::InvalidAccessKey)?;

    let now = unix_now_secs();
    let info = hub.engine().authorize_console_rdp(&raw_key, &asset_id, now)?;

    let host = query
        .get("host")
        .map(|s| sanitize_rdp_field(s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| sanitize_rdp_field(&info.default_host));
    let mut port = query
        .get("port")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(info.default_port);
    let mut username = query
        .get("username")
        .map(|s| sanitize_rdp_field(s))
        .filter(|s| !s.is_empty());
    let mut domain = query
        .get("domain")
        .map(|s| sanitize_rdp_field(s))
        .filter(|s| !s.is_empty());
    let mut cred_id = query
        .get("credential_id")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Merge saved asset RDP defaults & optional saved credential vault entry (username + domain).
    #[cfg(feature = "ops")]
    {
        let eng = hub.engine();
        if let Ok((account, _)) = eng.authorize_console_ops_account(&raw_key, now) {
            if let Ok(raw_cfg) = eng.store().get_asset_ops_config(&asset_id) {
                let parsed = astmora_ops::AssetOpsConfig::parse_or_default(raw_cfg.as_deref());
                if let Some(rdp_cfg) = parsed.rdp {
                    if !query.contains_key("port") && rdp_cfg.port > 0 {
                        port = rdp_cfg.port;
                    }
                    if username.is_none() && !rdp_cfg.username.trim().is_empty() {
                        username = Some(sanitize_rdp_field(&rdp_cfg.username));
                    }
                    if domain.is_none() && !rdp_cfg.domain.trim().is_empty() {
                        domain = Some(sanitize_rdp_field(&rdp_cfg.domain));
                    }
                    if cred_id.is_none() {
                        cred_id = rdp_cfg.credential_id.filter(|s| !s.trim().is_empty());
                    }
                }
            }
            if let Some(cid) = cred_id.as_deref()
                && let Ok(Some(rec)) = eng.store().get_ops_credential(&account.id, cid)
            {
                if username.is_none() && !rec.username.trim().is_empty() {
                    username = Some(sanitize_rdp_field(&rec.username));
                }
                if domain.is_none()
                    && let Ok(sec) = serde_json::from_str::<astmora_ops::OpsCredentialSecret>(&rec.secret_json)
                    && let Some(dom) = sec.domain.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    domain = Some(sanitize_rdp_field(dom));
                }
            }
        }
    }
    let _ = cred_id;

    let fullscreen = query
        .get("fullscreen")
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"));

    let mut lines = vec![
        format!("full address:s:{host}:{port}"),
        "prompt for credentials:i:1".to_string(),
        "administrative session:i:0".to_string(),
        format!("screen mode id:i:{}", if fullscreen { 2 } else { 1 }),
        "desktopwidth:i:1440".to_string(),
        "desktopheight:i:900".to_string(),
        "use multimon:i:0".to_string(),
        "dynamic resolution:i:1".to_string(),
        "smart sizing:i:1".to_string(),
        "audiomode:i:0".to_string(),
        "redirectclipboard:i:1".to_string(),
        "authentication level:i:2".to_string(),
        "negotiate security layer:i:1".to_string(),
        "enablecredsspsupport:i:1".to_string(),
    ];
    if let Some(user) = username {
        let full_user = match domain {
            Some(dom) if !user.contains('\\') && !user.contains('@') => format!("{dom}\\{user}"),
            _ => user,
        };
        lines.push(format!("username:s:{full_user}"));
    }
    let body = format!("{}\r\n", lines.join("\r\n"));

    let safe_filename: String = info
        .asset_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let filename = if safe_filename.is_empty() {
        "moralink-remote.rdp".to_string()
    } else {
        format!("{safe_filename}.rdp")
    };
    let disposition = format!("attachment; filename=\"{filename}\"");

    Ok((
        [
            (header::CONTENT_TYPE, "application/x-rdp; charset=utf-8".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response())
}

fn sanitize_rdp_field(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '\r' && *c != '\n')
        .collect::<String>()
        .trim()
        .to_string()
}

/// Zero-codec WebSocket streaming bridge for external Web browsers (`GET /ws/v1/assets/{asset_id}/stream`).
///
/// Authenticates the caller's personal access key, mints a loopback-target-locked Ed25519 ticket,
/// dials the target node over encrypted `PeerLink Ch2 (PortForward -> 127.0.0.1:<moradesk_port>)`,
/// and transparently relays MoraDesk binary video/audio/input frames & JSON control messages.
async fn ws_asset_stream_upgrade(
    State(hub): State<Arc<ControlHub>>,
    Path(asset_id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Result<impl IntoResponse, ApiErr> {
    let raw_key = query
        .get("token")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| extract_bearer(&headers).ok())
        .ok_or(ServerError::InvalidAccessKey)?;

    let requested_port = query
        .get("bridge_port")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p >= 1024);

    let session_id = rand::rngs::OsRng.next_u64();
    let now = unix_now_secs();
    let stream_grant = hub.engine().authorize_console_stream(
        &raw_key,
        &asset_id,
        requested_port,
        session_id,
        now,
    )?;

    let ws = ws.map_err(|e| ServerError::InvalidInput(e.to_string()))?;
    Ok(ws.on_upgrade(move |socket| handle_asset_stream_ws(socket, hub, stream_grant, query)))
}

async fn handle_asset_stream_ws(
    mut client_ws: WebSocket,
    hub: Arc<ControlHub>,
    stream_grant: crate::engine::ConsoleStreamGrant,
    query: HashMap<String, String>,
) {
    let bridge_port = stream_grant.bridge_port;
    let grant = stream_grant.grant;
    let dst_node_id = grant.dst_node_id;

    let _ = client_ws
        .send(Message::Text(
            json!({ "t": "status", "message": "正在经由 Link 加密隧道连接目标节点串流桥…" })
                .to_string()
                .into(),
        ))
        .await;

    let is_online = hub.online_nodes.read().unwrap().contains_key(&dst_node_id);
    if !is_online {
        send_stream_ws_error(&mut client_ws, "目标节点当前不在线，无法建立远控串流").await;
        return;
    }

    let relay_addrs = hub.relay_addrs();
    let direct_candidates = hub.server_dial_candidates(&dst_node_id);

    let hint = ServerToClient::IncomingHint {
        session_id: grant.session_id,
        src_node_id: hub.server_keypair().node_id(),
        src_ed25519_pub: hub.server_keypair().ed25519_public(),
        src_x25519_pub: hub.server_keypair().x25519_public(),
        src_endpoints: Vec::new(),
        relay_addrs: relay_addrs.clone(),
        relay_ticket: grant.signed_relay_ticket.clone(),
    };
    hub.send_incoming_hint(
        &dst_node_id,
        hint,
        grant.session_id,
        relay_addrs.first().copied(),
        &grant.signed_relay_ticket,
        Vec::new(),
    )
    .await;

    // Brief yield so the node's WS push handler can pre-bind the relay if direct UDP is behind NAT.
    tokio::time::sleep(Duration::from_millis(25)).await;

    let server_kp = hub.server_keypair();
    let link = match PeerLink::connect(ConnectConfig {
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
        idle_timeout: Some(Duration::from_secs(600)),
    })
    .await
    {
        Ok(l) => l,
        Err(e) => {
            warn!(%dst_node_id, "server stream bridge PeerLink::connect failed: {e}");
            send_stream_ws_error(&mut client_ws, &format!("与目标节点建立加密隧道失败: {e}")).await;
            return;
        }
    };

    let hdr = StreamHeader {
        stream: StreamKind::PortForward {
            host: "127.0.0.1".into(),
            proto: PortProtocol::Tcp,
            port: bridge_port,
        },
    };
    let peer_stream = match link.open_stream(hdr).await {
        Ok(s) => s,
        Err(e) => {
            link.close().await;
            send_stream_ws_error(&mut client_ws, &format!("打开流媒体加密通道失败: {e}")).await;
            return;
        }
    };

    let upstream_uri = build_upstream_stream_uri(bridge_port, &query);
    let upstream_ws = match tokio_tungstenite::client_async(&upstream_uri, peer_stream).await {
        Ok((ws, _)) => ws,
        Err(e) => {
            link.close().await;
            debug!(%dst_node_id, bridge_port, "upstream moralink WS handshake failed: {e}");
            send_stream_ws_error(
                &mut client_ws,
                &format!(
                    "目标节点未开启 MoraLink 实时远控引擎 (127.0.0.1:{bridge_port}: {e})，请确认目标节点非无头模式，或切换「轻量截屏点控」"
                ),
            )
            .await;
            return;
        }
    };

    info!(%dst_node_id, bridge_port, "Web streaming WS bridge live");

    let (mut c_tx, mut c_rx) = client_ws.split();
    let (mut u_tx, mut u_rx) = upstream_ws.split();

    // Priority-separated, drop-stale-video forwarding so public WAN browser jitter never clogs
    // PeerLink KCP/yamux streams or stalls mouse/keyboard input behind queued video bursts.
    let (c_ctrl_tx, mut c_ctrl_rx) = tokio::sync::mpsc::channel::<Message>(64);
    let (c_audio_tx, mut c_audio_rx) = tokio::sync::mpsc::channel::<Message>(8);
    let (c_video_tx, mut c_video_rx) = tokio::sync::mpsc::channel::<Message>(8);
    let (u_ctrl_tx, mut u_ctrl_rx) = tokio::sync::mpsc::channel::<TungMsg>(16);

    let c_to_u = async move {
        loop {
            let next_msg = tokio::select! {
                biased;
                Some(m) = u_ctrl_rx.recv() => Some(m),
                incoming = c_rx.next() => {
                    match incoming {
                        Some(Ok(Message::Text(t))) => Some(TungMsg::Text(t.to_string())),
                        Some(Ok(Message::Binary(b))) => Some(TungMsg::Binary(b.to_vec())),
                        Some(Ok(Message::Ping(p))) => Some(TungMsg::Ping(p.to_vec())),
                        Some(Ok(Message::Pong(p))) => Some(TungMsg::Pong(p.to_vec())),
                        Some(Ok(Message::Close(_))) => {
                            let _ = u_tx.send(TungMsg::Close(None)).await;
                            None
                        }
                        _ => None,
                    }
                }
            };
            let Some(mapped) = next_msg else { break };
            if u_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    let u_reader = async move {
        const WS_BIN_VIDEO: u8 = 0x01;
        const WS_BIN_AUDIO: u8 = 0x02;
        let mut wait_idr = false;
        let mut last_refresh: Option<std::time::Instant> = None;
        while let Some(Ok(msg)) = u_rx.next().await {
            match msg {
                TungMsg::Binary(b) if b.len() >= 2 && b[0] == WS_BIN_VIDEO => {
                    let is_idr = (b[1] & 0x01) != 0;
                    if wait_idr && !is_idr {
                        if last_refresh
                            .is_none_or(|t| t.elapsed() >= Duration::from_millis(650))
                        {
                            last_refresh = Some(std::time::Instant::now());
                            let _ = u_ctrl_tx.try_send(TungMsg::Text(r#"{"t":"refresh"}"#.into()));
                        }
                        continue;
                    }
                    match c_video_tx.try_send(Message::Binary(b.into())) {
                        Ok(()) => wait_idr = false,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                            wait_idr = true;
                            if last_refresh
                                .is_none_or(|t| t.elapsed() >= Duration::from_millis(650))
                            {
                                last_refresh = Some(std::time::Instant::now());
                                let _ =
                                    u_ctrl_tx.try_send(TungMsg::Text(r#"{"t":"refresh"}"#.into()));
                            }
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                TungMsg::Binary(b) if b.first() == Some(&WS_BIN_AUDIO) => {
                    if matches!(
                        c_audio_tx.try_send(Message::Binary(b.into())),
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_))
                    ) {
                        break;
                    }
                }
                TungMsg::Binary(b) => {
                    if c_ctrl_tx.send(Message::Binary(b.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Text(t) => {
                    if c_ctrl_tx.send(Message::Text(t.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Ping(p) => {
                    if c_ctrl_tx.send(Message::Ping(p.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Pong(p) => {
                    if c_ctrl_tx.send(Message::Pong(p.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Close(_) => {
                    let _ = c_ctrl_tx.send(Message::Close(None)).await;
                    break;
                }
                TungMsg::Frame(_) => continue,
            }
        }
    };

    let c_writer = async move {
        loop {
            let first = tokio::select! {
                biased;
                Some(m) = c_ctrl_rx.recv() => m,
                Some(a) = c_audio_rx.recv() => a,
                Some(v) = c_video_rx.recv() => v,
                else => break,
            };
            if c_tx.feed(first).await.is_err() {
                break;
            }
            let mut fed = 0usize;
            while fed < 8 {
                let next = if let Ok(m) = c_ctrl_rx.try_recv() {
                    Some(m)
                } else if let Ok(a) = c_audio_rx.try_recv() {
                    Some(a)
                } else {
                    None
                };
                let Some(m) = next else { break };
                if c_tx.feed(m).await.is_err() {
                    return;
                }
                fed += 1;
            }
            if c_tx.flush().await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        _ = c_to_u => {}
        _ = async {
            tokio::select! {
                _ = u_reader => {}
                _ = c_writer => {}
            }
        } => {}
    }

    link.close().await;
}

async fn send_stream_ws_error(ws: &mut WebSocket, message: &str) {
    let _ = ws
        .send(Message::Text(
            json!({ "t": "error", "fatal": true, "message": message })
                .to_string()
                .into(),
        ))
        .await;
    let _ = ws.close().await;
}

fn build_upstream_stream_uri(bridge_port: u16, query: &HashMap<String, String>) -> String {
    let mut parts = Vec::new();
    for key in [
        "fps",
        "bitrate_mbps",
        "audio_mode",
        "display",
        "virtual_display_mode",
        "virtual_displays",
        "auto_resolution",
        "window_w",
        "window_h",
        "stream_port",
        "is_android",
    ] {
        if let Some(val) = query.get(key)
            && !val.trim().is_empty()
        {
            parts.push(format!("{key}={}", encode_query_component(val.trim())));
        }
    }
    if parts.is_empty() {
        format!("ws://127.0.0.1:{bridge_port}/internal/ws/stream")
    } else {
        format!(
            "ws://127.0.0.1:{bridge_port}/internal/ws/stream?{}",
            parts.join("&")
        )
    }
}

fn encode_query_component(input: &str) -> String {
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

async fn ws_control_upgrade(
    ws: WebSocketUpgrade,
    State(hub): State<Arc<ControlHub>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_control_ws(socket, hub))
}

enum ServerWsOut {
    Json(ServerToClient),
    Pong(Vec<u8>),
}

async fn handle_control_ws(socket: WebSocket, hub: Arc<ControlHub>) {
    let (mut ws_sink, mut ws_stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerToClient>();
    let (pong_tx, mut pong_rx) = mpsc::unbounded_channel::<Vec<u8>>();

    let writer_task = tokio::spawn(async move {
        let mut last_catalog_hash: Option<[u8; 32]> = None;
        let mut pong_open = true;
        let mut out_open = true;
        while pong_open || out_open {
            let frame = tokio::select! {
                maybe_pong = pong_rx.recv(), if pong_open => match maybe_pong {
                    Some(p) => ServerWsOut::Pong(p),
                    None => {
                        pong_open = false;
                        continue;
                    }
                },
                maybe_msg = out_rx.recv(), if out_open => match maybe_msg {
                    Some(m) => ServerWsOut::Json(m),
                    None => {
                        out_open = false;
                        continue;
                    }
                },
            };
            match frame {
                ServerWsOut::Pong(p) => {
                    if ws_sink.send(Message::Pong(p.into())).await.is_err() {
                        break;
                    }
                }
                ServerWsOut::Json(msg) => {
                    let is_catalog = matches!(msg, ServerToClient::AssetCatalogSnapshot { .. });
                    if let Ok(text) = serde_json::to_string(&msg) {
                        // Deduplicate unchanged AssetCatalogSnapshot pushes (~90KB+) so periodic
                        // Heartbeats never saturate WAN TCP send buffers and head-of-line block
                        // time-critical IncomingHint / ConnectGrant control signals.
                        if is_catalog {
                            let h = *blake3::hash(text.as_bytes()).as_bytes();
                            if last_catalog_hash == Some(h) {
                                continue;
                            }
                            last_catalog_hash = Some(h);
                        }
                        if ws_sink.send(Message::Text(text.into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
        let _ = ws_sink.close().await;
    });

    let mut authed_node_id: Option<NodeId> = None;
    let mut authed_owner_id: Option<String> = None;
    let mut authed_ed25519 = None;
    let mut authed_x25519 = None;
    let mut authed_access_key: Option<String> = None;
    let mut authed_key_record: Option<crate::store::AccessKeyRecord> = None;
    let mut authed_conn_id: Option<u64> = None;
    let mut stepdown_rx = hub.stepdown_rx();

    loop {
        let frame = tokio::select! {
            _ = stepdown_rx.changed() => {
                debug!("closing WS control session due to cluster standby step-down");
                break;
            }
            next = ws_stream.next() => match next {
                Some(Ok(f)) => f,
                _ => break,
            }
        };
        let Message::Text(text) = frame else {
            match frame {
                Message::Ping(payload) => {
                    let _ = pong_tx.send(payload.to_vec());
                }
                Message::Close(_) => break,
                _ => {}
            }
            continue;
        };

        let msg: ClientToServer = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(e) => {
                debug!("malformed WS control frame: {e}");
                continue;
            }
        };

        match msg {
            ClientToServer::Authenticate {
                node_id,
                ed25519_pub,
                x25519_pub,
                access_key,
                timestamp,
                signature_b64,
            } => {
                if authed_node_id.is_some() {
                    let _ = out_tx.send(ServerToClient::ConnectDeny {
                        request_id: "auth".into(),
                        code: DenyCode::Unauthorized,
                        reason: "connection is already authenticated".into(),
                    });
                    continue;
                }
                let now = unix_now_secs();
                if ed25519_pub.node_id() != node_id || (now - timestamp).abs() > 120 {
                    let _ = out_tx.send(ServerToClient::ConnectDeny {
                        request_id: "auth".into(),
                        code: DenyCode::Unauthorized,
                        reason: "node_id or timestamp mismatch".into(),
                    });
                    break;
                }
                let sig_ok = B64
                    .decode(signature_b64.trim())
                    .ok()
                    .and_then(|b| <[u8; 64]>::try_from(b).ok())
                    .is_some_and(|sig| {
                        let challenge = ws_auth_challenge(&node_id, timestamp);
                        ed25519_pub
                            .verify(WS_AUTH_SIGN_DOMAIN, &challenge, &sig)
                            .is_ok()
                    });
                if !sig_ok {
                    let _ = out_tx.send(ServerToClient::ConnectDeny {
                        request_id: "auth".into(),
                        code: DenyCode::Unauthorized,
                        reason: "invalid Ed25519 handshake signature".into(),
                    });
                    break;
                }

                let auth_result = {
                    let eng = hub.engine();
                    if let Some(raw_key) = access_key.as_deref() {
                        eng.authenticate_access_key(raw_key, now)
                            .and_then(|(key_rec, acc)| {
                                if key_rec.kind == AccessKeyKind::Join {
                                    return Err(ServerError::WrongAccessKeyKind {
                                        expected: "login or share",
                                    });
                                }
                                let node = eng.store().ensure_controller_node(
                                    ed25519_pub,
                                    x25519_pub,
                                    &acc.id,
                                    "controller",
                                    Platform::Linux,
                                    now,
                                )?;
                                Ok((node, Some(key_rec)))
                            })
                    } else {
                        match eng.store().get_node(&node_id) {
                            Ok(Some(n)) if n.status == "active" => {
                                let _ = eng.store().update_node_last_seen(&node_id, now);
                                Ok((n, None))
                            }
                            Ok(Some(_)) => Err(ServerError::NodeDisabled(node_id.to_string())),
                            Ok(None) => Err(ServerError::NodeNotFound(node_id.to_string())),
                            Err(e) => Err(e),
                        }
                    }
                };

                match auth_result {
                    Ok((node_rec, key_rec)) => {
                        let (domain_id, root_pub, overlay_cidr) = {
                            let eng = hub.engine();
                            (
                                eng.domain_id().to_string(),
                                eng.server_root_pubkey(),
                                eng.overlay_cidr().to_string(),
                            )
                        };
                        let conn_id = hub.next_conn.fetch_add(1, Ordering::Relaxed);
                        hub.online_nodes.write().unwrap().insert(
                            node_id,
                            OnlineNode {
                                conn_id,
                                owner_id: node_rec.owner_id.clone(),
                                auth_key: key_rec.clone(),
                                ws_tx: out_tx.clone(),
                                endpoints: Vec::new(),
                                advertise_exit: node_rec.advertise_exit,
                                advertise_routes: node_rec.advertise_routes.clone(),
                                acp_agents: Vec::new(),
                            },
                        );
                        #[cfg(feature = "gateway")]
                        hub.gateway_peer_links.evict_node(&node_id);
                        authed_conn_id = Some(conn_id);
                        authed_node_id = Some(node_id);
                        authed_owner_id = Some(node_rec.owner_id.clone());
                        authed_ed25519 = Some(ed25519_pub);
                        authed_x25519 = Some(x25519_pub);
                        authed_access_key = access_key;
                        authed_key_record = key_rec;
                        let _ = out_tx.send(ServerToClient::Authenticated {
                            domain_id,
                            server_root_pubkey: root_pub,
                            virtual_ip: node_rec.virtual_ip,
                            overlay_cidr: Some(overlay_cidr),
                            relay_addrs: hub.relay_addrs(),
                            server_urls: hub.cluster().server_urls(),
                        });
                        hub.broadcast_owner_catalog(&node_rec.owner_id);
                    }
                    Err(e) => {
                        let _ = out_tx.send(ServerToClient::ConnectDeny {
                            request_id: "auth".into(),
                            code: e.deny_code(),
                            reason: e.to_string(),
                        });
                        break;
                    }
                }
            }
            ClientToServer::Heartbeat {
                endpoints,
                actions,
                advertise_exit,
                advertise_routes,
                acp_agents,
                ..
            } => {
                let (Some(nid), Some(my_conn_id)) = (authed_node_id, authed_conn_id) else {
                    continue;
                };
                let now = unix_now_secs();
                let sanitized_routes =
                    advertise_routes.as_ref().map(|r| sanitize_advertised_routes(r));
                let mut routing_changed = false;
                let is_current = {
                    let mut nodes = hub.online_nodes.write().unwrap();
                    if let Some(entry) = nodes.get_mut(&nid)
                        && entry.conn_id == my_conn_id
                    {
                        entry.endpoints = endpoints;
                        entry.acp_agents = acp_agents;
                        if let Some(adv) = advertise_exit
                            && entry.advertise_exit != adv
                        {
                            entry.advertise_exit = adv;
                            routing_changed = true;
                        }
                        if let Some(ref routes) = sanitized_routes
                            && entry.advertise_routes != *routes
                        {
                            entry.advertise_routes = routes.clone();
                            routing_changed = true;
                        }
                        true
                    } else {
                        false
                    }
                };
                if !is_current {
                    continue;
                }
                {
                    let eng = hub.engine();
                    let _ = eng.store().update_node_last_seen(&nid, now);
                    if let Some(adv) = advertise_exit {
                        let _ = eng.store().set_node_advertise_exit(&nid, adv);
                    }
                    if let Some(ref routes) = sanitized_routes {
                        let _ = eng.store().set_node_advertise_routes(&nid, routes);
                    }
                    if !actions.is_empty() {
                        let _ = eng.store().update_primary_asset_actions(&nid, &actions);
                    }
                }
                if routing_changed {
                    if let Some(owner_id) = authed_owner_id.as_deref() {
                        hub.broadcast_owner_catalog(owner_id);
                    }
                } else if let Some(owner_id) = authed_owner_id.as_deref()
                    && let Some(entries) = hub.build_owner_catalog_entries(owner_id)
                {
                    let assets = hub.filter_catalog_for_key(&entries, authed_key_record.as_ref());
                    let _ = out_tx.send(ServerToClient::AssetCatalogSnapshot { assets });
                }
            }
            ClientToServer::ConnectAssetRequest {
                request_id,
                session_id,
                asset_id,
                requested_caps,
                requested_targets,
            } => {
                let Some(src_node_id) = authed_node_id else {
                    continue;
                };
                let Some(raw_key) = authed_access_key.as_deref() else {
                    let _ = out_tx.send(ServerToClient::ConnectDeny {
                        request_id,
                        code: DenyCode::InvalidAccessKey,
                        reason: "controller access key required".into(),
                    });
                    continue;
                };
                let now = unix_now_secs();
                let grant_res = hub.engine().authorize_asset_connect(
                    raw_key,
                    src_node_id,
                    &asset_id,
                    &requested_caps,
                    &requested_targets,
                    session_id,
                    now,
                );
                match grant_res {
                    Ok(grant) => {
                        let relay_addrs = hub.relay_addrs();
                        let dst_endpoints = hub.node_endpoints(&grant.dst_node_id);
                        let src_endpoints = hub.node_endpoints(&src_node_id);
                        let src_addrs: Vec<SocketAddr> =
                            src_endpoints.iter().map(|e| e.addr).collect();
                        let hint = ServerToClient::IncomingHint {
                            session_id,
                            src_node_id,
                            src_ed25519_pub: authed_ed25519.unwrap(),
                            src_x25519_pub: authed_x25519.unwrap(),
                            src_endpoints,
                            relay_addrs: relay_addrs.clone(),
                            relay_ticket: grant.signed_relay_ticket.clone(),
                        };
                        hub.send_incoming_hint(
                            &grant.dst_node_id,
                            hint,
                            session_id,
                            relay_addrs.first().copied(),
                            &grant.signed_relay_ticket,
                            src_addrs,
                        )
                        .await;
                        let _ = out_tx.send(ServerToClient::ConnectGrant {
                            request_id,
                            session_id,
                            dst_node_id: grant.dst_node_id,
                            dst_ed25519_pub: grant.dst_ed25519_pub,
                            dst_x25519_pub: grant.dst_x25519_pub,
                            dst_endpoints,
                            relay_addrs,
                            ticket: grant.signed_ticket,
                            relay_ticket: grant.signed_relay_ticket,
                        });
                    }
                    Err(e) => {
                        let _ = out_tx.send(ServerToClient::ConnectDeny {
                            request_id,
                            code: e.deny_code(),
                            reason: e.to_string(),
                        });
                    }
                }
            }
            ClientToServer::ConnectNodeRequest {
                request_id,
                session_id,
                dst_node_id,
                target_asset_id,
                requested_caps,
                requested_targets,
            } => {
                let Some(src_node_id) = authed_node_id else {
                    continue;
                };
                let now = unix_now_secs();
                let grant_res = hub.engine().authorize_node_interconnect(
                    src_node_id,
                    dst_node_id,
                    target_asset_id.as_deref(),
                    &requested_caps,
                    &requested_targets,
                    session_id,
                    now,
                );
                match grant_res {
                    Ok(grant) => {
                        let relay_addrs = hub.relay_addrs();
                        let dst_endpoints = hub.node_endpoints(&grant.dst_node_id);
                        let src_endpoints = hub.node_endpoints(&src_node_id);
                        let src_addrs: Vec<SocketAddr> =
                            src_endpoints.iter().map(|e| e.addr).collect();
                        let hint = ServerToClient::IncomingHint {
                            session_id,
                            src_node_id,
                            src_ed25519_pub: authed_ed25519.unwrap(),
                            src_x25519_pub: authed_x25519.unwrap(),
                            src_endpoints,
                            relay_addrs: relay_addrs.clone(),
                            relay_ticket: grant.signed_relay_ticket.clone(),
                        };
                        hub.send_incoming_hint(
                            &grant.dst_node_id,
                            hint,
                            session_id,
                            relay_addrs.first().copied(),
                            &grant.signed_relay_ticket,
                            src_addrs,
                        )
                        .await;
                        let _ = out_tx.send(ServerToClient::ConnectGrant {
                            request_id,
                            session_id,
                            dst_node_id: grant.dst_node_id,
                            dst_ed25519_pub: grant.dst_ed25519_pub,
                            dst_x25519_pub: grant.dst_x25519_pub,
                            dst_endpoints,
                            relay_addrs,
                            ticket: grant.signed_ticket,
                            relay_ticket: grant.signed_relay_ticket,
                        });
                    }
                    Err(e) => {
                        let _ = out_tx.send(ServerToClient::ConnectDeny {
                            request_id,
                            code: e.deny_code(),
                            reason: e.to_string(),
                        });
                    }
                }
            }
            ClientToServer::ConsoleInvokeResult {
                request_id,
                response,
            } => {
                let Some(my_conn_id) = authed_conn_id else {
                    continue;
                };
                let waiter = {
                    let mut guard = hub
                        .console_waiters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if guard.get(&request_id).is_some_and(|w| w.conn_id == my_conn_id) {
                        guard.remove(&request_id)
                    } else {
                        None
                    }
                };
                if let Some(waiter) = waiter {
                    let _ = waiter.tx.send(response);
                }
            }
            ClientToServer::AcpCatalogUpdate { acp_agents } => {
                let (Some(nid), Some(my_conn_id)) = (authed_node_id, authed_conn_id) else {
                    continue;
                };
                hub.update_node_acp_agents(&nid, my_conn_id, acp_agents);
            }
            ClientToServer::AcpProbeResult {
                request_id,
                agent,
                acp_agents,
                error,
            } => {
                let (Some(nid), Some(my_conn_id)) = (authed_node_id, authed_conn_id) else {
                    continue;
                };
                if !acp_agents.is_empty() {
                    hub.update_node_acp_agents(&nid, my_conn_id, acp_agents.clone());
                } else if let Some(ref updated) = agent {
                    hub.upsert_node_acp_agent(&nid, my_conn_id, updated);
                }
                let waiter = {
                    let mut guard = hub
                        .acp_probe_waiters
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if guard.get(&request_id).is_some_and(|w| w.conn_id == my_conn_id) {
                        guard.remove(&request_id)
                    } else {
                        None
                    }
                };
                if let Some(waiter) = waiter {
                    let _ = waiter.tx.send(AcpProbeReply {
                        agent,
                        acp_agents,
                        error,
                    });
                }
            }
            ClientToServer::AcpEvent { turn_id, event } => {
                let (Some(nid), Some(my_conn_id)) = (authed_node_id, authed_conn_id) else {
                    continue;
                };
                let target_tx = {
                    let guard = hub.acp_turns.lock().unwrap_or_else(|e| e.into_inner());
                    guard
                        .get(&turn_id)
                        .filter(|turn| turn.node_id == nid && turn.conn_id == my_conn_id)
                        .map(|turn| turn.out_tx.clone())
                };
                if let Some(tx) = target_tx {
                    let _ = tx.send(json!({
                        "type": "acp_event",
                        "turnId": turn_id,
                        "event": event,
                    }));
                }
            }
            ClientToServer::AcpTurnDone {
                turn_id,
                ok,
                outcome,
                error,
                acp_agents,
            } => {
                let (Some(nid), Some(my_conn_id)) = (authed_node_id, authed_conn_id) else {
                    continue;
                };
                if !acp_agents.is_empty() {
                    hub.update_node_acp_agents(&nid, my_conn_id, acp_agents.clone());
                }
                let removed = {
                    let mut guard = hub.acp_turns.lock().unwrap_or_else(|e| e.into_inner());
                    if guard
                        .get(&turn_id)
                        .is_some_and(|t| t.node_id == nid && t.conn_id == my_conn_id)
                    {
                        guard.remove(&turn_id)
                    } else {
                        None
                    }
                };
                if let Some(turn) = removed {
                    let _ = turn.done_tx.send(turn_id.clone());
                    let _ = turn.out_tx.send(json!({
                        "type": "acp_turn_done",
                        "turnId": turn_id,
                        "ok": ok,
                        "outcome": outcome,
                        "error": error,
                        "agents": acp_agents,
                    }));
                }
            }
            ClientToServer::RenewRelayTicket {
                request_id,
                session_id,
                dst_node_id,
            } => {
                let Some(src_node_id) = authed_node_id else {
                    continue;
                };
                let now = unix_now_secs();
                match hub.engine().renew_relay_ticket(
                    authed_access_key.as_deref(),
                    src_node_id,
                    dst_node_id,
                    session_id,
                    0,
                    now,
                ) {
                    Ok(relay_ticket) => {
                        let _ = out_tx.send(ServerToClient::RenewRelayTicketResponse {
                            request_id,
                            relay_ticket,
                        });
                    }
                    Err(e) => {
                        let _ = out_tx.send(ServerToClient::ConnectDeny {
                            request_id,
                            code: e.deny_code(),
                            reason: e.to_string(),
                        });
                    }
                }
            }
        }
    }

    if let (Some(nid), Some(conn_id)) = (authed_node_id, authed_conn_id) {
        let mut removed = false;
        let mut nodes = hub.online_nodes.write().unwrap();
        if nodes.get(&nid).is_some_and(|node| node.conn_id == conn_id) {
            nodes.remove(&nid);
            removed = true;
        }
        drop(nodes);
        hub.fail_console_waiters(conn_id);
        if removed {
            #[cfg(feature = "gateway")]
            hub.gateway_peer_links.evict_node(&nid);
            if let Some(owner_id) = authed_owner_id.as_deref() {
                hub.broadcast_owner_catalog(owner_id);
            }
        }
    }
    drop(out_tx);
    drop(pong_tx);
    let mut writer_task = writer_task;
    if tokio::time::timeout(Duration::from_millis(200), &mut writer_task)
        .await
        .is_err()
    {
        writer_task.abort();
    }
}

fn extract_bearer(headers: &HeaderMap) -> Result<String, ApiErr> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(ServerError::InvalidAccessKey)?;
    Ok(raw.to_string())
}

struct ApiErr(ServerError);

impl From<ServerError> for ApiErr {
    fn from(value: ServerError) -> Self {
        Self(value)
    }
}

impl IntoResponse for ApiErr {
    fn into_response(self) -> axum::response::Response {
        let status = match &self.0 {
            ServerError::InvalidCredentials
            | ServerError::InvalidAccessKey
            | ServerError::WrongAccessKeyKind { .. } => StatusCode::UNAUTHORIZED,
            ServerError::AccountDisabled
            | ServerError::AccessDenied { .. }
            | ServerError::NodeDisabled(_)
            | ServerError::AssetDisabled(_) => StatusCode::FORBIDDEN,
            ServerError::NodeNotFound(_)
            | ServerError::AssetNotFound(_)
            | ServerError::GroupNotFound(_)
            | ServerError::AccessKeyNotFound(_) => StatusCode::NOT_FOUND,
            ServerError::Conflict(_) => StatusCode::CONFLICT,
            ServerError::InvalidInput(_) => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (
            status,
            Json(json!({
                "ok": false,
                "code": self.0.deny_code(),
                "error": self.0.to_string(),
            })),
        )
            .into_response()
    }
}

/// Normalizes and validates SD-WAN advertised IPv4 subnet CIDRs (`/8..=/32`), blocking
/// loopback, link-local, CGNAT overlay (`100.64.0.0/10`), multicast, and reserved ranges.
fn parse_ipv4_cidr_mask(raw: &str) -> Option<(u32, u32)> {
    let (ip_s, pfx_s) = raw.trim().split_once('/')?;
    let ip: std::net::Ipv4Addr = ip_s.trim().parse().ok()?;
    let pfx: u8 = pfx_s.trim().parse().ok()?;
    if !(8..=32).contains(&pfx) {
        return None;
    }
    let mask = if pfx == 0 { 0u32 } else { !0u32 << (32 - pfx) };
    Some((u32::from(ip) & mask, mask))
}

fn sanitize_advertised_routes(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        let Some((ip_s, pfx_s)) = trimmed.split_once('/') else {
            continue;
        };
        let (Ok(ip), Ok(pfx)) = (ip_s.trim().parse::<std::net::Ipv4Addr>(), pfx_s.trim().parse::<u8>())
        else {
            continue;
        };
        if !(8..=32).contains(&pfx) {
            continue;
        }
        let mask = if pfx == 0 { 0u32 } else { !0u32 << (32 - pfx) };
        let net_u32 = u32::from(ip) & mask;
        let net = std::net::Ipv4Addr::from(net_u32);
        let [a, b, _, _] = net.octets();
        let (ov_net, ov_pfx) = astmora_p2p::link::overlay_cidr();
        let ov_mask = if ov_pfx == 0 { 0u32 } else { !0u32 << (32 - ov_pfx) };
        let ov_net_u32 = u32::from(ov_net) & ov_mask;
        let overlaps_overlay =
            (net_u32 & ov_mask) == ov_net_u32 || (ov_net_u32 & mask) == net_u32;
        if a == 0
            || a == 127
            || (a == 169 && b == 254)
            || (a == 100 && (64..=127).contains(&b))
            || a >= 224
            || overlaps_overlay
        {
            continue;
        }
        let canonical = format!("{net}/{pfx}");
        if !out.contains(&canonical) {
            out.push(canonical);
            if out.len() >= 32 {
                break;
            }
        }
    }
    out.sort();
    out
}

/// Returns true only if the entire IPv4 CIDR block lies within RFC1918 private address space
/// (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`).
fn is_rfc1918_cidr(net: u32, mask: u32) -> bool {
    let first = std::net::Ipv4Addr::from(net);
    let last = std::net::Ipv4Addr::from(net | !mask);
    first.is_private() && last.is_private()
}

fn filter_server_dial_candidates(
    endpoints: Vec<SocketAddr>,
    advertised_cidrs: &[(u32, u32)],
    local_physical_subnets: Option<&[(u32, u32)]>,
) -> Vec<SocketAddr> {
    endpoints
        .into_iter()
        .filter(|addr| {
            if astmora_p2p::link::is_overlay_virtual_addr(*addr) {
                return false;
            }
            if let std::net::IpAddr::V4(v4) = addr.ip() {
                let ip_u32 = u32::from(v4);
                if v4.is_private()
                    && advertised_cidrs
                        .iter()
                        .any(|&(net, mask)| is_rfc1918_cidr(net, mask) && (ip_u32 & mask) == net)
                {
                    return false;
                }
                if v4.is_private()
                    && let Some(phys) = local_physical_subnets
                    && !phys.iter().any(|&(net, mask)| (ip_u32 & mask) == net)
                {
                    return false;
                }
            }
            true
        })
        .collect()
}

fn is_virtual_tunnel_iface_name(name: &str) -> bool {
    let lc = name.to_ascii_lowercase();
    lc == "lo"
        || lc.starts_with("moralink")
        || lc.starts_with("astmora")
        || lc.starts_with("tun")
        || lc.starts_with("tap")
        || lc.starts_with("wg")
        || lc.starts_with("tailscale")
        || lc.starts_with("utun")
        || lc.starts_with("docker")
        || lc.starts_with("br-")
        || lc.starts_with("veth")
        || lc.starts_with("virbr")
        || lc.starts_with("podman")
        || lc.starts_with("cni")
        || lc.starts_with("flannel")
}

fn parse_linux_physical_ipv4_subnets(output: &str) -> Vec<(u32, u32)> {
    let mut subnets = Vec::new();
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        let _idx = parts.next();
        let Some(iface) = parts.next() else {
            continue;
        };
        let iface = iface.split('@').next().unwrap_or(iface);
        if is_virtual_tunnel_iface_name(iface) {
            continue;
        }
        while let Some(tok) = parts.next() {
            if tok == "inet" {
                if let Some(cidr) = parts.next()
                    && let Some(parsed) = parse_ipv4_cidr_mask(cidr)
                    && !subnets.contains(&parsed)
                {
                    subnets.push(parsed);
                }
                break;
            }
        }
    }
    subnets
}

fn cached_local_physical_ipv4_subnets() -> Option<Vec<(u32, u32)>> {
    #[cfg(target_os = "linux")]
    {
        static CACHE: OnceLock<Mutex<Option<(std::time::Instant, Vec<(u32, u32)>)>>> =
            OnceLock::new();
        let lock = CACHE.get_or_init(|| Mutex::new(None));
        let now = std::time::Instant::now();
        if let Ok(guard) = lock.lock()
            && let Some((ts, ref cached)) = *guard
            && now.duration_since(ts) < Duration::from_secs(60)
        {
            return Some(cached.clone());
        }
        let out = std::process::Command::new("ip")
            .args(["-o", "-4", "addr", "show", "up"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let parsed = parse_linux_physical_ipv4_subnets(&String::from_utf8_lossy(&out.stdout));
        if let Ok(mut guard) = lock.lock() {
            *guard = Some((now, parsed.clone()));
        }
        Some(parsed)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod dial_candidate_tests {
    use super::*;

    #[test]
    fn cloud_server_drops_foreign_rfc1918_candidates_even_without_advertised_routes() {
        let phys = parse_linux_physical_ipv4_subnets(
            "1: lo    inet 127.0.0.1/8 scope host lo\n\
             2: eth0  inet 198.51.100.18/24 brd 198.51.100.255 scope global eth0\n\
             3: tun0  inet 10.200.0.10/24 scope global tun0\n\
             4: moralink0 inet 10.123.45.1/24 scope global moralink0\n",
        );
        assert_eq!(phys, vec![parse_ipv4_cidr_mask("198.51.100.0/24").unwrap()]);

        let eps = vec![
            "192.168.10.104:54148".parse().unwrap(),
            "10.123.45.6:54148".parse().unwrap(),
            "203.0.113.61:54148".parse().unwrap(),
            "127.0.0.1:54148".parse().unwrap(),
        ];
        let filtered = filter_server_dial_candidates(eps, &[], Some(&phys));
        assert_eq!(
            filtered,
            vec![
                "203.0.113.61:54148".parse::<SocketAddr>().unwrap(),
                "127.0.0.1:54148".parse::<SocketAddr>().unwrap(),
            ]
        );
    }

    #[test]
    fn lan_hosted_server_keeps_same_lan_unless_advertised_as_sdwan_route() {
        let phys = vec![parse_ipv4_cidr_mask("192.168.10.0/24").unwrap()];
        let eps = vec![
            "192.168.10.104:54148".parse().unwrap(),
            "192.168.99.5:54148".parse().unwrap(),
        ];
        let keep_lan = filter_server_dial_candidates(eps.clone(), &[], Some(&phys));
        assert_eq!(keep_lan, vec!["192.168.10.104:54148".parse::<SocketAddr>().unwrap()]);

        let adv = vec![parse_ipv4_cidr_mask("192.168.10.0/24").unwrap()];
        let drop_adv = filter_server_dial_candidates(eps, &adv, Some(&phys));
        assert!(drop_adv.is_empty());
    }

    #[test]
    fn public_advertised_routes_cannot_poison_server_dial_candidates() {
        let phys = vec![parse_ipv4_cidr_mask("198.51.100.0/24").unwrap()];
        let eps = vec![
            "203.0.113.61:54148".parse().unwrap(),
            "172.32.5.10:54148".parse().unwrap(),
            "192.168.10.104:54148".parse().unwrap(),
        ];
        // A malicious node advertises broad public /8 CIDRs; they must NEVER drop public endpoints.
        let poisoned_adv = vec![
            parse_ipv4_cidr_mask("203.0.0.0/8").unwrap(),
            parse_ipv4_cidr_mask("172.0.0.0/8").unwrap(),
            parse_ipv4_cidr_mask("192.0.0.0/8").unwrap(),
        ];
        assert!(!is_rfc1918_cidr(poisoned_adv[0].0, poisoned_adv[0].1));
        assert!(!is_rfc1918_cidr(poisoned_adv[1].0, poisoned_adv[1].1));
        assert!(!is_rfc1918_cidr(poisoned_adv[2].0, poisoned_adv[2].1));
        assert!(is_rfc1918_cidr(
            parse_ipv4_cidr_mask("10.0.0.0/8").unwrap().0,
            parse_ipv4_cidr_mask("10.0.0.0/8").unwrap().1,
        ));
        assert!(is_rfc1918_cidr(
            parse_ipv4_cidr_mask("172.16.0.0/12").unwrap().0,
            parse_ipv4_cidr_mask("172.16.0.0/12").unwrap().1,
        ));
        assert!(is_rfc1918_cidr(
            parse_ipv4_cidr_mask("192.168.0.0/16").unwrap().0,
            parse_ipv4_cidr_mask("192.168.0.0/16").unwrap().1,
        ));

        let filtered = filter_server_dial_candidates(eps, &poisoned_adv, Some(&phys));
        assert_eq!(
            filtered,
            vec![
                "203.0.113.61:54148".parse::<SocketAddr>().unwrap(),
                "172.32.5.10:54148".parse::<SocketAddr>().unwrap(),
            ]
        );
    }

    #[tokio::test]
    async fn releases_summary_proxy_forwards_json_and_handles_upstream_errors() {
        let mock_app = Router::new().route(
            "/api/v1/apps/moralink",
            get(|| async {
                Json(json!({
                    "app": "moralink",
                    "releases": [
                        { "channel": "stable", "version_name": "0.1.99", "version_code": 99 }
                    ]
                }))
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mock_task = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let ok_resp = fetch_releases_summary_from(&format!("http://{addr}/api/v1/apps/moralink")).await;
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ok_bytes = http_body_util::BodyExt::collect(ok_resp.into_body())
            .await
            .unwrap()
            .to_bytes();
        let ok_json: Value = serde_json::from_slice(&ok_bytes).unwrap();
        assert_eq!(ok_json["app"], "moralink");
        assert_eq!(ok_json["releases"][0]["version_name"], "0.1.99");

        let err_resp = fetch_releases_summary_from(&format!("http://{addr}/not-found")).await;
        assert_eq!(err_resp.status(), StatusCode::BAD_GATEWAY);

        mock_task.abort();
    }
}

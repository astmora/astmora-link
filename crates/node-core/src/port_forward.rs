//! Managed zero-trust TCP & UDP Port Forwarding engine (`PortForwardManager`).
//!
//! - Supports both **TCP** (multiplexed over `PeerLink Ch2`) and **UDP** (zero-HoL datagrams over
//!   `PeerLink Ch1`, supporting both loopback services and Connector-proxied LAN targets).
//! - Transparently re-dials `PeerLink` on demand if an idle session closes or network changes.
//! - Tracks live tunnel path (`direct` / `relay`), RTT, active/total connections, and byte counters.
//! - Optional JSON persistence (`forwards.json`) so personal port mappings survive node restarts.

use crate::client::ControlClient;
use crate::udp_tunnel::{
    Ch1UdpHeader, MODE_BOUND_FLOW, MODE_LOOPBACK_PORT, UdpFlowBindReply,
};
use astmora_control_proto::AssetSummary;
use astmora_identity::{Capability, CapabilitySet, NodeId, NodeKeypair, PortProtocol, TargetRule};
use astmora_p2p::{
    ConnectConfig, PeerLink, PeerPathKind, StreamHeader, StreamKind, read_framed_json,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortForwardProto {
    Tcp,
    Udp,
}

impl PortForwardProto {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tcp" | "" => Ok(Self::Tcp),
            "udp" => Ok(Self::Udp),
            other => Err(format!("不支持的协议 '{other}'，可选 tcp 或 udp")),
        }
    }

    pub fn to_identity(self) -> PortProtocol {
        match self {
            Self::Tcp => PortProtocol::Tcp,
            Self::Udp => PortProtocol::Udp,
        }
    }
}

/// Request payload to create a new managed port forward.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePortForwardRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub asset_id: Option<String>,
    #[serde(default)]
    pub dst_node_id: Option<String>,
    #[serde(default)]
    pub proto: Option<String>,
    /// Local listen address (e.g. `127.0.0.1:13306`, `127.0.0.1:0`, or `0.0.0.0:13306`).
    #[serde(default)]
    pub listen_addr: Option<String>,
    /// Convenience local port (defaults to `0` = ephemeral when `listen_addr` is omitted).
    #[serde(default)]
    pub local_port: Option<u16>,
    /// Expose on `0.0.0.0` instead of loopback `127.0.0.1` when `listen_addr` is omitted.
    #[serde(default)]
    pub expose_lan: Option<bool>,
    #[serde(default)]
    pub remote_host: Option<String>,
    #[serde(default)]
    pub remote_port: Option<u16>,
    #[serde(default)]
    pub persist: Option<bool>,
}

/// Persisted configuration of one port forward rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortForwardRule {
    pub id: String,
    pub name: String,
    pub asset_id: Option<String>,
    pub asset_name: String,
    pub dst_node_id: NodeId,
    pub proto: PortForwardProto,
    pub listen_addr: String,
    pub remote_host: String,
    pub remote_port: u16,
    pub persist: bool,
    pub enabled: bool,
    pub created_at: i64,
}

/// Live view returned by API / CLI / Web Console for each port forward rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortForwardView {
    pub id: String,
    pub name: String,
    pub asset_id: Option<String>,
    pub asset_name: String,
    pub dst_node_id: NodeId,
    pub proto: PortForwardProto,
    pub listen_addr: String,
    pub bound_addr: Option<String>,
    pub remote_host: String,
    pub remote_port: u16,
    pub persist: bool,
    pub enabled: bool,
    pub status: String,
    pub path_kind: Option<String>,
    pub rtt_ms: Option<u32>,
    pub active_conns: u64,
    pub total_conns: u64,
    pub bytes_tx: u64,
    pub bytes_rx: u64,
    pub last_error: Option<String>,
    pub created_at: i64,
}

/// Parsed CLI shorthand `-L` / `--forward` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliForwardSpec {
    pub proto: PortForwardProto,
    pub listen_addr: String,
    pub asset_query: String,
    pub remote_port: Option<u16>,
}

/// Parses shorthand port-forward specs such as:
/// - `13306:home-mysql:3306`
/// - `13306:home-mysql` (uses asset default port)
/// - `udp:15182:home-pc:51820`
/// - `tcp:0.0.0.0:18080:nas:80`
pub fn parse_forward_spec(raw: &str) -> Result<CliForwardSpec, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty forward spec".into());
    }
    let (proto, rest) = if let Some(r) = trimmed
        .strip_prefix("tcp:")
        .or_else(|| trimmed.strip_prefix("TCP:"))
    {
        (PortForwardProto::Tcp, r)
    } else if let Some(r) = trimmed
        .strip_prefix("udp:")
        .or_else(|| trimmed.strip_prefix("UDP:"))
    {
        (PortForwardProto::Udp, r)
    } else {
        (PortForwardProto::Tcp, trimmed)
    };

    let parts: Vec<&str> = rest.split(':').collect();
    match parts.as_slice() {
        // local_port:asset
        [lp, asset] => {
            let port: u16 = lp.parse().map_err(|_| format!("invalid local port '{lp}'"))?;
            Ok(CliForwardSpec {
                proto,
                listen_addr: format!("127.0.0.1:{port}"),
                asset_query: asset.trim().to_string(),
                remote_port: None,
            })
        }
        // local_port:asset:remote_port
        [lp, asset, rp] => {
            let port: u16 = lp.parse().map_err(|_| format!("invalid local port '{lp}'"))?;
            let rport: u16 = rp
                .parse()
                .map_err(|_| format!("invalid remote port '{rp}'"))?;
            if rport == 0 {
                return Err("remote port must be 1..=65535".into());
            }
            Ok(CliForwardSpec {
                proto,
                listen_addr: format!("127.0.0.1:{port}"),
                asset_query: asset.trim().to_string(),
                remote_port: Some(rport),
            })
        }
        // bind_ip:local_port:asset:remote_port
        [bind_ip, lp, asset, rp] => {
            let port: u16 = lp.parse().map_err(|_| format!("invalid local port '{lp}'"))?;
            let rport: u16 = rp
                .parse()
                .map_err(|_| format!("invalid remote port '{rp}'"))?;
            if rport == 0 {
                return Err("remote port must be 1..=65535".into());
            }
            let listen_addr = format!("{}:{port}", bind_ip.trim());
            let _: SocketAddr = listen_addr
                .parse()
                .map_err(|_| format!("invalid listen address '{listen_addr}'"))?;
            Ok(CliForwardSpec {
                proto,
                listen_addr,
                asset_query: asset.trim().to_string(),
                remote_port: Some(rport),
            })
        }
        _ => Err(format!(
            "invalid forward spec '{raw}'; expected [tcp|udp:][bind_ip:]local_port:asset[:remote_port]"
        )),
    }
}

struct RuntimeMetrics {
    bound_addr: RwLock<Option<SocketAddr>>,
    link: Mutex<Option<Arc<PeerLink>>>,
    last_error: RwLock<Option<String>>,
    active_conns: AtomicU64,
    total_conns: AtomicU64,
    bytes_tx: AtomicU64,
    bytes_rx: AtomicU64,
    stopped: AtomicBool,
}

impl RuntimeMetrics {
    fn new(bound: Option<SocketAddr>) -> Arc<Self> {
        Arc::new(Self {
            bound_addr: RwLock::new(bound),
            link: Mutex::new(None),
            last_error: RwLock::new(None),
            active_conns: AtomicU64::new(0),
            total_conns: AtomicU64::new(0),
            bytes_tx: AtomicU64::new(0),
            bytes_rx: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
        })
    }

    fn set_error(&self, err: Option<String>) {
        *self.last_error.write().unwrap_or_else(|e| e.into_inner()) = err;
    }
}

struct ManagedForward {
    rule: PortForwardRule,
    metrics: Arc<RuntimeMetrics>,
    task: Option<JoinHandle<()>>,
}

impl ManagedForward {
    async fn stop_runtime(&mut self) {
        self.metrics.stopped.store(true, Ordering::Release);
        if let Some(t) = self.task.take() {
            t.abort();
        }
        if let Some(link) = self.metrics.link.lock().await.take() {
            link.close().await;
        }
        *self.metrics.bound_addr.write().unwrap() = None;
        self.metrics.active_conns.store(0, Ordering::Relaxed);
    }

    async fn to_view(&self) -> PortForwardView {
        let bound_addr = self
            .metrics
            .bound_addr
            .read()
            .unwrap()
            .map(|a| a.to_string());
        let last_error = self.metrics.last_error.read().unwrap().clone();
        let link_snap = {
            let g = self.metrics.link.lock().await;
            g.as_ref()
                .filter(|l| !l.is_closed())
                .map(|l| l.path_snapshot())
        };
        let active_conns = self.metrics.active_conns.load(Ordering::Relaxed);
        let status = if !self.rule.enabled || self.task.is_none() {
            if last_error.is_some() {
                "error".to_string()
            } else {
                "stopped".to_string()
            }
        } else if active_conns > 0 || link_snap.is_some() {
            "active".to_string()
        } else {
            "listening".to_string()
        };
        let (path_kind, rtt_ms) = match link_snap {
            Some(s) => (
                Some(match s.kind {
                    PeerPathKind::Direct => "direct".to_string(),
                    PeerPathKind::Relay => "relay".to_string(),
                }),
                Some(s.rtt_ms),
            ),
            None => (
                self.rule.enabled.then(|| "standby".to_string()),
                None,
            ),
        };
        PortForwardView {
            id: self.rule.id.clone(),
            name: self.rule.name.clone(),
            asset_id: self.rule.asset_id.clone(),
            asset_name: self.rule.asset_name.clone(),
            dst_node_id: self.rule.dst_node_id,
            proto: self.rule.proto,
            listen_addr: self.rule.listen_addr.clone(),
            bound_addr,
            remote_host: self.rule.remote_host.clone(),
            remote_port: self.rule.remote_port,
            persist: self.rule.persist,
            enabled: self.rule.enabled,
            status,
            path_kind,
            rtt_ms,
            active_conns,
            total_conns: self.metrics.total_conns.load(Ordering::Relaxed),
            bytes_tx: self.metrics.bytes_tx.load(Ordering::Relaxed),
            bytes_rx: self.metrics.bytes_rx.load(Ordering::Relaxed),
            last_error,
            created_at: self.rule.created_at,
        }
    }
}

/// Manages local TCP & UDP port forwards with on-demand `PeerLink` dialing, auto-reconnect,
/// live observability, and optional disk persistence.
pub struct PortForwardManager {
    self_node_id: NodeId,
    control: Arc<ControlClient>,
    endpoint: Arc<astmora_p2p::PeerLinkEndpoint>,
    keys: Arc<NodeKeypair>,
    catalog: Arc<RwLock<Vec<AssetSummary>>>,
    store_path: RwLock<Option<PathBuf>>,
    entries: Mutex<HashMap<String, ManagedForward>>,
}

impl PortForwardManager {
    pub fn new(
        self_node_id: NodeId,
        control: Arc<ControlClient>,
        endpoint: Arc<astmora_p2p::PeerLinkEndpoint>,
        keys: Arc<NodeKeypair>,
        catalog: Arc<RwLock<Vec<AssetSummary>>>,
        store_path: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            self_node_id,
            control,
            endpoint,
            keys,
            catalog,
            store_path: RwLock::new(store_path),
            entries: Mutex::new(HashMap::new()),
        })
    }

    /// Configures the disk persistence file (`forwards.json`) and immediately restores
    /// any previously saved rules.
    pub async fn attach_store_and_restore(&self, path: PathBuf) {
        *self.store_path.write().unwrap() = Some(path);
        self.restore_persisted().await;
    }

    /// Loads persisted rules from `store_path` and starts all `enabled` mappings.
    pub async fn restore_persisted(&self) {
        let Some(path) = self.store_path.read().unwrap().clone() else {
            return;
        };
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let Ok(rules) = serde_json::from_slice::<Vec<PortForwardRule>>(&bytes) else {
            warn!(path = %path.display(), "failed to parse persisted forwards.json");
            return;
        };
        for rule in rules {
            let id = rule.id.clone();
            let enabled = rule.enabled;
            let metrics = RuntimeMetrics::new(None);
            let mut managed = ManagedForward {
                rule,
                metrics,
                task: None,
            };
            if enabled {
                if let Err(err) = self.start_managed(&mut managed).await {
                    managed.metrics.set_error(Some(err.clone()));
                    warn!(id = %id, "failed to restore persisted port forward: {err}");
                }
            }
            self.entries.lock().await.insert(id, managed);
        }
    }

    /// Applies one CLI `--forward` spec once catalog is populated (or by direct NodeId).
    pub async fn add_from_cli_spec(&self, spec: &CliForwardSpec) -> Result<PortForwardView, String> {
        let asset = self.find_asset_by_query(&spec.asset_query);
        let req = if let Some(a) = asset {
            CreatePortForwardRequest {
                name: Some(format!("{} :{}", a.name, spec.remote_port.or(a.target_port).unwrap_or(0))),
                asset_id: Some(a.id),
                dst_node_id: a.host_node_id.map(|id| id.to_string()),
                proto: Some(match spec.proto {
                    PortForwardProto::Tcp => "tcp".into(),
                    PortForwardProto::Udp => "udp".into(),
                }),
                listen_addr: Some(spec.listen_addr.clone()),
                local_port: None,
                expose_lan: None,
                remote_host: a.target_host,
                remote_port: spec.remote_port.or(a.target_port),
                persist: Some(false),
            }
        } else {
            let dst_node_id: NodeId = spec
                .asset_query
                .parse()
                .map_err(|_| format!("未找到资产或节点 '{}'", spec.asset_query))?;
            CreatePortForwardRequest {
                name: None,
                asset_id: None,
                dst_node_id: Some(dst_node_id.to_string()),
                proto: Some(match spec.proto {
                    PortForwardProto::Tcp => "tcp".into(),
                    PortForwardProto::Udp => "udp".into(),
                }),
                listen_addr: Some(spec.listen_addr.clone()),
                local_port: None,
                expose_lan: None,
                remote_host: Some("127.0.0.1".into()),
                remote_port: spec.remote_port,
                persist: Some(false),
            }
        };
        self.create(req).await
    }

    fn find_asset_by_query(&self, query: &str) -> Option<AssetSummary> {
        let q = query.trim();
        let guard = self.catalog.read().unwrap();
        guard
            .iter()
            .find(|a| {
                a.id == q
                    || a.name.eq_ignore_ascii_case(q)
                    || (!a.alias.is_empty() && a.alias.eq_ignore_ascii_case(q))
            })
            .cloned()
    }

    pub fn has_catalog(&self) -> bool {
        !self.catalog.read().unwrap().is_empty()
    }

    pub async fn list(&self) -> Vec<PortForwardView> {
        let guard = self.entries.lock().await;
        let mut views = Vec::with_capacity(guard.len());
        for m in guard.values() {
            views.push(m.to_view().await);
        }
        views.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        views
    }

    pub async fn create(&self, req: CreatePortForwardRequest) -> Result<PortForwardView, String> {
        let proto = PortForwardProto::parse(req.proto.as_deref().unwrap_or("tcp"))?;
        let asset = req
            .asset_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|q| self.find_asset_by_query(q));

        let dst_node_id = if let Some(raw_nid) = req
            .dst_node_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            raw_nid
                .parse::<NodeId>()
                .map_err(|_| format!("无效目标节点 ID '{raw_nid}'"))?
        } else if let Some(ref a) = asset {
            a.host_node_id
                .ok_or_else(|| format!("资产「{}」未绑定宿主机/网关节点，无法建立 PeerLink 端口映射", a.name))?
        } else if let Some(parsed_nid) = req
            .asset_id
            .as_deref()
            .and_then(|s| s.trim().parse::<NodeId>().ok())
        {
            parsed_nid
        } else {
            return Err("请指定目标资产 (asset_id) 或目标节点 (dst_node_id)".into());
        };

        if dst_node_id == self.self_node_id {
            return Err("禁止将端口映射指向本机节点自身".into());
        }

        let remote_port = req
            .remote_port
            .or_else(|| asset.as_ref().and_then(|a| a.target_port))
            .filter(|&p| p > 0)
            .ok_or_else(|| "请指定有效的远端目标端口 (1..=65535)".to_string())?;

        let remote_host = req
            .remote_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| asset.as_ref().and_then(|a| a.target_host.clone()))
            .unwrap_or_else(|| "127.0.0.1".to_string());

        let listen_addr = if let Some(raw_listen) = req
            .listen_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let parsed: SocketAddr = raw_listen
                .parse()
                .map_err(|_| format!("本地监听地址格式无效 '{raw_listen}'，示例：127.0.0.1:13306"))?;
            parsed.to_string()
        } else {
            let bind_host = if req.expose_lan.unwrap_or(false) {
                "0.0.0.0"
            } else {
                "127.0.0.1"
            };
            let local_port = req.local_port.unwrap_or(0);
            format!("{bind_host}:{local_port}")
        };

        let asset_name = asset
            .as_ref()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| dst_node_id.to_string());
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{asset_name} :{remote_port}"));

        let rule = PortForwardRule {
            id: Uuid::now_v7().simple().to_string(),
            name,
            asset_id: asset.as_ref().map(|a| a.id.clone()).or(req.asset_id),
            asset_name,
            dst_node_id,
            proto,
            listen_addr,
            remote_host,
            remote_port,
            persist: req.persist.unwrap_or(false),
            enabled: true,
            created_at: unix_now_secs(),
        };

        let mut managed = ManagedForward {
            rule: rule.clone(),
            metrics: RuntimeMetrics::new(None),
            task: None,
        };
        self.start_managed(&mut managed).await?;
        let view = managed.to_view().await;

        {
            let mut guard = self.entries.lock().await;
            guard.insert(rule.id.clone(), managed);
            self.persist_locked(&guard);
        }
        info!(
            id = %view.id,
            proto = ?view.proto,
            bound = ?view.bound_addr,
            target = %format!("{}:{}", view.remote_host, view.remote_port),
            "started managed port forward"
        );
        Ok(view)
    }

    pub async fn toggle(&self, id: &str, enabled: Option<bool>) -> Result<PortForwardView, String> {
        let mut guard = self.entries.lock().await;
        let Some(managed) = guard.get_mut(id) else {
            return Err(format!("端口映射 '{id}' 不存在"));
        };
        let next = enabled.unwrap_or(!managed.rule.enabled);
        managed.rule.enabled = next;
        if next {
            managed.stop_runtime().await;
            managed.metrics.stopped.store(false, Ordering::Release);
            managed.metrics.set_error(None);
            if let Err(err) = self.start_managed(managed).await {
                managed.rule.enabled = false;
                managed.metrics.set_error(Some(err.clone()));
                self.persist_locked(&guard);
                return Err(err);
            }
        } else {
            managed.stop_runtime().await;
            managed.metrics.set_error(None);
        }
        let view = managed.to_view().await;
        self.persist_locked(&guard);
        Ok(view)
    }

    pub async fn remove(&self, id: &str) -> Result<(), String> {
        let mut guard = self.entries.lock().await;
        let Some(mut managed) = guard.remove(id) else {
            return Err(format!("端口映射 '{id}' 不存在"));
        };
        managed.stop_runtime().await;
        self.persist_locked(&guard);
        Ok(())
    }

    pub async fn stop_all(&self) {
        let mut guard = self.entries.lock().await;
        for managed in guard.values_mut() {
            managed.stop_runtime().await;
        }
    }

    fn persist_locked(&self, map: &HashMap<String, ManagedForward>) {
        let Some(path) = self.store_path.read().unwrap().clone() else {
            return;
        };
        let mut rules: Vec<PortForwardRule> = map
            .values()
            .filter(|m| m.rule.persist)
            .map(|m| m.rule.clone())
            .collect();
        rules.sort_by_key(|r| r.created_at);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json_bytes) = serde_json::to_vec_pretty(&rules) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &json_bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    async fn start_managed(&self, managed: &mut ManagedForward) -> Result<(), String> {
        let bind_addr: SocketAddr = managed
            .rule
            .listen_addr
            .parse()
            .map_err(|e| format!("无效监听地址: {e}"))?;
        managed.metrics.stopped.store(false, Ordering::Release);
        managed.metrics.set_error(None);

        let control = self.control.clone();
        let endpoint = self.endpoint.clone();
        let keys = self.keys.clone();
        let rule = managed.rule.clone();
        let metrics = managed.metrics.clone();

        match rule.proto {
            PortForwardProto::Tcp => {
                let listener = TcpListener::bind(bind_addr)
                    .await
                    .map_err(|e| format!("绑定本地 TCP {bind_addr} 失败: {e}"))?;
                let bound = listener
                    .local_addr()
                    .map_err(|e| format!("获取监听地址失败: {e}"))?;
                *metrics.bound_addr.write().unwrap() = Some(bound);

                let task = tokio::spawn(async move {
                    run_tcp_forward_loop(listener, rule, control, endpoint, keys, metrics).await;
                });
                managed.task = Some(task);
            }
            PortForwardProto::Udp => {
                let socket = Arc::new(
                    UdpSocket::bind(bind_addr)
                        .await
                        .map_err(|e| format!("绑定本地 UDP {bind_addr} 失败: {e}"))?,
                );
                let bound = socket
                    .local_addr()
                    .map_err(|e| format!("获取监听地址失败: {e}"))?;
                *metrics.bound_addr.write().unwrap() = Some(bound);

                let task = tokio::spawn(async move {
                    run_udp_forward_loop(socket, rule, control, endpoint, keys, metrics).await;
                });
                managed.task = Some(task);
            }
        }
        Ok(())
    }
}

async fn get_or_dial_link(
    rule: &PortForwardRule,
    control: &ControlClient,
    endpoint: &astmora_p2p::PeerLinkEndpoint,
    keys: &Arc<NodeKeypair>,
    metrics: &RuntimeMetrics,
    force_redial: bool,
) -> Result<Arc<PeerLink>, String> {
    let mut guard = metrics.link.lock().await;
    if !force_redial
        && let Some(existing) = guard.as_ref()
        && !existing.is_closed()
    {
        return Ok(existing.clone());
    }
    if let Some(old) = guard.take() {
        old.close().await;
    }

    let session_id = rand::rngs::OsRng.next_u64();
    let host_rule = if matches!(rule.remote_host.as_str(), "127.0.0.1" | "localhost" | "::1") {
        None
    } else {
        Some(rule.remote_host.clone())
    };
    let target_rule = TargetRule::new(
        host_rule,
        rule.proto.to_identity(),
        rule.remote_port,
        rule.remote_port,
    )
    .map_err(|e| e.to_string())?;

    let grant = control
        .request_connect_node(
            session_id,
            rule.dst_node_id,
            rule.asset_id.clone(),
            CapabilitySet::from_iter([Capability::PortForward]),
            vec![target_rule],
        )
        .await
        .map_err(|e| e.to_string())?;

    let direct_candidates: Vec<SocketAddr> =
        grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
    let link = Arc::new(
        endpoint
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
                idle_timeout: Some(Duration::from_secs(600)),
            })
            .await
            .map_err(|e| e.to_string())?,
    );
    *guard = Some(link.clone());
    metrics.set_error(None);
    Ok(link)
}

struct ActiveConnGuard(Arc<RuntimeMetrics>);
impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.active_conns.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn run_tcp_forward_loop(
    listener: TcpListener,
    rule: PortForwardRule,
    control: Arc<ControlClient>,
    endpoint: Arc<astmora_p2p::PeerLinkEndpoint>,
    keys: Arc<NodeKeypair>,
    metrics: Arc<RuntimeMetrics>,
) {
    while !metrics.stopped.load(Ordering::Relaxed) {
        let Ok((mut local_tcp, _peer)) = listener.accept().await else {
            break;
        };
        let _ = local_tcp.set_nodelay(true);
        let rule_c = rule.clone();
        let ctrl_c = control.clone();
        let ep_c = endpoint.clone();
        let keys_c = keys.clone();
        let metrics_c = metrics.clone();
        tokio::spawn(async move {
            metrics_c.active_conns.fetch_add(1, Ordering::Relaxed);
            metrics_c.total_conns.fetch_add(1, Ordering::Relaxed);
            let _guard = ActiveConnGuard(metrics_c.clone());

            let hdr = StreamHeader {
                stream: StreamKind::PortForward {
                    host: rule_c.remote_host.clone(),
                    proto: PortProtocol::Tcp,
                    port: rule_c.remote_port,
                },
            };

            let peer_stream =
                match get_or_dial_link(&rule_c, &ctrl_c, &ep_c, &keys_c, &metrics_c, false).await {
                    Ok(link) => match link.open_stream(hdr.clone()).await {
                        Ok(s) => Ok(s),
                        Err(_) => {
                            // Retry once on a freshly dialed PeerLink (handles stale idle disconnect).
                            match get_or_dial_link(
                                &rule_c, &ctrl_c, &ep_c, &keys_c, &metrics_c, true,
                            )
                            .await
                            {
                                Ok(fresh) => {
                                    fresh.open_stream(hdr).await.map_err(|e| e.to_string())
                                }
                                Err(e) => Err(e),
                            }
                        }
                    },
                    Err(e) => Err(e),
                };

            match peer_stream {
                Ok(mut ps) => {
                    metrics_c.set_error(None);
                    match tokio::io::copy_bidirectional(&mut local_tcp, &mut ps).await {
                        Ok((tx, rx)) => {
                            metrics_c.bytes_tx.fetch_add(tx, Ordering::Relaxed);
                            metrics_c.bytes_rx.fetch_add(rx, Ordering::Relaxed);
                        }
                        Err(e) => {
                            debug!(id = %rule_c.id, "TCP forward stream closed: {e}");
                        }
                    }
                }
                Err(err) => {
                    metrics_c.set_error(Some(err.clone()));
                    warn!(id = %rule_c.id, "TCP forward open failed: {err}");
                }
            }
        });
    }
}

struct ActiveUdpSession {
    link: Arc<PeerLink>,
    mode: u8,
    target_id: u16,
    rx_task: JoinHandle<()>,
    lease_task: Option<JoinHandle<()>>,
}

impl ActiveUdpSession {
    fn abort(self) {
        self.rx_task.abort();
        if let Some(lt) = self.lease_task {
            lt.abort();
        }
    }
}

async fn run_udp_forward_loop(
    socket: Arc<UdpSocket>,
    rule: PortForwardRule,
    control: Arc<ControlClient>,
    endpoint: Arc<astmora_p2p::PeerLinkEndpoint>,
    keys: Arc<NodeKeypair>,
    metrics: Arc<RuntimeMetrics>,
) {
    let clients: Arc<Mutex<UdpClientMap>> = Arc::new(Mutex::new(UdpClientMap::default()));
    let mut session: Option<ActiveUdpSession> = None;
    let mut buf = vec![0u8; 65_535];

    while !metrics.stopped.load(Ordering::Relaxed) {
        let (n, from) = match socket.recv_from(&mut buf).await {
            Ok(pair) => pair,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::WouldBlock
                ) || matches!(
                    e.raw_os_error(),
                    Some(10040 | 10051 | 10052 | 10054 | 10061 | 10064 | 10065)
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };

        let need_new = session
            .as_ref()
            .is_none_or(|s| s.link.is_closed() || s.rx_task.is_finished());
        if need_new {
            if let Some(old) = session.take() {
                old.abort();
            }
            match open_udp_ch1_session(
                &rule, &control, &endpoint, &keys, &metrics, &socket, &clients,
            )
            .await
            {
                Ok(s) => {
                    metrics.set_error(None);
                    session = Some(s);
                }
                Err(err) => {
                    metrics.set_error(Some(err.clone()));
                    warn!(id = %rule.id, "UDP Ch1 forward connect failed: {err}");
                    continue;
                }
            }
        }

        let (tag, is_new) = clients.lock().await.tag_for(from);
        if is_new {
            metrics.total_conns.fetch_add(1, Ordering::Relaxed);
        }
        metrics
            .active_conns
            .store(clients.lock().await.len() as u64, Ordering::Relaxed);

        if let Some(ref sess) = session {
            let hdr = Ch1UdpHeader {
                mode: sess.mode,
                flags: 0,
                target_id: sess.target_id,
                client_tag: tag,
            };
            let wrapped = hdr.encode(&buf[..n]);
            if sess.link.send_ext_datagram(&wrapped).await.is_ok() {
                metrics.bytes_tx.fetch_add(n as u64, Ordering::Relaxed);
            } else if let Some(old) = session.take() {
                old.abort();
            }
        }
    }

    if let Some(old) = session.take() {
        old.abort();
    }
}

async fn open_udp_ch1_session(
    rule: &PortForwardRule,
    control: &ControlClient,
    endpoint: &astmora_p2p::PeerLinkEndpoint,
    keys: &Arc<NodeKeypair>,
    metrics: &Arc<RuntimeMetrics>,
    socket: &Arc<UdpSocket>,
    clients: &Arc<Mutex<UdpClientMap>>,
) -> Result<ActiveUdpSession, String> {
    let link = get_or_dial_link(rule, control, endpoint, keys, metrics, false).await?;
    let (mode, target_id, lease_task) =
        if matches!(rule.remote_host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            (MODE_LOOPBACK_PORT, rule.remote_port, None)
        } else {
            let hdr = StreamHeader {
                stream: StreamKind::PortForward {
                    host: rule.remote_host.clone(),
                    proto: PortProtocol::Udp,
                    port: rule.remote_port,
                },
            };
            let mut stream = link.open_stream(hdr).await.map_err(|e| e.to_string())?;
            let reply: UdpFlowBindReply = read_framed_json(&mut stream)
                .await
                .map_err(|e| format!("UDP flow bind failed: {e}"))?;
            if !reply.ok || reply.flow_id == 0 {
                return Err(reply
                    .error
                    .unwrap_or_else(|| "remote node rejected UDP flow".into()));
            }
            let lt = tokio::spawn(async move {
                let mut drain = [0u8; 32];
                while let Ok(n) = stream.read(&mut drain).await {
                    if n == 0 {
                        break;
                    }
                }
                let _ = stream.shutdown().await;
            });
            (MODE_BOUND_FLOW, reply.flow_id, Some(lt))
        };

    let rx_link = link.clone();
    let rx_sock = socket.clone();
    let rx_clients = clients.clone();
    let rx_metrics = metrics.clone();
    let rx_task = tokio::spawn(async move {
        while let Some(raw) = rx_link.recv_ext_datagram().await {
            if rx_metrics.stopped.load(Ordering::Relaxed) {
                break;
            }
            let Some((hdr, payload)) = Ch1UdpHeader::decode(&raw) else {
                continue;
            };
            if hdr.mode != mode || hdr.target_id != target_id {
                continue;
            }
            if let Some(addr) = rx_clients.lock().await.addr_for(hdr.client_tag)
                && rx_sock.send_to(payload, addr).await.is_ok()
            {
                rx_metrics
                    .bytes_rx
                    .fetch_add(payload.len() as u64, Ordering::Relaxed);
            }
        }
    });

    Ok(ActiveUdpSession {
        link,
        mode,
        target_id,
        rx_task,
        lease_task,
    })
}

#[derive(Default)]
struct UdpClientMap {
    next_tag: u16,
    by_addr: HashMap<SocketAddr, (u16, Instant)>,
    by_tag: HashMap<u16, SocketAddr>,
}

impl UdpClientMap {
    fn len(&self) -> usize {
        self.by_addr.len()
    }

    fn tag_for(&mut self, addr: SocketAddr) -> (u16, bool) {
        let now = Instant::now();
        if let Some((tag, ts)) = self.by_addr.get_mut(&addr) {
            *ts = now;
            return (*tag, false);
        }
        if self.by_addr.len() >= 64 {
            let expired: Vec<(SocketAddr, u16)> = self
                .by_addr
                .iter()
                .filter(|(_, (_, t))| now.duration_since(*t) > Duration::from_secs(120))
                .map(|(a, (tag, _))| (*a, *tag))
                .collect();
            for (a, t) in expired {
                self.by_addr.remove(&a);
                self.by_tag.remove(&t);
            }
        }
        self.next_tag = self.next_tag.wrapping_add(1).max(1);
        let tag = self.next_tag;
        if let Some(old) = self.by_tag.insert(tag, addr) {
            self.by_addr.remove(&old);
        }
        self.by_addr.insert(addr, (tag, now));
        (tag, true)
    }

    fn addr_for(&self, tag: u16) -> Option<SocketAddr> {
        self.by_tag.get(&tag).copied()
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Discovery record written by a running `astmora-node` to `<state_dir>/local_console.json`
/// so local CLI tools (`moralink forward`) can manage port forwards seamlessly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalConsoleHandle {
    pub url: String,
    pub token: String,
    pub pid: u32,
}

impl LocalConsoleHandle {
    pub fn write_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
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
            f.write_all(&bytes)?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            std::fs::write(path, bytes)
        }
    }

    pub fn read_from(path: &std::path::Path) -> Result<Self, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("无法读取本地节点连接信息 {}: {e}（请先运行 astmora-node run）", path.display()))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| format!("解析 {} 失败: {e}", path.display()))
    }
}

/// Typed HTTP client for a running local `astmora-node`'s `/api/local/forwards` endpoints.
pub struct LocalForwardsClient {
    base_url: String,
    token: String,
    http: reqwest::Client,
}

impl LocalForwardsClient {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token: token.into(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    pub fn from_state_dir(state_dir: &std::path::Path) -> Result<Self, String> {
        let handle = LocalConsoleHandle::read_from(&state_dir.join("local_console.json"))?;
        Ok(Self::new(handle.url, handle.token))
    }

    pub async fn list(&self) -> Result<Vec<PortForwardView>, String> {
        let resp = self
            .http
            .get(format!("{}/api/local/forwards", self.base_url))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("请求本地节点失败: {e}"))?;
        let status = resp.status();
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("解析本地节点响应失败: {e}"))?;
        if !status.is_success() || val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("list forwards failed")
                .to_string());
        }
        serde_json::from_value(val.get("forwards").cloned().unwrap_or_default())
            .map_err(|e| format!("反序列化端口映射列表失败: {e}"))
    }

    pub async fn create(&self, req: &CreatePortForwardRequest) -> Result<PortForwardView, String> {
        let resp = self
            .http
            .post(format!("{}/api/local/forwards", self.base_url))
            .bearer_auth(&self.token)
            .json(req)
            .send()
            .await
            .map_err(|e| format!("请求本地节点失败: {e}"))?;
        let status = resp.status();
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("解析本地节点响应失败: {e}"))?;
        if !status.is_success() || val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("create forward failed")
                .to_string());
        }
        serde_json::from_value(val.get("forward").cloned().unwrap_or_default())
            .map_err(|e| format!("反序列化端口映射失败: {e}"))
    }

    pub async fn toggle(&self, id: &str, enabled: Option<bool>) -> Result<PortForwardView, String> {
        let resp = self
            .http
            .post(format!("{}/api/local/forwards/{id}/toggle", self.base_url))
            .bearer_auth(&self.token)
            .json(&serde_json::json!({ "enabled": enabled }))
            .send()
            .await
            .map_err(|e| format!("请求本地节点失败: {e}"))?;
        let status = resp.status();
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("解析本地节点响应失败: {e}"))?;
        if !status.is_success() || val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("toggle forward failed")
                .to_string());
        }
        serde_json::from_value(val.get("forward").cloned().unwrap_or_default())
            .map_err(|e| format!("反序列化端口映射失败: {e}"))
    }

    pub async fn remove(&self, id: &str) -> Result<(), String> {
        let resp = self
            .http
            .delete(format!("{}/api/local/forwards/{id}", self.base_url))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("请求本地节点失败: {e}"))?;
        let status = resp.status();
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("解析本地节点响应失败: {e}"))?;
        if !status.is_success() || val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("remove forward failed")
                .to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_forward_spec_parses_tcp_udp_and_lan_bind() {
        assert_eq!(
            parse_forward_spec("13306:home-mysql:3306").unwrap(),
            CliForwardSpec {
                proto: PortForwardProto::Tcp,
                listen_addr: "127.0.0.1:13306".into(),
                asset_query: "home-mysql".into(),
                remote_port: Some(3306),
            }
        );
        assert_eq!(
            parse_forward_spec("13306:home-mysql").unwrap(),
            CliForwardSpec {
                proto: PortForwardProto::Tcp,
                listen_addr: "127.0.0.1:13306".into(),
                asset_query: "home-mysql".into(),
                remote_port: None,
            }
        );
        assert_eq!(
            parse_forward_spec("udp:15182:home-pc:51820").unwrap(),
            CliForwardSpec {
                proto: PortForwardProto::Udp,
                listen_addr: "127.0.0.1:15182".into(),
                asset_query: "home-pc".into(),
                remote_port: Some(51820),
            }
        );
        assert_eq!(
            parse_forward_spec("tcp:0.0.0.0:18080:nas:80").unwrap(),
            CliForwardSpec {
                proto: PortForwardProto::Tcp,
                listen_addr: "0.0.0.0:18080".into(),
                asset_query: "nas".into(),
                remote_port: Some(80),
            }
        );
        assert!(parse_forward_spec("bad").is_err());
        assert!(parse_forward_spec("13306:nas:0").is_err());
    }
}

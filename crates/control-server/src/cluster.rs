//! Unified Server Cluster HA coordinator & built-in Relay STUN health monitor.
//!
//! Every `astmora-server` in a cluster is simultaneously a Control Plane endpoint and a stateless
//! zero-knowledge UDP Relay (`:16880`):
//! - **Data plane (Relay + STUN)**: Active on ALL cluster servers simultaneously (stateless,
//!   offline Ed25519 ticket verification via shared `server_root_pubkey`). A periodic STUN probe
//!   keeps healthy relays ordered first so sessions skip any unreachable server automatically.
//! - **Control plane (Active/Standby HA)**: Deterministic priority leader (`server_urls[0]` =
//!   primary, `server_urls[1]` = first failover, ...). Standby servers continuously hot-sync the
//!   SQLite database (`VACUUM INTO` snapshot) from the Active leader and automatically promote to
//!   Active if all higher-priority servers miss `failover_threshold` consecutive probes. On
//!   recovery, a returning higher-priority server syncs the latest DB from the current Active
//!   peer *before* reclaiming leadership, preventing split-brain and write loss.

use crate::http::ControlHub;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::RwLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;
use tracing::{info, warn};

pub const CLUSTER_TOKEN_HEADER: &str = "x-cluster-token";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClusterRole {
    Active,
    Standby,
}

impl ClusterRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ClusterRole::Active => "active",
            ClusterRole::Standby => "standby",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ClusterConfig {
    /// Canonical HTTP URL of this server (must appear in `server_urls`).
    pub self_url: String,
    /// Priority-ordered list of all Server URLs in the cluster (index 0 = highest priority).
    pub server_urls: Vec<String>,
    /// Shared secret protecting `/api/v1/cluster/*` endpoints.
    pub cluster_secret: String,
    /// Number of consecutive failed probes before Standby promotes to Active (default: 4).
    pub failover_threshold: u32,
    /// Interval between peer health & sync ticks in seconds (default: 3).
    pub probe_interval_secs: u64,
}

impl ClusterConfig {
    pub fn normalized(mut self) -> Self {
        self.self_url = normalize_http_url(&self.self_url);
        let mut dedup = Vec::new();
        for raw in self.server_urls {
            let norm = normalize_http_url(&raw);
            if !norm.is_empty() && !dedup.contains(&norm) {
                dedup.push(norm);
            }
        }
        if !self.self_url.is_empty() && !dedup.contains(&self.self_url) {
            dedup.insert(0, self.self_url.clone());
        }
        self.server_urls = dedup;
        if self.failover_threshold == 0 {
            self.failover_threshold = 4;
        }
        if self.probe_interval_secs == 0 {
            self.probe_interval_secs = 3;
        }
        self
    }

    pub fn self_priority(&self) -> usize {
        self.server_urls
            .iter()
            .position(|u| u == &self.self_url)
            .unwrap_or(self.server_urls.len())
    }

    pub fn is_multi_server(&self) -> bool {
        self.server_urls.len() > 1
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterPeerView {
    pub url: String,
    pub priority: usize,
    pub is_self: bool,
    pub reachable: bool,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub online_nodes: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterStatusPayload {
    pub ok: bool,
    pub self_url: String,
    pub priority: usize,
    pub role: String,
    pub active_server_url: Option<String>,
    pub domain_id: String,
    pub server_root_pubkey: String,
    pub db_fingerprint: String,
    pub online_nodes: usize,
    pub last_sync_ts: i64,
}

pub struct ClusterState {
    config: Option<ClusterConfig>,
    is_active: AtomicBool,
    active_server_url: RwLock<Option<String>>,
    peers: RwLock<Vec<ClusterPeerView>>,
    last_sync_ts: AtomicI64,
}

impl ClusterState {
    pub fn standalone() -> Self {
        Self {
            config: None,
            is_active: AtomicBool::new(true),
            active_server_url: RwLock::new(None),
            peers: RwLock::new(Vec::new()),
            last_sync_ts: AtomicI64::new(0),
        }
    }

    pub fn from_config(cfg: Option<ClusterConfig>) -> Self {
        let Some(cfg) = cfg.map(ClusterConfig::normalized) else {
            return Self::standalone();
        };
        let multi = cfg.is_multi_server();
        let self_priority = cfg.self_priority();
        let initial_active = !multi;
        let initial_active_url = if initial_active {
            Some(cfg.self_url.clone())
        } else {
            cfg.server_urls.first().cloned()
        };
        let peers: Vec<ClusterPeerView> = cfg
            .server_urls
            .iter()
            .enumerate()
            .map(|(idx, url)| ClusterPeerView {
                url: url.clone(),
                priority: idx,
                is_self: idx == self_priority,
                reachable: idx == self_priority,
                role: if idx == self_priority {
                    if initial_active { "active" } else { "standby" }.into()
                } else {
                    "unknown".into()
                },
                rtt_ms: if idx == self_priority { Some(0) } else { None },
                online_nodes: None,
            })
            .collect();

        Self {
            config: Some(cfg),
            is_active: AtomicBool::new(initial_active),
            active_server_url: RwLock::new(initial_active_url),
            peers: RwLock::new(peers),
            last_sync_ts: AtomicI64::new(0),
        }
    }

    pub fn config(&self) -> Option<&ClusterConfig> {
        self.config.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.is_active.load(Ordering::Acquire)
    }

    pub fn role(&self) -> ClusterRole {
        if self.is_active() {
            ClusterRole::Active
        } else {
            ClusterRole::Standby
        }
    }

    pub fn set_active(&self, active: bool) {
        self.is_active.store(active, Ordering::Release);
    }

    pub fn self_url(&self) -> Option<String> {
        self.config.as_ref().map(|c| c.self_url.clone())
    }

    pub fn server_urls(&self) -> Vec<String> {
        self.config
            .as_ref()
            .map(|c| c.server_urls.clone())
            .unwrap_or_default()
    }

    pub fn active_server_url(&self) -> Option<String> {
        if self.is_active()
            && let Some(self_url) = self.self_url()
        {
            return Some(self_url);
        }
        self.active_server_url.read().unwrap().clone()
    }

    pub fn set_active_server_url(&self, url: Option<String>) {
        *self.active_server_url.write().unwrap() = url;
    }

    pub fn peers_snapshot(&self, self_online_nodes: usize) -> Vec<ClusterPeerView> {
        let mut list = self.peers.read().unwrap().clone();
        let role_str = self.role().as_str().to_string();
        for p in &mut list {
            if p.is_self {
                p.reachable = true;
                p.role = role_str.clone();
                p.online_nodes = Some(self_online_nodes);
            }
        }
        list
    }

    pub fn update_peers(&self, peers: Vec<ClusterPeerView>) {
        *self.peers.write().unwrap() = peers;
    }

    pub fn last_sync_ts(&self) -> i64 {
        self.last_sync_ts.load(Ordering::Relaxed)
    }

    pub fn mark_synced(&self) {
        self.last_sync_ts.store(unix_now_secs(), Ordering::Relaxed);
    }

    pub fn verify_cluster_token(&self, provided: &str) -> bool {
        let Some(cfg) = self.config.as_ref() else {
            return false;
        };
        if cfg.cluster_secret.is_empty() {
            return false;
        }
        constant_time_token_eq(provided, &cfg.cluster_secret)
    }
}

pub fn constant_time_token_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    ab.ct_eq(bb).into()
}

pub fn normalize_http_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn probe_peer_status(
    http: &reqwest::Client,
    url: &str,
    secret: &str,
) -> Option<(ClusterStatusPayload, u64)> {
    let t0 = Instant::now();
    let resp = http
        .get(format!("{url}/api/v1/cluster/status"))
        .header(CLUSTER_TOKEN_HEADER, secret)
        .timeout(Duration::from_millis(2500))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let payload: ClusterStatusPayload = resp.json().await.ok()?;
    if !payload.ok {
        return None;
    }
    Some((payload, t0.elapsed().as_millis() as u64))
}

async fn sync_snapshot_from_peer(
    http: &reqwest::Client,
    hub: &Arc<ControlHub>,
    peer_url: &str,
    secret: &str,
    expected_fp: Option<&str>,
) -> Result<bool, String> {
    if let Some(exp) = expected_fp {
        let local_fp = match hub.engine().store().state_fingerprint() {
            Ok(fp) => fp,
            Err(e) => {
                warn!(peer = %peer_url, "failed to compute local state_fingerprint(): {e}");
                String::new()
            }
        };
        if !exp.is_empty() && local_fp == exp {
            // Seed `last_sync_ts` on the first verified fingerprint match so periodic audit
            // refreshes fire even when standby starts from an already-current DB snapshot,
            // without resetting the periodic timer on every 3-second heartbeat match.
            if hub.cluster().last_sync_ts() == 0 {
                hub.cluster().mark_synced();
            }
            return Ok(false);
        }
    }

    let resp = http
        .get(format!("{peer_url}/api/v1/cluster/snapshot"))
        .header(CLUSTER_TOKEN_HEADER, secret)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("request snapshot from {peer_url} failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "snapshot from {peer_url} returned HTTP {}",
            resp.status()
        ));
    }
    let expected_hash = resp
        .headers()
        .get("x-snapshot-blake3")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("read snapshot body failed: {e}"))?;
    if let Some(ref exp_hash) = expected_hash {
        let actual_hash = blake3::hash(&bytes).to_hex().to_string();
        if !constant_time_token_eq(&actual_hash, exp_hash) {
            return Err(format!(
                "snapshot checksum mismatch from {peer_url}: expected {exp_hash}, got {actual_hash}"
            ));
        }
    }

    let new_fp = hub
        .reload_store_snapshot(&bytes)
        .map_err(|e| format!("apply snapshot failed: {e}"))?;
    #[cfg(feature = "gateway")]
    if let Err(e) = hub.gateway_manager().reload_from_store().await {
        warn!("gateway hot-reload after cluster snapshot sync failed: {e}");
    }
    hub.cluster().mark_synced();
    info!(
        peer = %peer_url,
        bytes = bytes.len(),
        fp = %&new_fp[..12.min(new_fp.len())],
        "cluster standby hot-synced control-plane database snapshot"
    );
    Ok(true)
}

/// Spawns the Server cluster Active/Standby election & SQLite hot-sync loop.
pub fn spawn_cluster_coordinator(hub: Arc<ControlHub>) -> Option<JoinHandle<()>> {
    let cfg = hub.cluster().config()?.clone();
    if !cfg.is_multi_server() {
        return None;
    }

    Some(tokio::spawn(async move {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .expect("cluster reqwest client");
        let self_prio = cfg.self_priority();
        let mut higher_down_streak: u32 = 0;

        // Boot phase: probe all peers up to 3 quick attempts before concluding no peer is Active.
        // If ANY peer is currently Active, sync its latest database BEFORE claiming leadership
        // (critical when primary recovers after a failover!). If sync fails, Primary stays in
        // Standby so the main loop retries sync instead of reclaiming leadership with stale data.
        {
            const BOOT_PROBE_ATTEMPTS: usize = 3;
            const BOOT_PROBE_RETRY_DELAY: Duration = Duration::from_millis(200);

            let mut active_peer: Option<(usize, String, String)> = None;
            for attempt in 0..BOOT_PROBE_ATTEMPTS {
                let mut probe_futs = Vec::new();
                for (idx, url) in cfg.server_urls.iter().enumerate() {
                    if idx == self_prio {
                        continue;
                    }
                    let http_c = http.clone();
                    let url_c = url.clone();
                    let secret_c = cfg.cluster_secret.clone();
                    probe_futs.push(tokio::spawn(async move {
                        let res = probe_peer_status(&http_c, &url_c, &secret_c).await;
                        (idx, url_c, res)
                    }));
                }
                for h in probe_futs {
                    if let Ok((idx, url, Some((status, _)))) = h.await
                        && status.role == "active"
                        && active_peer.as_ref().is_none_or(|(p, _, _)| idx < *p)
                    {
                        active_peer = Some((idx, url, status.db_fingerprint));
                    }
                }
                if active_peer.is_some() {
                    break;
                }
                if attempt + 1 < BOOT_PROBE_ATTEMPTS {
                    tokio::time::sleep(BOOT_PROBE_RETRY_DELAY).await;
                }
            }

            let mut boot_sync_ok = true;
            if let Some((_, active_url, active_fp)) = active_peer {
                hub.cluster().set_active_server_url(Some(active_url.clone()));
                if let Err(e) = sync_snapshot_from_peer(
                    &http,
                    &hub,
                    &active_url,
                    &cfg.cluster_secret,
                    Some(&active_fp),
                )
                .await
                {
                    boot_sync_ok = false;
                    warn!(
                        peer = %active_url,
                        "boot-sync from active peer failed; remaining in standby until sync succeeds: {e}"
                    );
                }
            }
            if self_prio == 0 {
                if boot_sync_ok {
                    hub.cluster().set_active(true);
                    hub.cluster()
                        .set_active_server_url(Some(cfg.self_url.clone()));
                    info!(
                        self_url = %cfg.self_url,
                        peers = cfg.server_urls.len(),
                        "cluster primary server active and serving control plane"
                    );
                } else {
                    warn!(
                        self_url = %cfg.self_url,
                        peers = cfg.server_urls.len(),
                        "cluster primary server staying in standby until active peer snapshot sync succeeds"
                    );
                }
            } else {
                info!(
                    self_url = %cfg.self_url,
                    priority = self_prio,
                    peers = cfg.server_urls.len(),
                    "cluster standby server armed (built-in relay active, watching primary)"
                );
            }
        }

        let mut tick = tokio::time::interval(Duration::from_secs(cfg.probe_interval_secs));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tick.tick().await;

            // Probe all peers concurrently.
            let mut probe_futs = Vec::new();
            for (idx, url) in cfg.server_urls.iter().enumerate() {
                if idx == self_prio {
                    continue;
                }
                let http_c = http.clone();
                let url_c = url.clone();
                let secret_c = cfg.cluster_secret.clone();
                probe_futs.push(tokio::spawn(async move {
                    let res = probe_peer_status(&http_c, &url_c, &secret_c).await;
                    (idx, url_c, res)
                }));
            }

            let mut results: Vec<(usize, String, Option<(ClusterStatusPayload, u64)>)> = Vec::new();
            for h in probe_futs {
                if let Ok(item) = h.await {
                    results.push(item);
                }
            }
            results.sort_by_key(|(idx, _, _)| *idx);

            let mut peer_views = Vec::with_capacity(cfg.server_urls.len());
            let mut highest_reachable_higher: Option<(usize, String, ClusterStatusPayload)> = None;
            let mut any_active_peer: Option<(usize, String, ClusterStatusPayload)> = None;

            for (idx, url) in cfg.server_urls.iter().enumerate() {
                if idx == self_prio {
                    peer_views.push(ClusterPeerView {
                        url: url.clone(),
                        priority: idx,
                        is_self: true,
                        reachable: true,
                        role: hub.cluster().role().as_str().to_string(),
                        rtt_ms: Some(0),
                        online_nodes: Some(hub.online_count()),
                    });
                    continue;
                }
                let found = results
                    .iter()
                    .find(|(i, _, _)| *i == idx)
                    .and_then(|(_, _, r)| r.as_ref());
                match found {
                    Some((st, rtt)) => {
                        peer_views.push(ClusterPeerView {
                            url: url.clone(),
                            priority: idx,
                            is_self: false,
                            reachable: true,
                            role: st.role.clone(),
                            rtt_ms: Some(*rtt),
                            online_nodes: Some(st.online_nodes),
                        });
                        if idx < self_prio && highest_reachable_higher.is_none() {
                            highest_reachable_higher = Some((idx, url.clone(), st.clone()));
                        }
                        if st.role == "active" && any_active_peer.is_none() {
                            any_active_peer = Some((idx, url.clone(), st.clone()));
                        }
                    }
                    None => {
                        peer_views.push(ClusterPeerView {
                            url: url.clone(),
                            priority: idx,
                            is_self: false,
                            reachable: false,
                            role: "unreachable".into(),
                            rtt_ms: None,
                            online_nodes: None,
                        });
                    }
                }
            }
            hub.cluster().update_peers(peer_views);

            if let Some((_, higher_url, higher_st)) = highest_reachable_higher {
                higher_down_streak = 0;
                if hub.cluster().is_active() {
                    if higher_st.role == "active" {
                        warn!(
                            self_url = %cfg.self_url,
                            leader = %higher_url,
                            "higher-priority cluster server recovered and is active; stepping down to standby"
                        );
                        hub.cluster().set_active(false);
                        hub.disconnect_all_sessions();
                    } else {
                        // Higher-priority peer is reachable but still in Standby (catching up on
                        // snapshot sync before reclaiming leadership). Keep serving as Active and
                        // do NOT overwrite our newer failover database with its stale state.
                        hub.cluster()
                            .set_active_server_url(Some(cfg.self_url.clone()));
                        continue;
                    }
                }
                let active_url = if higher_st.role == "active" {
                    higher_url.clone()
                } else {
                    any_active_peer
                        .as_ref()
                        .map(|(_, u, _)| u.clone())
                        .unwrap_or_else(|| higher_url.clone())
                };
                hub.cluster().set_active_server_url(Some(active_url.clone()));

                // Hot-sync SQLite snapshot from the current Active peer whenever durable config
                // fingerprint drifts, plus a lazy 10-minute refresh for append-only audit logs.
                let sync_src = if higher_st.role == "active" {
                    Some((higher_url.as_str(), higher_st.db_fingerprint.as_str()))
                } else {
                    any_active_peer
                        .as_ref()
                        .map(|(_, u, s)| (u.as_str(), s.db_fingerprint.as_str()))
                };
                if let Some((sync_url, sync_fp)) = sync_src {
                    const PERIODIC_AUDIT_SYNC_SECS: i64 = 600;
                    let last_sync = hub.cluster().last_sync_ts();
                    let force_periodic = last_sync > 0
                        && unix_now_secs().saturating_sub(last_sync) >= PERIODIC_AUDIT_SYNC_SECS;
                    let expected_fp = (!force_periodic).then_some(sync_fp);
                    if let Err(e) = sync_snapshot_from_peer(
                        &http,
                        &hub,
                        sync_url,
                        &cfg.cluster_secret,
                        expected_fp,
                    )
                    .await
                    {
                        warn!(peer = %sync_url, "standby DB hot-sync failed: {e}");
                    }
                }
            } else if self_prio > 0 {
                // Every higher-priority peer is unreachable.
                higher_down_streak = higher_down_streak.saturating_add(1);
                if !hub.cluster().is_active() && higher_down_streak >= cfg.failover_threshold {
                    // Before promoting, pull latest snapshot if another peer is currently active.
                    // If syncing from a reachable active peer fails, defer promotion to avoid
                    // split-brain or discarding failover writes.
                    let mut sync_ok = true;
                    if let Some((_, ref active_url, ref active_st)) = any_active_peer {
                        hub.cluster()
                            .set_active_server_url(Some(active_url.clone()));
                        if let Err(e) = sync_snapshot_from_peer(
                            &http,
                            &hub,
                            active_url,
                            &cfg.cluster_secret,
                            Some(&active_st.db_fingerprint),
                        )
                        .await
                        {
                            sync_ok = false;
                            warn!(
                                peer = %active_url,
                                "standby pre-promotion sync from active peer failed; deferring promotion: {e}"
                            );
                        }
                    }
                    if sync_ok {
                        hub.cluster().set_active(true);
                        hub.cluster()
                            .set_active_server_url(Some(cfg.self_url.clone()));
                        warn!(
                            self_url = %cfg.self_url,
                            priority = self_prio,
                            missed_probes = higher_down_streak,
                            "promoted standby server to ACTIVE control-plane leader"
                        );
                    }
                }
            } else if !hub.cluster().is_active() {
                // Primary (`self_prio == 0`) stayed in Standby because boot-sync failed.
                // Retry syncing from any reachable active peer before reclaiming leadership.
                let mut sync_ok = true;
                if let Some((_, ref active_url, ref active_st)) = any_active_peer {
                    hub.cluster()
                        .set_active_server_url(Some(active_url.clone()));
                    if let Err(e) = sync_snapshot_from_peer(
                        &http,
                        &hub,
                        active_url,
                        &cfg.cluster_secret,
                        Some(&active_st.db_fingerprint),
                    )
                    .await
                    {
                        sync_ok = false;
                        warn!(
                            peer = %active_url,
                            "primary standby sync from active peer failed; deferring leadership reclaim: {e}"
                        );
                    }
                }
                if sync_ok {
                    hub.cluster().set_active(true);
                    hub.cluster()
                        .set_active_server_url(Some(cfg.self_url.clone()));
                    info!(
                        self_url = %cfg.self_url,
                        "cluster primary server synced and reclaimed ACTIVE leadership"
                    );
                }
            }
        }
    }))
}

/// Consecutive failed probe rounds before a previously healthy relay is demoted to unhealthy.
/// Prevents single-packet cross-region WAN UDP jitter from flapping the cluster relay list.
const RELAY_UNHEALTHY_THRESHOLD: u32 = 3;
/// Number of quick STUN attempts per probe round before counting that round as failed.
const RELAY_STUN_ATTEMPTS_PER_ROUND: usize = 2;
const RELAY_STUN_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(1500);

/// Stateful hysteresis tracker for server relay UDP endpoints.
///
/// A healthy relay must miss `unhealthy_threshold` consecutive rounds before being demoted,
/// while any successful round promotes it back to healthy immediately.
#[derive(Debug, Clone)]
struct RelayHealthTracker {
    base_relays: Vec<SocketAddr>,
    unhealthy_threshold: u32,
    consecutive_failures: std::collections::HashMap<SocketAddr, u32>,
    is_unhealthy: std::collections::HashSet<SocketAddr>,
}

impl RelayHealthTracker {
    fn new(base_relays: Vec<SocketAddr>, unhealthy_threshold: u32) -> Self {
        Self {
            base_relays,
            unhealthy_threshold: unhealthy_threshold.max(1),
            consecutive_failures: std::collections::HashMap::new(),
            is_unhealthy: std::collections::HashSet::new(),
        }
    }

    /// Applies one round of per-relay probe outcomes and returns `(ordered, healthy, unhealthy)`.
    fn apply_round(
        &mut self,
        outcomes: &[(SocketAddr, bool)],
    ) -> (Vec<SocketAddr>, Vec<SocketAddr>, Vec<SocketAddr>) {
        for &(addr, ok) in outcomes {
            if ok {
                self.consecutive_failures.insert(addr, 0);
                self.is_unhealthy.remove(&addr);
            } else {
                let streak = self
                    .consecutive_failures
                    .entry(addr)
                    .and_modify(|v| *v = v.saturating_add(1))
                    .or_insert(1);
                if *streak >= self.unhealthy_threshold {
                    self.is_unhealthy.insert(addr);
                }
            }
        }
        let mut healthy = Vec::with_capacity(self.base_relays.len());
        let mut unhealthy = Vec::new();
        for &addr in &self.base_relays {
            if self.is_unhealthy.contains(&addr) {
                unhealthy.push(addr);
            } else {
                healthy.push(addr);
            }
        }
        let mut ordered = Vec::with_capacity(self.base_relays.len());
        ordered.extend_from_slice(&healthy);
        ordered.extend_from_slice(&unhealthy);
        (ordered, healthy, unhealthy)
    }
}

fn relay_probe_bind_addr(target: SocketAddr) -> &'static str {
    if target.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    }
}

async fn probe_relay_with_retry(addr: SocketAddr) -> bool {
    let bind_addr = relay_probe_bind_addr(addr);
    let Ok(sock) = UdpSocket::bind(bind_addr).await else {
        warn!(%addr, bind_addr, "relay health monitor failed to bind ephemeral UDP socket");
        return false;
    };
    for _ in 0..RELAY_STUN_ATTEMPTS_PER_ROUND {
        if astmora_p2p::stun::probe_mapped_addr(&sock, addr, RELAY_STUN_ATTEMPT_TIMEOUT)
            .await
            .is_ok()
        {
            return true;
        }
    }
    false
}

/// Periodically STUN-probes every configured Server relay UDP endpoint so healthy relays stay
/// prioritized at the front of `hub.relay_addrs()` and dead servers are bypassed automatically.
pub fn spawn_relay_health_monitor(
    hub: Arc<ControlHub>,
    base_relays: Vec<SocketAddr>,
) -> Option<JoinHandle<()>> {
    if base_relays.len() <= 1 {
        return None;
    }

    Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_order = base_relays.clone();
        let mut tracker = RelayHealthTracker::new(base_relays.clone(), RELAY_UNHEALTHY_THRESHOLD);

        loop {
            tick.tick().await;
            let mut outcomes = Vec::with_capacity(base_relays.len());
            for &addr in &base_relays {
                let ok = probe_relay_with_retry(addr).await;
                outcomes.push((addr, ok));
            }
            let (next, healthy, unhealthy) = tracker.apply_round(&outcomes);
            if next != last_order {
                warn!(
                    healthy = ?healthy,
                    unhealthy = ?unhealthy,
                    "updated prioritized healthy server relay list"
                );
                last_order = next.clone();
                hub.set_relay_addrs(next);
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_health_tracker_requires_consecutive_failures_and_recovers_immediately() {
        let r1: SocketAddr = "198.51.100.10:26880".parse().unwrap();
        let r2: SocketAddr = "198.51.100.20:16880".parse().unwrap();
        let r3: SocketAddr = "203.0.113.30:16880".parse().unwrap();
        let mut tracker = RelayHealthTracker::new(vec![r1, r2, r3], 3);

        // Single or double transient packet loss on r3 must NOT demote it.
        let (ord, healthy, unhealthy) = tracker.apply_round(&[(r1, true), (r2, true), (r3, false)]);
        assert_eq!(ord, vec![r1, r2, r3]);
        assert_eq!(healthy, vec![r1, r2, r3]);
        assert!(unhealthy.is_empty());

        let (ord, _, unhealthy) = tracker.apply_round(&[(r1, true), (r2, true), (r3, false)]);
        assert_eq!(ord, vec![r1, r2, r3]);
        assert!(unhealthy.is_empty());

        // A single success resets the streak back to 0.
        let (ord, _, unhealthy) = tracker.apply_round(&[(r1, true), (r2, true), (r3, true)]);
        assert_eq!(ord, vec![r1, r2, r3]);
        assert!(unhealthy.is_empty());

        // 3 consecutive failures on r1 demote r1 behind r2 and r3.
        for _ in 0..2 {
            let (ord, _, unhealthy) = tracker.apply_round(&[(r1, false), (r2, true), (r3, true)]);
            assert_eq!(ord, vec![r1, r2, r3]);
            assert!(unhealthy.is_empty());
        }
        let (ord, healthy, unhealthy) = tracker.apply_round(&[(r1, false), (r2, true), (r3, true)]);
        assert_eq!(ord, vec![r2, r3, r1]);
        assert_eq!(healthy, vec![r2, r3]);
        assert_eq!(unhealthy, vec![r1]);

        // Recovery is immediate on the very first successful probe.
        let (ord, healthy, unhealthy) = tracker.apply_round(&[(r1, true), (r2, true), (r3, true)]);
        assert_eq!(ord, vec![r1, r2, r3]);
        assert_eq!(healthy, vec![r1, r2, r3]);
        assert!(unhealthy.is_empty());
    }

    #[test]
    fn relay_probe_bind_addr_matches_ip_family() {
        assert_eq!(
            relay_probe_bind_addr("127.0.0.1:16880".parse().unwrap()),
            "0.0.0.0:0"
        );
        assert_eq!(
            relay_probe_bind_addr("[::1]:16880".parse().unwrap()),
            "[::]:0"
        );
    }

    #[tokio::test]
    async fn probe_relay_with_retry_supports_ipv4_and_ipv6_stun() {
        async fn spawn_mock_stun(bind: &str) -> Option<(SocketAddr, JoinHandle<()>)> {
            let sock = UdpSocket::bind(bind).await.ok()?;
            let addr = sock.local_addr().ok()?;
            let handle = tokio::spawn(async move {
                let mut buf = [0u8; 512];
                if let Ok((n, peer)) = sock.recv_from(&mut buf).await
                    && let Some(tx_id) = astmora_p2p::stun::parse_binding_request(&buf[..n])
                {
                    let resp = astmora_p2p::stun::binding_success_response(tx_id, peer);
                    let _ = sock.send_to(&resp, peer).await;
                }
            });
            Some((addr, handle))
        }

        let (v4_addr, v4_task) = spawn_mock_stun("127.0.0.1:0").await.unwrap();
        assert!(probe_relay_with_retry(v4_addr).await);
        let _ = v4_task.await;

        if let Some((v6_addr, v6_task)) = spawn_mock_stun("[::1]:0").await {
            assert!(probe_relay_with_retry(v6_addr).await);
            let _ = v6_task.await;
        }
    }

    #[tokio::test]
    async fn sync_snapshot_marks_synced_on_initial_fingerprint_match() {
        let store = crate::store::ControlStore::open_in_memory("test.fp.sync").unwrap();
        let fp = store.state_fingerprint().unwrap();
        let hub = ControlHub::new(crate::engine::ControlEngine::new(store), vec![], None);
        assert_eq!(hub.cluster().last_sync_ts(), 0);

        let http = reqwest::Client::new();
        let updated = sync_snapshot_from_peer(&http, &hub, "http://127.0.0.1:1", "sec", Some(&fp))
            .await
            .unwrap();
        assert!(!updated);
        assert!(
            hub.cluster().last_sync_ts() > 0,
            "fingerprint match should seed last_sync_ts so periodic audit sync can fire"
        );
    }

    #[tokio::test]
    async fn primary_defers_leadership_reclaim_while_active_peer_snapshot_fails() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use axum::routing::get;
        use std::sync::atomic::AtomicBool;
        use uuid::Uuid;

        let dir =
            std::env::temp_dir().join(format!("astmora-ha-fail-sync-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_primary = dir.join("primary.db");
        let db_peer = dir.join("peer.db");

        // Primary DB has initial state; peer DB has an additional account/asset written during failover.
        {
            let s = crate::store::ControlStore::open(&db_primary, "ha.defer.local").unwrap();
            let e = crate::engine::ControlEngine::new(s);
            let _ = e.bootstrap_owner("admin", "pass123", 1_700_000_000).unwrap();
            let (snap, _) = e.store().export_snapshot_bytes().unwrap();
            std::fs::write(&db_peer, snap).unwrap();
        }
        let (peer_snap, peer_hash, peer_fp) = {
            let s = crate::store::ControlStore::open(&db_peer, "ha.defer.local").unwrap();
            let e = crate::engine::ControlEngine::new(s);
            let acc = e.store().get_account_by_username("admin").unwrap().unwrap();
            e.register_external_asset(
                &acc.id,
                None,
                astmora_control_proto::AssetKind::Redis,
                "failover-only-asset",
                "",
                Some("127.0.0.1"),
                Some(6379),
                astmora_identity::PortProtocol::Tcp,
                &[],
                &[],
                1_700_000_010,
            )
            .unwrap();
            let fp = e.store().state_fingerprint().unwrap();
            let (snap, hash) = e.store().export_snapshot_bytes().unwrap();
            (snap, hash, fp)
        };

        let fail_snapshot = Arc::new(AtomicBool::new(true));
        let fail_c = fail_snapshot.clone();
        let snap_c = peer_snap.clone();
        let hash_c = peer_hash.clone();
        let fp_c = peer_fp.clone();

        let peer_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer_listener.local_addr().unwrap();
        let peer_url = format!("http://{peer_addr}");
        let peer_url_status = peer_url.clone();

        let peer_app = Router::new()
            .route(
                "/api/v1/cluster/status",
                get(move || {
                    let url = peer_url_status.clone();
                    let fp = fp_c.clone();
                    async move {
                        axum::Json(ClusterStatusPayload {
                            ok: true,
                            self_url: url.clone(),
                            priority: 1,
                            role: "active".into(),
                            active_server_url: Some(url),
                            domain_id: "ha.defer.local".into(),
                            server_root_pubkey: String::new(),
                            db_fingerprint: fp,
                            online_nodes: 0,
                            last_sync_ts: 1_700_000_010,
                        })
                    }
                }),
            )
            .route(
                "/api/v1/cluster/snapshot",
                get(move || {
                    let fail = fail_c.load(Ordering::Acquire);
                    let snap = snap_c.clone();
                    let hash = hash_c.clone();
                    async move {
                        if fail {
                            StatusCode::INTERNAL_SERVER_ERROR.into_response()
                        } else {
                            ([("x-snapshot-blake3", hash)], snap).into_response()
                        }
                    }
                }),
            );
        let peer_task = tokio::spawn(async move {
            let _ = axum::serve(peer_listener, peer_app).await;
        });

        let self_url = "http://127.0.0.1:1".to_string();
        let cfg = ClusterConfig {
            self_url: self_url.clone(),
            server_urls: vec![self_url, peer_url],
            cluster_secret: "secret-defer".into(),
            failover_threshold: 2,
            probe_interval_secs: 1,
        };
        let hub = ControlHub::new_with_cluster(
            crate::engine::ControlEngine::new(
                crate::store::ControlStore::open(&db_primary, "ha.defer.local").unwrap(),
            ),
            vec![],
            None,
            Some(cfg),
        );
        let coord = spawn_cluster_coordinator(hub.clone()).unwrap();

        // While peer snapshot returns 500, Primary (prio 0) MUST stay in Standby!
        tokio::time::sleep(Duration::from_millis(1400)).await;
        assert!(
            !hub.cluster().is_active(),
            "primary must NOT promote to Active while active peer snapshot sync is failing"
        );

        // Once snapshot endpoint recovers, Primary syncs `failover-only-asset` and promotes to Active!
        fail_snapshot.store(false, Ordering::Release);
        let mut promoted = false;
        for _ in 0..30 {
            if hub.cluster().is_active() {
                promoted = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        assert!(promoted, "primary did not promote after snapshot sync recovered");
        let acc = hub
            .engine()
            .store()
            .get_account_by_username("admin")
            .unwrap()
            .unwrap();
        let assets = hub.engine().store().list_assets_by_owner(&acc.id).unwrap();
        assert!(
            assets.iter().any(|a| a.name == "failover-only-asset"),
            "primary promoted without syncing failover asset!"
        );

        coord.abort();
        peer_task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn standby_does_not_promote_when_reachable_active_peer_sync_fails() {
        use axum::Router;
        use axum::http::StatusCode;
        use axum::routing::get;
        use uuid::Uuid;

        let dir =
            std::env::temp_dir().join(format!("astmora-ha-sby-fail-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_sby = dir.join("standby.db");

        // Reserve an unreachable port for priority-0 primary.
        let dead_l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = dead_l.local_addr().unwrap().port();
        drop(dead_l);

        // Priority-2 peer is active, but its snapshot endpoint fails with 500.
        let peer_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let peer_addr = peer_listener.local_addr().unwrap();
        let peer_url = format!("http://{peer_addr}");
        let peer_url_status = peer_url.clone();
        let peer_app = Router::new()
            .route(
                "/api/v1/cluster/status",
                get(move || {
                    let url = peer_url_status.clone();
                    async move {
                        axum::Json(ClusterStatusPayload {
                            ok: true,
                            self_url: url.clone(),
                            priority: 2,
                            role: "active".into(),
                            active_server_url: Some(url),
                            domain_id: "ha.sby.local".into(),
                            server_root_pubkey: String::new(),
                            db_fingerprint: "different-fp-from-standby".into(),
                            online_nodes: 0,
                            last_sync_ts: 1_700_000_010,
                        })
                    }
                }),
            )
            .route(
                "/api/v1/cluster/snapshot",
                get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
            );
        let peer_task = tokio::spawn(async move {
            let _ = axum::serve(peer_listener, peer_app).await;
        });

        let self_url = "http://127.0.0.1:2".to_string();
        let cfg = ClusterConfig {
            self_url: self_url.clone(),
            server_urls: vec![format!("http://127.0.0.1:{dead_port}"), self_url, peer_url],
            cluster_secret: "secret-sby".into(),
            failover_threshold: 1,
            probe_interval_secs: 1,
        };
        let hub = ControlHub::new_with_cluster(
            crate::engine::ControlEngine::new(
                crate::store::ControlStore::open(&db_sby, "ha.sby.local").unwrap(),
            ),
            vec![],
            None,
            Some(cfg),
        );
        let coord = spawn_cluster_coordinator(hub.clone()).unwrap();

        // Wait past failover_threshold (1s); Standby must remain Standby because syncing
        // from the reachable active peer failed!
        tokio::time::sleep(Duration::from_millis(2400)).await;
        assert!(
            !hub.cluster().is_active(),
            "standby must NOT promote while syncing from a reachable active peer fails"
        );

        coord.abort();
        peer_task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

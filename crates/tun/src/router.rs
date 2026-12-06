//! On-demand first-packet `TunRouter`:
//! - Idle peers remain in `Standby` (zero background `N×N` connections).
//! - First outbound IP packet targeting a whitelisted `100.64.x.x` peer (or exit node)
//!   buffers briefly and triggers `TunDialer::dial_tun_peer(dst_node_id)` on-demand.
//! - Every inbound `Ch3` packet passes `TunFirewall` (anti-spoofing + `allowed_targets` port filter)
//!   and TCP SYN MSS clamping before touching the OS TUN interface.

use crate::cidr::{ExitBypassPolicy, Ipv4Cidr, is_routable_public_ipv4};
use crate::device::TunDevice;
use crate::direct_bypass::DirectBypassStack;
use crate::exit_dns::{
    ExitDnsResolver, FORWARD_QUEUE, InterceptOutcome, VirtualDnsNat,
    build_virtual_dns_tcp_rst, is_virtual_dns_ip,
};
use crate::firewall::{
    FirewallVerdict, L4Proto, TunFirewall, clamp_tcp_syn_mss, parse_ipv4_packet,
};
use crate::tap::{PacketTap, TunPacketDir};
use astmora_identity::{EffectivePermissions, NodeId};
use astmora_p2p::PeerLink;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, trace, warn};

/// Safe outer MTU used by the userspace L3 exit/subnet NAT stack so reply packets fit cleanly
/// inside both mobile TUN interfaces (`1280` on Android/HarmonyOS) and PeerLink UDP frames.
pub const USERSPACE_EXIT_MTU: u16 = 1280;

/// Live policy snapshot governing TUN-less userspace L3 exit/subnet NAT forwarding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserspaceExitPolicy {
    pub advertise_exit: bool,
    pub advertise_routes: Vec<Ipv4Cidr>,
    pub client_exit_node: Option<NodeId>,
    pub allow_loopback_exit_for_test: bool,
}

struct PeerUserspaceExit {
    stack: DirectBypassStack,
    reply_task: JoinHandle<()>,
}

impl PeerUserspaceExit {
    fn start(mtu: u16, link: Arc<PeerLink>) -> Self {
        let eff_mtu = mtu.clamp(576, USERSPACE_EXIT_MTU);
        let (reply_tx, mut reply_rx) = mpsc::channel::<Vec<u8>>(512);
        let stack = DirectBypassStack::start(eff_mtu, reply_tx);
        let reply_task = tokio::spawn(async move {
            while let Some(reply_pkt) = reply_rx.recv().await {
                if link.is_closed() {
                    break;
                }
                if let Err(e) = link.send_tun_packet(&reply_pkt).await {
                    trace!("userspace L3 exit reply send error: {e}");
                    if link.is_closed() {
                        break;
                    }
                }
            }
        });
        Self { stack, reply_task }
    }

    fn handle_packet(&self, pkt: Vec<u8>) {
        self.stack.handle_packet(pkt);
    }
}

impl Drop for PeerUserspaceExit {
    fn drop(&mut self) {
        self.stack.shutdown();
        self.reply_task.abort();
    }
}

/// Spawns a standalone TUN-less `Ch3` ingress pump that serves authorized L3 exit-node and
/// SD-WAN subnet-router packets via userspace TCP (`smoltcp`) + UDP NAT without requiring an
/// OS TUN adapter or admin/root privileges (e.g., non-admin Windows/macOS exit hosts).
pub fn spawn_userspace_ch3_exit_pump(
    peer: TunPeerLink,
    local_vip: Ipv4Addr,
    mut policy_rx: watch::Receiver<UserspaceExitPolicy>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let max_mss = USERSPACE_EXIT_MTU.saturating_sub(40);
        let mut userspace_exit: Option<PeerUserspaceExit> = None;
        loop {
            tokio::select! {
                changed = policy_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let policy = policy_rx.borrow().clone();
                    let is_mutual_exit = policy.client_exit_node == Some(peer.node_id);
                    if is_mutual_exit || (!policy.advertise_exit && policy.advertise_routes.is_empty()) {
                        userspace_exit = None;
                    }
                }
                maybe_pkt = peer.link.recv_tun_packet() => {
                    let Some(mut pkt) = maybe_pkt else {
                        break;
                    };
                    let policy = policy_rx.borrow().clone();
                    let is_mutual_exit = policy.client_exit_node == Some(peer.node_id);
                    if is_mutual_exit || (!policy.advertise_exit && policy.advertise_routes.is_empty()) {
                        userspace_exit = None;
                        continue;
                    }
                    let verdict = TunFirewall::check_ingress_with_routes_and_loopback(
                        &pkt,
                        local_vip,
                        peer.peer_vip,
                        false,
                        policy.advertise_exit,
                        &[],
                        &policy.advertise_routes,
                        &peer.permissions,
                        policy.allow_loopback_exit_for_test,
                    );
                    if verdict != FirewallVerdict::Allow {
                        trace!(
                            peer = %peer.node_id,
                            ?verdict,
                            "TUN-less TunFirewall dropped incoming Ch3 IP packet"
                        );
                        continue;
                    }
                    let Some(parsed) = parse_ipv4_packet(&pkt) else {
                        continue;
                    };
                    // Without a mounted OS TUN device, only transit exit/subnet packets
                    // (`dst_ip != local_vip`) can be forwarded via userspace NAT.
                    if parsed.dst_ip == local_vip {
                        continue;
                    }
                    clamp_tcp_syn_mss(&mut pkt, max_mss);
                    let nat = userspace_exit.get_or_insert_with(|| {
                        debug!(peer = %peer.node_id, peer_vip = %peer.peer_vip, "starting TUN-less userspace L3 exit/subnet NAT for peer");
                        PeerUserspaceExit::start(USERSPACE_EXIT_MTU, peer.link.clone())
                    });
                    nat.handle_packet(pkt);
                }
            }
        }
        drop(userspace_exit);
    })
}

const MAX_PENDING_PER_PEER: usize = 16;
const PENDING_PACKET_TTL: Duration = Duration::from_secs(3);
/// Per-peer exponential cooldown after failed on-demand TUN dials so background OS packets
/// toward an offline/unreachable peer cannot trigger repeated 5s UDP handshake storms.
const DIAL_BACKOFF_SECS: &[u64] = &[3, 6, 15, 30, 60];

fn dial_failure_backoff(consecutive_failures: u32) -> Duration {
    let idx = consecutive_failures
        .saturating_sub(1)
        .min((DIAL_BACKOFF_SECS.len() - 1) as u32) as usize;
    Duration::from_secs(DIAL_BACKOFF_SECS[idx])
}

pub type BoxDialFuture<'a> = Pin<Box<dyn Future<Output = Result<TunPeerLink, String>> + Send + 'a>>;

/// Active `PeerLink` bound to a peer's assigned virtual IP and effective firewall permissions.
#[derive(Clone)]
pub struct TunPeerLink {
    pub node_id: NodeId,
    pub peer_vip: Ipv4Addr,
    pub link: Arc<PeerLink>,
    pub permissions: EffectivePermissions,
}

/// Callback implemented by `node-core` / `ControllerSession` to establish an on-demand `PeerLink`
/// when the first outbound TUN packet targets a `Standby` peer.
pub trait TunDialer: Send + Sync {
    fn dial_tun_peer<'a>(&'a self, dst_node_id: NodeId, dst_vip: Ipv4Addr) -> BoxDialFuture<'a>;
}

#[derive(Debug, Clone)]
pub struct PeerTunEntry {
    pub node_id: NodeId,
    pub virtual_ip: Ipv4Addr,
}

#[derive(Debug, Clone)]
pub struct TunRouterConfig {
    pub local_vip: Ipv4Addr,
    pub exit_node: Option<NodeId>,
    pub bypass: ExitBypassPolicy,
    /// When `true` (Android `VpnService` with `addDisallowedApplication(getPackageName())`),
    /// public IPv4 packets matching `geoip:cn` or user `exclude_routes` that still enter TUN
    /// (e.g. the ~5,791 smaller China CIDRs beyond Android's 450-route Binder cap) are
    /// transparently forwarded via the local userspace TCP/UDP `DirectBypassStack` straight out
    /// the physical NIC instead of detouring through the overseas exit node.
    pub direct_bypass_enabled: bool,
}

struct PendingQueue {
    packets: VecDeque<(Vec<u8>, Instant)>,
}

impl PendingQueue {
    fn push(&mut self, pkt: Vec<u8>) {
        if self.packets.len() >= MAX_PENDING_PER_PEER {
            self.packets.pop_front();
        }
        self.packets.push_back((pkt, Instant::now()));
    }

    fn drain_fresh(&mut self) -> Vec<Vec<u8>> {
        let now = Instant::now();
        let mut out = Vec::new();
        while let Some((pkt, ts)) = self.packets.pop_front() {
            if now.duration_since(ts) <= PENDING_PACKET_TTL {
                out.push(pkt);
            }
        }
        out
    }
}

/// On-demand zero-trust L3 TUN router decoupled from control-plane transport specifics.
pub struct TunRouter {
    local_vip: Ipv4Addr,
    tun: Arc<dyn TunDevice>,
    peer_by_vip: Arc<RwLock<HashMap<Ipv4Addr, NodeId>>>,
    vip_by_peer: Arc<RwLock<HashMap<NodeId, Ipv4Addr>>>,
    exit_node: Arc<RwLock<Option<NodeId>>>,
    bypass: Arc<RwLock<ExitBypassPolicy>>,
    exit_dns: ExitDnsResolver,
    virtual_dns_nat: VirtualDnsNat,
    direct_bypass: Option<DirectBypassStack>,
    suppress_aaaa: bool,
    local_advertise_exit: Arc<RwLock<bool>>,
    local_advertise_routes: Arc<RwLock<Vec<Ipv4Cidr>>>,
    /// True only when OS-level kernel L3 IP forwarding + NAT (`iptables MASQUERADE` on Linux) is
    /// active. When false (Windows, macOS, mobile, or Linux without NAT privileges), inbound
    /// transit exit/subnet packets are forwarded transparently in userspace via `DirectBypassStack`.
    kernel_nat_active: Arc<AtomicBool>,
    allow_loopback_exit_test: Arc<AtomicBool>,
    exit_policy_tx: watch::Sender<u64>,
    /// Accepted remote SD-WAN subnet routes sorted descending by prefix_len (longest-prefix match).
    subnet_routes: Arc<RwLock<Vec<(Ipv4Cidr, NodeId)>>>,
    active_links: Arc<RwLock<HashMap<NodeId, Arc<PeerLink>>>>,
    /// Peers currently reported offline by the control plane; on-demand TUN dials are suppressed
    /// until the peer comes back online (avoiding noisy periodic dial timeouts on background OS probes).
    offline_peers: Arc<RwLock<HashSet<NodeId>>>,
    pending_packets: Arc<Mutex<HashMap<NodeId, PendingQueue>>>,
    dialing_peers: Arc<Mutex<HashSet<NodeId>>>,
    failed_dials: Arc<std::sync::Mutex<HashMap<NodeId, (u32, Instant)>>>,
    packet_tap: Arc<RwLock<Option<Arc<dyn PacketTap>>>>,
    tap_active: Arc<AtomicBool>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl TunRouter {
    pub fn start(
        cfg: TunRouterConfig,
        tun: Arc<dyn TunDevice>,
        dialer: Option<Arc<dyn TunDialer>>,
    ) -> Arc<Self> {
        let (dns_reply_tx, mut dns_reply_rx) = mpsc::channel::<Vec<u8>>(512);
        let (dns_forward_tx, mut dns_forward_rx) = mpsc::channel::<Vec<u8>>(FORWARD_QUEUE);
        let direct_bypass = cfg
            .direct_bypass_enabled
            .then(|| DirectBypassStack::start(tun.mtu(), dns_reply_tx.clone()));

        let (exit_policy_tx, _) = watch::channel(0u64);
        let router = Arc::new(Self {
            local_vip: cfg.local_vip,
            tun,
            peer_by_vip: Arc::new(RwLock::new(HashMap::new())),
            vip_by_peer: Arc::new(RwLock::new(HashMap::new())),
            exit_node: Arc::new(RwLock::new(cfg.exit_node)),
            bypass: Arc::new(RwLock::new(cfg.bypass)),
            exit_dns: ExitDnsResolver::new(),
            virtual_dns_nat: VirtualDnsNat::new(),
            direct_bypass,
            suppress_aaaa: cfg!(any(
                target_os = "android",
                target_env = "ohos",
                target_os = "windows"
            )),
            local_advertise_exit: Arc::new(RwLock::new(false)),
            local_advertise_routes: Arc::new(RwLock::new(Vec::new())),
            kernel_nat_active: Arc::new(AtomicBool::new(false)),
            allow_loopback_exit_test: Arc::new(AtomicBool::new(false)),
            exit_policy_tx,
            subnet_routes: Arc::new(RwLock::new(Vec::new())),
            active_links: Arc::new(RwLock::new(HashMap::new())),
            offline_peers: Arc::new(RwLock::new(HashSet::new())),
            pending_packets: Arc::new(Mutex::new(HashMap::new())),
            dialing_peers: Arc::new(Mutex::new(HashSet::new())),
            failed_dials: Arc::new(std::sync::Mutex::new(HashMap::new())),
            packet_tap: Arc::new(RwLock::new(None)),
            tap_active: Arc::new(AtomicBool::new(false)),
            tasks: Arc::new(Mutex::new(Vec::new())),
        });

        let r_reply = router.clone();
        let reply_task = tokio::spawn(async move {
            while let Some(reply_pkt) = dns_reply_rx.recv().await {
                r_reply.tap_packet(TunPacketDir::Ingress, &reply_pkt);
                if let Err(e) = r_reply.tun.write_packet(&reply_pkt).await {
                    debug!("TUN Split DNS write error: {e}");
                    break;
                }
            }
        });

        let r_fwd = router.clone();
        let dialer_fwd = dialer.clone();
        let fwd_task = tokio::spawn(async move {
            while let Some(pkt) = dns_forward_rx.recv().await {
                r_fwd.forward_egress_packet(pkt, &dialer_fwd).await;
            }
        });

        let r_clone = router.clone();
        let read_task = tokio::spawn(async move {
            r_clone
                .run_tun_egress_loop(dialer, dns_reply_tx, dns_forward_tx)
                .await;
        });
        if let Ok(mut guard) = router.tasks.try_lock() {
            guard.push(reply_task);
            guard.push(fwd_task);
            guard.push(read_task);
        }
        router
    }

    /// Attaches or clears an optional L3 packet tap (zero-lock fast path when none installed).
    pub fn set_packet_tap(&self, tap: Option<Arc<dyn PacketTap>>) {
        let present = tap.is_some();
        *self.packet_tap.write().unwrap() = tap;
        self.tap_active.store(present, Ordering::Release);
    }

    #[inline]
    fn tap_packet(&self, dir: TunPacketDir, pkt: &[u8]) {
        if !self.tap_active.load(Ordering::Relaxed) {
            return;
        }
        if let Some(ref tap) = *self.packet_tap.read().unwrap()
            && tap.is_active()
        {
            tap.on_packet(dir, pkt);
        }
    }

    /// Registers an authorized peer into the `/32` whitelist routing table.
    pub fn register_peer(&self, entry: PeerTunEntry) {
        self.peer_by_vip
            .write()
            .unwrap()
            .insert(entry.virtual_ip, entry.node_id);
        let prev = self
            .vip_by_peer
            .write()
            .unwrap()
            .insert(entry.node_id, entry.virtual_ip);
        if prev != Some(entry.virtual_ip) {
            self.failed_dials.lock().unwrap().remove(&entry.node_id);
        }
    }

    pub fn vip_for_peer(&self, node_id: &NodeId) -> Option<Ipv4Addr> {
        self.vip_by_peer.read().unwrap().get(node_id).copied()
    }

    /// Updates a peer's control-plane online availability. Offline peers skip on-demand TUN dials
    /// silently; returning online immediately clears any previous dial failure cooldown.
    pub fn set_peer_online(&self, node_id: NodeId, online: bool) {
        let mut offline = self.offline_peers.write().unwrap();
        if online {
            if offline.remove(&node_id) {
                self.failed_dials.lock().unwrap().remove(&node_id);
            }
        } else {
            offline.insert(node_id);
        }
    }

    fn notify_exit_policy_changed(&self) {
        self.exit_policy_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
    }

    pub fn set_exit_node(&self, exit_node: Option<NodeId>) {
        *self.exit_node.write().unwrap() = exit_node;
        self.exit_dns.clear_cache();
        self.virtual_dns_nat.clear();
        self.notify_exit_policy_changed();
    }

    pub fn current_exit_node(&self) -> Option<NodeId> {
        *self.exit_node.read().unwrap()
    }

    pub fn set_bypass_policy(&self, policy: ExitBypassPolicy) {
        *self.bypass.write().unwrap() = policy;
        self.exit_dns.clear_cache();
    }

    /// Resets dial failure cooldowns, flushes Split DNS cache, prunes closed links,
    /// and nudges live `PeerLink`s to rebind Relay / reprobe Direct paths immediately.
    pub fn on_network_changed(&self) {
        self.failed_dials.lock().unwrap().clear();
        self.exit_dns.clear_cache();
        let live_links: Vec<Arc<PeerLink>> = {
            let mut active = self.active_links.write().unwrap();
            active.retain(|_, link| !link.is_closed());
            active.values().cloned().collect()
        };
        for link in live_links {
            link.on_network_changed();
        }
    }

    pub fn bypass_policy(&self) -> ExitBypassPolicy {
        self.bypass.read().unwrap().clone()
    }

    pub fn set_advertise_exit(&self, enabled: bool) {
        *self.local_advertise_exit.write().unwrap() = enabled;
        self.notify_exit_policy_changed();
    }

    pub fn is_advertising_exit(&self) -> bool {
        *self.local_advertise_exit.read().unwrap()
    }

    pub fn set_advertise_routes(&self, routes: Vec<Ipv4Cidr>) {
        *self.local_advertise_routes.write().unwrap() = routes;
        self.notify_exit_policy_changed();
    }

    pub fn advertised_routes(&self) -> Vec<Ipv4Cidr> {
        self.local_advertise_routes.read().unwrap().clone()
    }

    pub fn set_kernel_nat_active(&self, active: bool) {
        let prev = self.kernel_nat_active.swap(active, Ordering::AcqRel);
        if prev != active {
            self.notify_exit_policy_changed();
        }
    }

    pub fn is_kernel_nat_active(&self) -> bool {
        self.kernel_nat_active.load(Ordering::Acquire)
    }

    pub fn is_userspace_nat_active(&self) -> bool {
        !self.is_kernel_nat_active()
            && (self.is_advertising_exit() || !self.local_advertise_routes.read().unwrap().is_empty())
    }

    #[doc(hidden)]
    pub fn set_allow_loopback_exit_for_test(&self, allow: bool) {
        self.allow_loopback_exit_test.store(allow, Ordering::Release);
    }

    /// Replaces the active remote SD-WAN subnet routing table, sorted by longest prefix first
    /// so more-specific routes (e.g. `/24`) deterministically beat broader routes (e.g. `/16`).
    pub fn set_subnet_routes(&self, mut routes: Vec<(Ipv4Cidr, NodeId)>) {
        routes.sort_by(|a, b| {
            b.0.prefix_len
                .cmp(&a.0.prefix_len)
                .then_with(|| a.0.network.cmp(&b.0.network))
                .then_with(|| a.1.cmp(&b.1))
        });
        routes.dedup_by(|a, b| a.0 == b.0);
        *self.subnet_routes.write().unwrap() = routes;
    }

    pub fn subnet_routes(&self) -> Vec<(Ipv4Cidr, NodeId)> {
        self.subnet_routes.read().unwrap().clone()
    }

    fn peer_subnet_routes(&self, peer_id: NodeId) -> Vec<Ipv4Cidr> {
        self.subnet_routes
            .read()
            .unwrap()
            .iter()
            .filter_map(|&(cidr, nid)| (nid == peer_id).then_some(cidr))
            .collect()
    }

    /// Returns real-time P2P path snapshots (`Direct` vs `Relay`, RTT, active remote addr)
    /// for every currently attached, non-closed TUN peer link.
    pub fn active_peer_snapshots(&self) -> Vec<(NodeId, astmora_p2p::PathSnapshot)> {
        self.active_links
            .read()
            .unwrap()
            .iter()
            .filter(|(_, link)| !link.is_closed())
            .map(|(&nid, link)| (nid, link.path_snapshot()))
            .collect()
    }

    /// Attaches an established `PeerLink` (outbound or inbound), flushes any buffered first packets,
    /// and starts the zero-trust ingress loop (`Ch3 -> TunFirewall -> MSS clamp -> OS TUN`).
    pub async fn attach_peer_link(self: &Arc<Self>, peer: TunPeerLink) {
        self.failed_dials.lock().unwrap().remove(&peer.node_id);
        self.register_peer(PeerTunEntry {
            node_id: peer.node_id,
            virtual_ip: peer.peer_vip,
        });
        self.active_links
            .write()
            .unwrap()
            .insert(peer.node_id, peer.link.clone());

        // Flush any first-packet queue accumulated while on-demand dial was in flight.
        let buffered = {
            let mut q = self.pending_packets.lock().await;
            q.remove(&peer.node_id)
                .map(|mut pq| pq.drain_fresh())
                .unwrap_or_default()
        };
        let max_mss = self.tun.mtu().saturating_sub(40);
        for mut pkt in buffered {
            clamp_tcp_syn_mss(&mut pkt, max_mss);
            let _ = peer.link.send_tun_packet(&pkt).await;
        }

        // Spawn ingress pump for this peer's `Ch3 (TunIp)` channel.
        let router = self.clone();
        let mut policy_rx = self.exit_policy_tx.subscribe();
        let pump = tokio::spawn(async move {
            let max_mss = router.tun.mtu().saturating_sub(40);
            let userspace_mtu = router.tun.mtu().clamp(576, USERSPACE_EXIT_MTU);
            let userspace_max_mss = userspace_mtu.saturating_sub(40);
            let mut userspace_exit: Option<PeerUserspaceExit> = None;

            loop {
                tokio::select! {
                    changed = policy_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                        let is_exit = *router.exit_node.read().unwrap() == Some(peer.node_id);
                        let local_is_exit = *router.local_advertise_exit.read().unwrap();
                        let local_has_subnets = !router.local_advertise_routes.read().unwrap().is_empty();
                        let kernel_nat = router.kernel_nat_active.load(Ordering::Acquire);
                        if kernel_nat || is_exit || (!local_is_exit && !local_has_subnets) {
                            userspace_exit = None;
                        }
                    }
                    maybe_pkt = peer.link.recv_tun_packet() => {
                        let Some(mut pkt) = maybe_pkt else {
                            break;
                        };
                        let is_exit = *router.exit_node.read().unwrap() == Some(peer.node_id);
                        let local_is_exit = *router.local_advertise_exit.read().unwrap();
                        let peer_subnets = router.peer_subnet_routes(peer.node_id);
                        let local_subnets = router.local_advertise_routes.read().unwrap().clone();
                        let allow_loopback = router.allow_loopback_exit_test.load(Ordering::Acquire);
                        let verdict = TunFirewall::check_ingress_with_routes_and_loopback(
                            &pkt,
                            router.local_vip,
                            peer.peer_vip,
                            is_exit,
                            local_is_exit,
                            &peer_subnets,
                            &local_subnets,
                            &peer.permissions,
                            allow_loopback,
                        );
                        if verdict != FirewallVerdict::Allow {
                            trace!(
                                peer = %peer.node_id,
                                ?verdict,
                                "TunFirewall dropped incoming Ch3 IP packet"
                            );
                            continue;
                        }
                        let Some(parsed) = parse_ipv4_packet(&pkt) else {
                            continue;
                        };
                        // Transit exit-node / subnet-router packet (`dst_ip != local_vip`) on a host
                        // without OS kernel L3 NAT (Windows, macOS, mobile, or unprivileged Linux):
                        // forward transparently in userspace via TCP (`smoltcp`) + UDP NAT so no
                        // ICS/RRAS or iptables privileges are required!
                        if parsed.dst_ip != router.local_vip
                            && !router.kernel_nat_active.load(Ordering::Acquire)
                        {
                            if is_exit {
                                trace!(
                                    peer = %peer.node_id,
                                    "dropping mutual exit-loop Ch3 packet"
                                );
                                continue;
                            }
                            clamp_tcp_syn_mss(&mut pkt, userspace_max_mss);
                            let nat = userspace_exit.get_or_insert_with(|| {
                                debug!(
                                    peer = %peer.node_id,
                                    peer_vip = %peer.peer_vip,
                                    mtu = userspace_mtu,
                                    "starting userspace L3 exit/subnet NAT for peer"
                                );
                                PeerUserspaceExit::start(userspace_mtu, peer.link.clone())
                            });
                            nat.handle_packet(pkt);
                            continue;
                        }
                        clamp_tcp_syn_mss(&mut pkt, max_mss);
                        if is_exit {
                            router.virtual_dns_nat.translate_ingress(&mut pkt);
                        }
                        router.tap_packet(TunPacketDir::Ingress, &pkt);
                        if let Err(e) = router.tun.write_packet(&pkt).await {
                            debug!("TUN write error: {e}");
                            break;
                        }
                    }
                }
            }
            drop(userspace_exit);
            let mut active = router.active_links.write().unwrap();
            if active
                .get(&peer.node_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &peer.link))
            {
                active.remove(&peer.node_id);
            }
        });
        self.tasks.lock().await.push(pump);
    }

    async fn run_tun_egress_loop(
        self: Arc<Self>,
        dialer: Option<Arc<dyn TunDialer>>,
        dns_reply_tx: mpsc::Sender<Vec<u8>>,
        dns_forward_tx: mpsc::Sender<Vec<u8>>,
    ) {
        let mut buf = vec![0u8; 65_535];

        while let Ok(n) = self.tun.read_packet(&mut buf).await {
            if n < 20 {
                continue;
            }
            let Some(parsed) = parse_ipv4_packet(&buf[..n]) else {
                continue;
            };
            self.tap_packet(TunPacketDir::Egress, &buf[..n]);

            // Smart Split DNS: when exit mode is active, reject opportunistic DoT/DoH probes
            // to our virtual DNS IPs (`100.100.100.53`/`.54`) with an immediate TCP RST, and
            // intercept UDP/53 queries so mainland domains resolve directly via domestic DNS
            // (and mobile IPv4-only exits suppress AAAA), while overseas domains are NAT'd to
            // `1.1.1.1`/`8.8.8.8` and forwarded cleanly through the exit node.
            if self.exit_node.read().unwrap().is_some() {
                if is_virtual_dns_ip(parsed.dst_ip)
                    && parsed.proto == L4Proto::Tcp
                    && parsed.dst_port != Some(53)
                {
                    if let Some(rst) = build_virtual_dns_tcp_rst(&buf[..n]) {
                        let _ = self.tun.write_packet(&rst).await;
                    }
                    continue;
                }
                if parsed.proto == L4Proto::Udp && parsed.dst_port == Some(53) {
                    let policy = Arc::new(self.bypass.read().unwrap().clone());
                    match self.exit_dns.intercept(
                        buf[..n].to_vec(),
                        self.tun.mtu(),
                        &policy,
                        self.suppress_aaaa,
                        &dns_reply_tx,
                        &dns_forward_tx,
                    ) {
                        InterceptOutcome::ReplyNow(reply) => {
                            self.tap_packet(TunPacketDir::Ingress, &reply);
                            let _ = self.tun.write_packet(&reply).await;
                            continue;
                        }
                        InterceptOutcome::HandledAsync => {
                            continue;
                        }
                        InterceptOutcome::NotClaimed(pkt) => {
                            self.forward_egress_packet(pkt, &dialer).await;
                            continue;
                        }
                    }
                }
            }

            // Direct userspace bypass for domestic (`geoip:cn`) & custom excluded public IPv4
            // packets that still entered TUN (e.g. Android's ~5,791 smaller China CIDRs that
            // exceed the 450-route Binder cap). Mesh peers & SD-WAN subnets always stay in PeerLink.
            if let Some(ref direct) = self.direct_bypass
                && self.exit_node.read().unwrap().is_some()
                && !is_virtual_dns_ip(parsed.dst_ip)
                && !self.is_mesh_or_subnet_dst(parsed.dst_ip)
            {
                let should_direct = self
                    .bypass
                    .read()
                    .unwrap()
                    .accepts_domestic_dns_ipv4(parsed.dst_ip);
                if should_direct {
                    direct.handle_packet(buf[..n].to_vec());
                    continue;
                }
            }

            let mut pkt = buf[..n].to_vec();
            let translated_dns =
                self.exit_node.read().unwrap().is_some() && self.virtual_dns_nat.translate_egress(&mut pkt);
            if !translated_dns && self.resolve_dst_node(parsed.dst_ip).is_none() {
                continue;
            }
            self.forward_egress_packet(pkt, &dialer).await;
        }
    }

    async fn forward_egress_packet(
        self: &Arc<Self>,
        mut pkt: Vec<u8>,
        dialer: &Option<Arc<dyn TunDialer>>,
    ) {
        if self.exit_node.read().unwrap().is_some() {
            self.virtual_dns_nat.translate_egress(&mut pkt);
        }
        let Some(parsed) = parse_ipv4_packet(&pkt) else {
            return;
        };
        let Some(dst_node_id) = self.resolve_dst_node(parsed.dst_ip) else {
            return;
        };
        let max_mss = self.tun.mtu().saturating_sub(40);
        clamp_tcp_syn_mss(&mut pkt, max_mss);

        let active = self.active_links.read().unwrap().get(&dst_node_id).cloned();
        if let Some(link) = active {
            if !link.is_closed() && link.send_tun_packet(&pkt).await.is_ok() {
                return;
            }
            let mut map = self.active_links.write().unwrap();
            if map
                .get(&dst_node_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &link))
            {
                map.remove(&dst_node_id);
            }
        }

        // Standby peer -> buffer first packet and trigger on-demand dial!
        let Some(dialer) = dialer.clone() else {
            return;
        };
        if self.offline_peers.read().unwrap().contains(&dst_node_id) {
            trace!(
                peer = %dst_node_id,
                "skipping on-demand TUN dial for offline peer"
            );
            return;
        }
        if let Some(&(_, retry_after)) = self.failed_dials.lock().unwrap().get(&dst_node_id)
            && Instant::now() < retry_after
        {
            trace!(
                peer = %dst_node_id,
                "skipping on-demand TUN dial during failure cooldown"
            );
            return;
        }
        {
            let mut q = self.pending_packets.lock().await;
            q.entry(dst_node_id)
                .or_insert_with(|| PendingQueue {
                    packets: VecDeque::with_capacity(MAX_PENDING_PER_PEER),
                })
                .push(pkt);
        }
        let should_dial = self.dialing_peers.lock().await.insert(dst_node_id);
        if should_dial {
            let router = self.clone();
            // IMPORTANT: For exit-node packets, `parsed.dst_ip` is a public internet IP,
            // NOT the exit node's `100.64.x.x` VIP! Always pass the peer's registered VIP
            // so `attach_peer_link` never clobbers `vip_by_peer[exit_node_id]`!
            let dst_vip = self.vip_for_peer(&dst_node_id).unwrap_or(parsed.dst_ip);
            tokio::spawn(async move {
                match dialer.dial_tun_peer(dst_node_id, dst_vip).await {
                    Ok(peer_link) => {
                        router.failed_dials.lock().unwrap().remove(&dst_node_id);
                        router.attach_peer_link(peer_link).await;
                    }
                    Err(err) => {
                        let (fails, cooldown) = {
                            let mut map = router.failed_dials.lock().unwrap();
                            let entry = map.entry(dst_node_id).or_insert((0, Instant::now()));
                            entry.0 = entry.0.saturating_add(1);
                            let wait = dial_failure_backoff(entry.0);
                            entry.1 = Instant::now() + wait;
                            (entry.0, wait)
                        };
                        warn!(
                            peer = %dst_node_id,
                            consecutive_failures = fails,
                            cooldown_secs = cooldown.as_secs(),
                            "on-demand TUN dial failed: {err}"
                        );
                        router.pending_packets.lock().await.remove(&dst_node_id);
                    }
                }
                router.dialing_peers.lock().await.remove(&dst_node_id);
            });
        }
    }

    fn is_mesh_or_subnet_dst(&self, dst_ip: Ipv4Addr) -> bool {
        if self.peer_by_vip.read().unwrap().contains_key(&dst_ip) {
            return true;
        }
        self.subnet_routes
            .read()
            .unwrap()
            .iter()
            .any(|&(cidr, _)| cidr.contains(dst_ip))
    }

    fn resolve_dst_node(&self, dst_ip: Ipv4Addr) -> Option<NodeId> {
        // 1. Exact `/32` virtual IP match for a registered mesh peer (highest priority).
        if let Some(&nid) = self.peer_by_vip.read().unwrap().get(&dst_ip) {
            return Some(nid);
        }
        // 2. Longest-Prefix-Match (LPM) remote SD-WAN subnet routes (e.g. `192.168.31.0/24`).
        for &(cidr, nid) in self.subnet_routes.read().unwrap().iter() {
            if cidr.contains(dst_ip) {
                return Some(nid);
            }
        }
        // 3. Active Exit Node fallback for public internet destinations.
        let exit = *self.exit_node.read().unwrap();
        if let Some(exit_id) = exit {
            // Bypass of `geoip:cn` and user public CIDRs is enforced by the OS routing table
            // (plus Split DNS). Once a public unicast IP packet has ALREADY entered the TUN fd
            // (e.g. one of the ~5,779 smaller CN /16–/24 CIDRs that could not fit under Android's
            // 450-route Binder cap), dropping it here would silently blackhole mainland services!
            // Fail open through the active exit node while still refusing non-routable local,
            // loopback, multicast, CGNAT, or bypassed LAN destinations.
            let bypass_lan = self.bypass.read().unwrap().bypass_lan;
            if is_routable_for_exit(dst_ip, bypass_lan) {
                return Some(exit_id);
            }
        }
        None
    }

    pub async fn shutdown(&self) {
        if let Some(ref db) = self.direct_bypass {
            db.shutdown();
        }
        let mut tasks = self.tasks.lock().await;
        for t in tasks.drain(..) {
            t.abort();
        }
    }
}

fn is_routable_for_exit(dst_ip: Ipv4Addr, bypass_lan: bool) -> bool {
    let [a, _, _, _] = dst_ip.octets();
    if dst_ip.is_unspecified()
        || a == 0
        || dst_ip.is_loopback()
        || dst_ip.is_link_local()
        || dst_ip.is_multicast()
        || dst_ip.is_broadcast()
        || a >= 240
        || astmora_p2p::link::is_overlay_virtual_ip(std::net::IpAddr::V4(dst_ip))
    {
        return false;
    }
    if bypass_lan && !is_routable_public_ipv4(dst_ip) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::memory_tun_pair;
    use astmora_identity::NodeKeypair;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingFailDialer {
        attempts: Arc<AtomicUsize>,
    }

    impl TunDialer for CountingFailDialer {
        fn dial_tun_peer<'a>(
            &'a self,
            _dst_node_id: NodeId,
            _dst_vip: Ipv4Addr,
        ) -> BoxDialFuture<'a> {
            let attempts = self.attempts.clone();
            Box::pin(async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err("connect timed out".to_string())
            })
        }
    }

    fn make_ipv4_udp_packet(src: Ipv4Addr, dst: Ipv4Addr) -> Vec<u8> {
        let mut pkt = vec![0u8; 28];
        pkt[0] = 0x45; // IPv4, IHL=5
        pkt[2..4].copy_from_slice(&(28u16).to_be_bytes());
        pkt[8] = 64; // TTL
        pkt[9] = 17; // UDP
        pkt[12..16].copy_from_slice(&src.octets());
        pkt[16..20].copy_from_slice(&dst.octets());
        pkt[20..22].copy_from_slice(&12345u16.to_be_bytes());
        pkt[22..24].copy_from_slice(&53u16.to_be_bytes());
        pkt[24..26].copy_from_slice(&8u16.to_be_bytes());
        pkt
    }

    #[test]
    fn dial_failure_backoff_scales_exponentially_and_caps() {
        assert_eq!(dial_failure_backoff(1), Duration::from_secs(3));
        assert_eq!(dial_failure_backoff(2), Duration::from_secs(6));
        assert_eq!(dial_failure_backoff(3), Duration::from_secs(15));
        assert_eq!(dial_failure_backoff(4), Duration::from_secs(30));
        assert_eq!(dial_failure_backoff(5), Duration::from_secs(60));
        assert_eq!(dial_failure_backoff(20), Duration::from_secs(60));
    }

    #[tokio::test]
    async fn failed_on_demand_dial_enters_cooldown_and_suppresses_dial_storm() {
        let (tun_router_side, tun_os_side) = memory_tun_pair(1400);
        let attempts = Arc::new(AtomicUsize::new(0));
        let dialer = Arc::new(CountingFailDialer {
            attempts: attempts.clone(),
        });

        let router = TunRouter::start(
            TunRouterConfig {
                local_vip: Ipv4Addr::new(100, 64, 0, 1),
                exit_node: None,
                bypass: ExitBypassPolicy::default(),
                direct_bypass_enabled: false,
            },
            Arc::new(tun_router_side),
            Some(dialer),
        );

        let peer_id = NodeKeypair::generate().node_id();
        let peer_vip = Ipv4Addr::new(100, 64, 0, 9);
        router.register_peer(PeerTunEntry {
            node_id: peer_id,
            virtual_ip: peer_vip,
        });

        let pkt = make_ipv4_udp_packet(Ipv4Addr::new(100, 64, 0, 1), peer_vip);
        // Send a burst of packets after the first dial fails; cooldown must keep total dials at 1!
        for _ in 0..15 {
            tun_os_side.write_packet(&pkt).await.unwrap();
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "failed on-demand dial must enter cooldown instead of redialing on every packet"
        );

        // Re-registering the same VIP (periodic AssetCatalog refresh) must NOT reset cooldown.
        router.register_peer(PeerTunEntry {
            node_id: peer_id,
            virtual_ip: peer_vip,
        });
        tun_os_side.write_packet(&pkt).await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        router.shutdown().await;
    }

    #[tokio::test]
    async fn exit_mode_forwards_non_excluded_china_ip_instead_of_blackholing() {
        let (tun_router_side, _tun_os_side) = memory_tun_pair(1400);
        let exit_id = NodeKeypair::generate().node_id();
        let router = TunRouter::start(
            TunRouterConfig {
                local_vip: Ipv4Addr::new(100, 64, 0, 5),
                exit_node: Some(exit_id),
                bypass: ExitBypassPolicy::default(), // bypass_lan=true, bypass_china_ips=true
                direct_bypass_enabled: false,
            },
            Arc::new(tun_router_side),
            None,
        );

        // Public China IPs outside Android's top-438 exclude routes (e.g. Meituan / Amap / Zhihu)
        // MUST fail-open to the active exit node if they reach TUN instead of being blackholed!
        assert_eq!(
            router.resolve_dst_node("101.236.69.56".parse().unwrap()),
            Some(exit_id)
        );
        assert_eq!(
            router.resolve_dst_node("106.11.28.33".parse().unwrap()),
            Some(exit_id)
        );
        assert_eq!(
            router.resolve_dst_node("43.242.197.211".parse().unwrap()),
            Some(exit_id)
        );
        assert_eq!(
            router.resolve_dst_node("1.1.1.1".parse().unwrap()),
            Some(exit_id)
        );

        // Non-routable LAN / loopback / multicast / unknown CGNAT must still NOT leak to exit.
        assert_eq!(router.resolve_dst_node("192.168.31.1".parse().unwrap()), None);
        assert_eq!(router.resolve_dst_node("127.0.0.1".parse().unwrap()), None);
        assert_eq!(router.resolve_dst_node("224.0.0.251".parse().unwrap()), None);
        assert_eq!(router.resolve_dst_node("100.64.0.99".parse().unwrap()), None);

        router.shutdown().await;
    }

    #[tokio::test]
    async fn subnet_router_uses_longest_prefix_match_and_works_without_exit_node() {
        let (tun_router_side, _tun_os_side) = memory_tun_pair(1400);
        let router = TunRouter::start(
            TunRouterConfig {
                local_vip: Ipv4Addr::new(100, 64, 0, 5),
                exit_node: None,
                bypass: ExitBypassPolicy::default(),
                direct_bypass_enabled: false,
            },
            Arc::new(tun_router_side),
            None,
        );

        let home_id = NodeKeypair::generate().node_id();
        let office_id = NodeKeypair::generate().node_id();
        let peer_id = NodeKeypair::generate().node_id();
        router.register_peer(PeerTunEntry {
            node_id: peer_id,
            virtual_ip: Ipv4Addr::new(100, 64, 0, 10),
        });

        // Broader /16 to office, more-specific /24 to home -> LPM must send 192.168.31.1 to home!
        router.set_subnet_routes(vec![
            ("192.168.0.0/16".parse().unwrap(), office_id),
            ("192.168.31.0/24".parse().unwrap(), home_id),
        ]);

        assert_eq!(
            router.resolve_dst_node("192.168.31.1".parse().unwrap()),
            Some(home_id)
        );
        assert_eq!(
            router.resolve_dst_node("192.168.10.5".parse().unwrap()),
            Some(office_id)
        );
        assert_eq!(
            router.resolve_dst_node("100.64.0.10".parse().unwrap()),
            Some(peer_id)
        );
        assert_eq!(router.resolve_dst_node("10.0.0.1".parse().unwrap()), None);

        router.shutdown().await;
    }

    #[tokio::test]
    async fn offline_peer_skips_on_demand_dial_and_resumes_when_online() {
        let (tun_router_side, tun_os_side) = memory_tun_pair(1400);
        let attempts = Arc::new(AtomicUsize::new(0));
        let dialer = Arc::new(CountingFailDialer {
            attempts: attempts.clone(),
        });
        let router = TunRouter::start(
            TunRouterConfig {
                local_vip: Ipv4Addr::new(100, 64, 0, 1),
                exit_node: None,
                bypass: ExitBypassPolicy::default(),
                direct_bypass_enabled: false,
            },
            Arc::new(tun_router_side),
            Some(dialer),
        );
        let peer_id = NodeKeypair::generate().node_id();
        let peer_vip = Ipv4Addr::new(100, 64, 0, 6);
        router.register_peer(PeerTunEntry {
            node_id: peer_id,
            virtual_ip: peer_vip,
        });
        router.set_peer_online(peer_id, false);

        // Packets to an offline peer must be silently skipped without dialing.
        let pkt = make_ipv4_udp_packet(Ipv4Addr::new(100, 64, 0, 1), peer_vip);
        for _ in 0..5 {
            tun_os_side.write_packet(&pkt).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 0);

        // Once the peer returns online, dialing resumes immediately.
        router.set_peer_online(peer_id, true);
        tun_os_side.write_packet(&pkt).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        router.shutdown().await;
    }

    #[tokio::test]
    async fn direct_bypass_diverts_small_china_cidrs_away_from_exit_node() {
        let (tun_router_side, tun_os_side) = memory_tun_pair(1280);
        let attempts = Arc::new(AtomicUsize::new(0));
        let dialer = Arc::new(CountingFailDialer {
            attempts: attempts.clone(),
        });
        let exit_id = NodeKeypair::generate().node_id();
        let router = TunRouter::start(
            TunRouterConfig {
                local_vip: Ipv4Addr::new(10, 123, 45, 5),
                exit_node: Some(exit_id),
                bypass: ExitBypassPolicy::default(), // bypass_china_ips=true
                direct_bypass_enabled: true,
            },
            Arc::new(tun_router_side),
            Some(dialer),
        );

        // China IPs that exceed Android's 450-route cap (Tencent Cloud 119.29/16, Meituan 103.37.144/20,
        // 101.236/16, 202.90.96/19, 125.94/15) MUST be intercepted by DirectBypassStack and NEVER dial exit!
        let china_ips = [
            Ipv4Addr::new(119, 29, 126, 181),
            Ipv4Addr::new(103, 37, 155, 15),
            Ipv4Addr::new(101, 236, 69, 94),
            Ipv4Addr::new(202, 90, 108, 60),
            Ipv4Addr::new(125, 94, 247, 186),
        ];
        for dst in china_ips {
            // Use UDP/443 (non-53) so Split-DNS doesn't catch it; DirectBypassStack must catch it!
            let mut pkt = make_ipv4_udp_packet(Ipv4Addr::new(10, 123, 45, 5), dst);
            pkt[22..24].copy_from_slice(&443u16.to_be_bytes());
            tun_os_side.write_packet(&pkt).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            0,
            "domestic China IPs must never trigger overseas exit dial when direct_bypass_enabled=true"
        );

        // Overseas IP MUST still trigger the exit node dial.
        let mut overseas = make_ipv4_udp_packet(Ipv4Addr::new(10, 123, 45, 5), Ipv4Addr::new(142, 250, 101, 188));
        overseas[22..24].copy_from_slice(&443u16.to_be_bytes());
        tun_os_side.write_packet(&overseas).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "overseas IP must still route through exit_node"
        );

        router.shutdown().await;
    }

    struct RecordingTap {
        active: AtomicBool,
        packets: std::sync::Mutex<Vec<(TunPacketDir, Vec<u8>)>>,
    }

    impl PacketTap for RecordingTap {
        fn is_active(&self) -> bool {
            self.active.load(Ordering::Relaxed)
        }
        fn on_packet(&self, dir: TunPacketDir, pkt: &[u8]) {
            self.packets.lock().unwrap().push((dir, pkt.to_vec()));
        }
    }

    #[tokio::test]
    async fn packet_tap_records_egress_packets_when_active() {
        let (tun_router_side, tun_os_side) = memory_tun_pair(1280);
        let tap = Arc::new(RecordingTap {
            active: AtomicBool::new(true),
            packets: std::sync::Mutex::new(Vec::new()),
        });
        let router = TunRouter::start(
            TunRouterConfig {
                local_vip: Ipv4Addr::new(10, 123, 45, 5),
                exit_node: None,
                bypass: ExitBypassPolicy::default(),
                direct_bypass_enabled: false,
            },
            Arc::new(tun_router_side),
            None,
        );
        router.set_packet_tap(Some(tap.clone()));

        let pkt = make_ipv4_udp_packet(Ipv4Addr::new(10, 123, 45, 5), Ipv4Addr::new(10, 123, 45, 9));
        tun_os_side.write_packet(&pkt).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(tap.packets.lock().unwrap().len(), 1);
        assert_eq!(tap.packets.lock().unwrap()[0].0, TunPacketDir::Egress);

        tap.active.store(false, Ordering::Relaxed);
        tun_os_side.write_packet(&pkt).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(tap.packets.lock().unwrap().len(), 1);

        router.shutdown().await;
    }

    #[tokio::test]
    async fn network_changed_clears_failed_dial_cooldown_immediately() {
        let (tun_router_side, tun_os_side) = memory_tun_pair(1400);
        let attempts = Arc::new(AtomicUsize::new(0));
        let dialer = Arc::new(CountingFailDialer {
            attempts: attempts.clone(),
        });

        let router = TunRouter::start(
            TunRouterConfig {
                local_vip: Ipv4Addr::new(100, 64, 0, 1),
                exit_node: None,
                bypass: ExitBypassPolicy::default(),
                direct_bypass_enabled: false,
            },
            Arc::new(tun_router_side),
            Some(dialer),
        );

        let peer_id = NodeKeypair::generate().node_id();
        let peer_vip = Ipv4Addr::new(100, 64, 0, 9);
        router.register_peer(PeerTunEntry {
            node_id: peer_id,
            virtual_ip: peer_vip,
        });

        let pkt = make_ipv4_udp_packet(Ipv4Addr::new(100, 64, 0, 1), peer_vip);
        tun_os_side.write_packet(&pkt).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        // Cooldown prevents immediate second dial.
        tun_os_side.write_packet(&pkt).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        // Network change resets cooldown so next packet dials right away.
        router.on_network_changed();
        tun_os_side.write_packet(&pkt).await.unwrap();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        router.shutdown().await;
    }
}

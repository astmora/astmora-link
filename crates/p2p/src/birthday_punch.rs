//! On-demand symmetric-NAT birthday-attack UDP hole punching, keyed strictly by `NodeId`.
//!
//! Adapted cleanly from `astmora-link` without TUN coupling, global statics, or shared PSK.
//! Only escalates when a peer stays stuck on relay after normal direct probes fail.

use astmora_identity::NodeId;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

pub const BIRTHDAY_SOCKET_COUNT: usize = 32;
pub const BIRTHDAY_SPRAY_PORTS: usize = 64;
pub const BIRTHDAY_WINDOW: Duration = Duration::from_secs(3);
pub const BIRTHDAY_ESCALATION_DELAY: Duration = Duration::from_secs(20);
pub const BIRTHDAY_SYMMETRIC_ESCALATION_DELAY: Duration = Duration::from_secs(10);
pub const BIRTHDAY_MAX_ROUNDS: usize = 3;
pub const BIRTHDAY_ROUND_GAP: Duration = Duration::from_secs(2);
pub const BIRTHDAY_COOLDOWN_INITIAL: Duration = Duration::from_secs(5 * 60);
pub const BIRTHDAY_COOLDOWN_MAX: Duration = Duration::from_secs(15 * 60);
pub const BIRTHDAY_SPRAY_PACE_BATCH: usize = 4;
pub const BIRTHDAY_SPRAY_PACE_INTERVAL: Duration = Duration::from_millis(50);

const MAX_KNOWN_TARGET_ENDPOINTS: usize = 4;
const MAX_TARGET_PUBLIC_IPS: usize = 2;
const PEER_RETENTION: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BirthdayRole {
    /// Opens `M` temporary UDP sockets aimed at peer's known public endpoints.
    Opener,
    /// Sprays `K` paced authenticated probes toward pseudo-random ephemeral ports on peer's public IP.
    Sprayer,
    /// Half opener + half sprayer for symmetric-to-symmetric NAT pairs.
    Hybrid,
}

impl BirthdayRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Opener => "opener",
            Self::Sprayer => "sprayer",
            Self::Hybrid => "hybrid",
        }
    }
}

pub fn choose_birthday_role(
    local_node_id: NodeId,
    remote_node_id: NodeId,
    local_symmetric: bool,
    remote_symmetric: bool,
    round: usize,
) -> BirthdayRole {
    if round >= 2 {
        return BirthdayRole::Hybrid;
    }
    let round_zero = if local_symmetric && !remote_symmetric {
        BirthdayRole::Opener
    } else if !local_symmetric && remote_symmetric {
        BirthdayRole::Sprayer
    } else if local_node_id < remote_node_id {
        BirthdayRole::Opener
    } else {
        BirthdayRole::Sprayer
    };
    if round == 0 {
        round_zero
    } else {
        match round_zero {
            BirthdayRole::Opener => BirthdayRole::Sprayer,
            BirthdayRole::Sprayer => BirthdayRole::Opener,
            BirthdayRole::Hybrid => BirthdayRole::Hybrid,
        }
    }
}

/// Generates `count` unique non-zero pseudo-random ephemeral target ports:
/// 75% in `[32768..=65535]` (modern Linux/Android/Windows/CGNAT) and 25% in `[1024..=32767]`.
pub fn generate_birthday_ports(seed: u64, count: usize, exclude: &[u16]) -> Vec<u16> {
    const HIGH_START: u32 = 32_768;
    const HIGH_LEN: u32 = 32_768;
    const LOW_START: u32 = 1_024;
    const LOW_LEN: u32 = 31_744;

    if count == 0 {
        return Vec::new();
    }
    let excluded: HashSet<u16> = exclude.iter().copied().collect();
    let mut selected = Vec::with_capacity(count);
    let mut seen = HashSet::with_capacity(count);

    let high_target = (count * 3) / 4;
    let mixed = seed ^ seed.rotate_left(23) ^ 0x9e37_79b9_7f4a_7c15;

    let mut fill_band = |start: u32, len: u32, band_seed: u64, target_total: usize| {
        let offset = (band_seed as u32) % len;
        let mut step = (((band_seed >> 32) as u32) % len).max(1);
        while gcd_u32(step, len) != 1 {
            step = if step + 1 >= len { 1 } else { step + 1 };
        }
        for idx in 0..len {
            if selected.len() >= target_total {
                break;
            }
            let port = (start
                + ((u64::from(offset) + u64::from(step) * u64::from(idx)) % u64::from(len)) as u32)
                as u16;
            if port != 0 && !excluded.contains(&port) && seen.insert(port) {
                selected.push(port);
            }
        }
    };

    fill_band(HIGH_START, HIGH_LEN, mixed, high_target);
    fill_band(
        LOW_START,
        LOW_LEN,
        mixed.rotate_left(31) ^ 0x517c_c1b7_2722_0a95,
        count,
    );
    fill_band(HIGH_START, HIGH_LEN, mixed ^ 0xa076_1d64_78bd_642f, count);
    selected
}

#[derive(Debug, Clone)]
pub struct BirthdayPeerInput {
    pub node_id: NodeId,
    pub session_id: u64,
    pub direct_usable: bool,
    pub remote_symmetric: bool,
    pub public_ipv4_endpoints: Vec<SocketAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BirthdayPunchPlan {
    pub target_node_id: NodeId,
    pub session_id: u64,
    pub role: BirthdayRole,
    pub round: usize,
    pub socket_count: usize,
    pub spray_ports: Vec<u16>,
    pub target_public_ips: Vec<IpAddr>,
    pub known_target_endpoints: Vec<SocketAddr>,
}

#[derive(Debug, Clone)]
struct PeerPunchState {
    first_relay_only_at: Option<Instant>,
    session_id: u64,
    public_ip_fingerprint: Vec<IpAddr>,
    rounds_attempted: usize,
    failed_campaigns: u32,
    next_allowed_at: Option<Instant>,
    last_observed_at: Instant,
}

#[derive(Default)]
pub struct BirthdayPunchScheduler {
    peers: HashMap<NodeId, PeerPunchState>,
    cursor: usize,
}

impl BirthdayPunchScheduler {
    pub fn clear_peer(&mut self, node_id: NodeId) {
        self.peers.remove(&node_id);
    }

    /// Selects at most one relay-stuck peer eligible for the next birthday-punch round.
    pub fn select_next_peer(
        &mut self,
        local_node_id: NodeId,
        local_symmetric: bool,
        peers: &[BirthdayPeerInput],
        now: Instant,
    ) -> Option<BirthdayPunchPlan> {
        self.peers.retain(|_, st| {
            now.saturating_duration_since(st.last_observed_at) <= PEER_RETENTION
        });

        let mut eligible = Vec::new();
        for peer in peers {
            if peer.node_id == local_node_id || peer.session_id == 0 {
                continue;
            }
            if peer.direct_usable {
                if let Some(st) = self.peers.get_mut(&peer.node_id) {
                    st.first_relay_only_at = None;
                    st.last_observed_at = now;
                }
                continue;
            }
            let mut endpoints: Vec<SocketAddr> = peer
                .public_ipv4_endpoints
                .iter()
                .copied()
                .filter(|addr| is_public_ipv4_endpoint(*addr))
                .collect();
            endpoints.sort_unstable();
            endpoints.dedup();
            if endpoints.is_empty() {
                continue;
            }
            let mut public_ips: Vec<IpAddr> = endpoints.iter().map(SocketAddr::ip).collect();
            public_ips.sort_unstable();
            public_ips.dedup();
            public_ips.truncate(MAX_TARGET_PUBLIC_IPS);
            endpoints.truncate(MAX_KNOWN_TARGET_ENDPOINTS);

            let state = self.peers.entry(peer.node_id).or_insert_with(|| PeerPunchState {
                first_relay_only_at: Some(now),
                session_id: peer.session_id,
                public_ip_fingerprint: public_ips.clone(),
                rounds_attempted: 0,
                failed_campaigns: 0,
                next_allowed_at: None,
                last_observed_at: now,
            });
            state.last_observed_at = now;
            if state.session_id != peer.session_id || state.public_ip_fingerprint != public_ips {
                state.session_id = peer.session_id;
                state.public_ip_fingerprint = public_ips.clone();
                state.first_relay_only_at = Some(now);
                state.rounds_attempted = 0;
                state.failed_campaigns = 0;
                state.next_allowed_at = None;
            }
            let first = *state.first_relay_only_at.get_or_insert(now);
            let delay = if local_symmetric || peer.remote_symmetric {
                BIRTHDAY_SYMMETRIC_ESCALATION_DELAY
            } else {
                BIRTHDAY_ESCALATION_DELAY
            };
            if now.saturating_duration_since(first) < delay {
                continue;
            }
            if state.next_allowed_at.is_some_and(|next| now < next) {
                continue;
            }
            eligible.push((peer, endpoints, public_ips));
        }

        if eligible.is_empty() {
            return None;
        }
        let idx = self.cursor % eligible.len();
        self.cursor = self.cursor.wrapping_add(1);
        let (peer, endpoints, public_ips) = &eligible[idx];
        let state = self.peers.get_mut(&peer.node_id)?;
        let round = state.rounds_attempted;
        let role = choose_birthday_role(
            local_node_id,
            peer.node_id,
            local_symmetric,
            peer.remote_symmetric,
            round,
        );
        let exclude_ports: Vec<u16> = endpoints.iter().map(SocketAddr::port).collect();
        let seed = birthday_seed(
            local_node_id,
            peer.node_id,
            peer.session_id,
            state.failed_campaigns,
            round,
        );
        let (socket_count, spray_count) = match role {
            BirthdayRole::Opener => (BIRTHDAY_SOCKET_COUNT, 0),
            BirthdayRole::Sprayer => (0, BIRTHDAY_SPRAY_PORTS),
            BirthdayRole::Hybrid => (BIRTHDAY_SOCKET_COUNT / 2, BIRTHDAY_SPRAY_PORTS / 2),
        };
        let spray_ports = generate_birthday_ports(seed, spray_count, &exclude_ports);

        state.rounds_attempted += 1;
        if state.rounds_attempted >= BIRTHDAY_MAX_ROUNDS {
            state.rounds_attempted = 0;
            state.failed_campaigns = state.failed_campaigns.saturating_add(1);
            let shift = (state.failed_campaigns - 1).min(4);
            let cooldown = BIRTHDAY_COOLDOWN_INITIAL
                .saturating_mul(1u32 << shift)
                .min(BIRTHDAY_COOLDOWN_MAX);
            state.next_allowed_at = Some(now + cooldown);
        } else {
            state.next_allowed_at = Some(now + BIRTHDAY_WINDOW + BIRTHDAY_ROUND_GAP);
        }

        Some(BirthdayPunchPlan {
            target_node_id: peer.node_id,
            session_id: peer.session_id,
            role,
            round,
            socket_count,
            spray_ports,
            target_public_ips: public_ips.clone(),
            known_target_endpoints: endpoints.clone(),
        })
    }
}

pub fn is_public_ipv4_endpoint(addr: SocketAddr) -> bool {
    let IpAddr::V4(ip) = addr.ip() else {
        return false;
    };
    if addr.port() == 0 {
        return false;
    }
    let [a, b, ..] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || (a == 100 && (64..=127).contains(&b))
        || a >= 240)
}

fn birthday_seed(
    local: NodeId,
    remote: NodeId,
    session_id: u64,
    campaign: u32,
    round: usize,
) -> u64 {
    let mut h = blake3::Hasher::new();
    h.update(b"astmora-link/birthday-punch/v1\0");
    h.update(local.as_bytes());
    h.update(remote.as_bytes());
    h.update(&session_id.to_be_bytes());
    h.update(&campaign.to_be_bytes());
    h.update(&(round as u64).to_be_bytes());
    u64::from_be_bytes(h.finalize().as_bytes()[..8].try_into().unwrap())
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_identity::NodeKeypair;

    #[test]
    fn birthday_ports_respect_ratio_uniqueness_and_exclusions() {
        let ports = generate_birthday_ports(0x1234_5678, 64, &[40000, 50000]);
        assert_eq!(ports.len(), 64);
        assert!(!ports.contains(&40000));
        assert!(!ports.contains(&50000));
        assert_eq!(ports.iter().collect::<HashSet<_>>().len(), 64);
        let high_count = ports.iter().filter(|&&p| p >= 32_768).count();
        assert_eq!(high_count, 48);
    }

    #[test]
    fn scheduler_escalates_and_alternates_roles_by_node_id() {
        let a = NodeKeypair::generate().node_id();
        let b = NodeKeypair::generate().node_id();
        let mut sched = BirthdayPunchScheduler::default();
        let start = Instant::now();
        let input = vec![BirthdayPeerInput {
            node_id: b,
            session_id: 999,
            direct_usable: false,
            remote_symmetric: true,
            public_ipv4_endpoints: vec!["198.51.100.7:41234".parse().unwrap()],
        }];

        // Initial observation at t=0 records relay-only start; at t=5s still within 10s symmetric delay.
        assert!(sched.select_next_peer(a, false, &input, start).is_none());
        assert!(sched.select_next_peer(a, false, &input, start + Duration::from_secs(5)).is_none());

        // Round 0 at t=11s -> Sprayer (since remote is symmetric, local is cone).
        let r0 = sched
            .select_next_peer(a, false, &input, start + Duration::from_secs(11))
            .unwrap();
        assert_eq!(r0.round, 0);
        assert_eq!(r0.role, BirthdayRole::Sprayer);
        assert_eq!(r0.spray_ports.len(), BIRTHDAY_SPRAY_PORTS);

        // Round 1 after window+gap -> Opener.
        let r1 = sched
            .select_next_peer(a, false, &input, start + Duration::from_secs(17))
            .unwrap();
        assert_eq!(r1.round, 1);
        assert_eq!(r1.role, BirthdayRole::Opener);
        assert_eq!(r1.socket_count, BIRTHDAY_SOCKET_COUNT);

        // Round 2 -> Hybrid, then enters 5-minute cooldown.
        let r2 = sched
            .select_next_peer(a, false, &input, start + Duration::from_secs(23))
            .unwrap();
        assert_eq!(r2.round, 2);
        assert_eq!(r2.role, BirthdayRole::Hybrid);
        assert!(sched
            .select_next_peer(a, false, &input, start + Duration::from_secs(30))
            .is_none());
    }
}

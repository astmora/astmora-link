//! On-demand `PeerLink` session engine with Relay Head-Start + Concurrent Direct Probing
//! and atomic Path Migration (`Relay -> Direct` without disconnecting active `Ch2` streams).

use crate::birthday_punch::{
    BIRTHDAY_COOLDOWN_INITIAL, BIRTHDAY_COOLDOWN_MAX, BIRTHDAY_ESCALATION_DELAY,
    BIRTHDAY_MAX_ROUNDS, BIRTHDAY_ROUND_GAP, BIRTHDAY_SOCKET_COUNT, BIRTHDAY_SPRAY_PACE_BATCH,
    BIRTHDAY_SPRAY_PACE_INTERVAL, BIRTHDAY_SPRAY_PORTS, BIRTHDAY_WINDOW, BirthdayRole,
    generate_birthday_ports, is_public_ipv4_endpoint,
};
use crate::mux::{PeerStream, StreamHeader, StreamMux};
use crate::noise::{HandshakeInitPayload, HandshakeRespPayload, PendingResponderHandshake};
use crate::relay::{encode_relay_bind, is_relay_bind_ack};
use crate::wire::{Channel, HEADER_LEN, OuterHeader, P2pError, PktType, SessionCipher, make_nonce};
use astmora_identity::{
    CapabilityTicket, Ed25519PublicKey, EffectivePermissions, InboundConfirmation,
    LocalSovereigntyPolicy, NodeId, NodeKeypair, SignedRelayTicket, SignedTicket, TicketVerifier,
    X25519PublicKey,
};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use x25519_dalek::{PublicKey as RawX25519Pub, StaticSecret};
use zeroize::Zeroizing;

const DIRECT_UPGRADE_REQUIRED_ACKS: u32 = 2;
/// Exponential retry offsets (from connect start) for `HandshakeInit`:
/// 7 bursts over 5s instead of 41 fixed 120ms bursts (83% fewer UDP packets on failure,
/// while preserving instant 0ms first-shot 1-RTT connect and fast 150ms/350ms recovery).
const HANDSHAKE_RETRY_OFFSETS_MS: &[u64] = &[0, 150, 350, 700, 1200, 2000, 3200];
/// Active-path keepalive cadence on Direct path (2 pps; failover in <=2.5s via 5 missed probes).
const PROBE_INTERVAL: Duration = Duration::from_millis(500);
/// Active-path keepalive cadence while on Relay (1 pps; keeps NAT/relay pinholes warm quietly).
const RELAY_KEEPALIVE_INTERVAL: Duration = Duration::from_millis(1000);
/// If a Relay-active link receives nothing for this long (e.g. client NAT IP/port roamed on Wi-Fi/5G
/// switch), re-send `RelayBind` every `RELAY_REBIND_INTERVAL` to re-register the new NAT mapping.
const RELAY_REBIND_AFTER_SILENCE: Duration = Duration::from_secs(3);
const RELAY_REBIND_INTERVAL: Duration = Duration::from_secs(3);
/// Fast-fail unresponsive Relay (or Relay-less Direct) sessions after 12s so higher layers like
/// `TunRouter` can redial promptly instead of waiting 180s on `DEFAULT_IDLE_TIMEOUT`.
const RELAY_DEAD_TIMEOUT: Duration = Duration::from_secs(12);
/// Periodic alternate-candidate RTT check on Direct path (60 * 500ms = 30s).
const MULTIPATH_REPROBE_EVERY_TICKS: u64 = 60;
const DIRECT_FAILOVER_TIMEOUT: Duration = Duration::from_millis(2500);
const DIRECT_FAILOVER_MISSED_PROBES: u32 = 5;
const DIRECT_TO_RELAY_FOLLOW_COOLDOWN: Duration = Duration::from_millis(500);
/// Sustained healthy Direct delivery window required before a candidate's per-address
/// failover backoff streak resets back to the initial tier.
const DIRECT_HEALTHY_RESET_WINDOW: Duration = Duration::from_secs(30);
/// Inactivity window after a candidate's last Direct failover before its stale streak
/// record decays and is pruned from memory (must exceed the max 300s backoff).
const DIRECT_FAILOVER_STREAK_DECAY: Duration = Duration::from_secs(600);
/// Hard cap on tracked per-address failover backoff entries to prevent unbounded growth.
const MAX_FAILED_DIRECT_BACKOFF_ENTRIES: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const UDP_RECV_BUF_BYTES: usize = 8 * 1024 * 1024;
const UDP_SEND_BUF_BYTES: usize = 4 * 1024 * 1024;
const PACKET_CHANNEL_CAP: usize = 4096;

/// Default MoraLink overlay IPv4 CIDR (`10.123.45.0/24`).
pub const DEFAULT_OVERLAY_CIDR: &str = "10.123.45.0/24";

/// Active overlay IPv4 `(network_u32 << 32) | prefix_len` configured by the control plane.
/// Initialized to `10.123.45.0/24` and updated dynamically whenever a server starts or a node
/// authenticates against a server configured with `--overlay-cidr`.
static ACTIVE_OVERLAY_CIDR: AtomicU64 = AtomicU64::new(
    (((10u32 << 24) | (123u32 << 16) | (45u32 << 8)) as u64) << 32 | 24u64,
);

/// Parses a valid IPv4 overlay CIDR (`/8..=/30`) into canonical `(network, prefix_len)`.
pub fn parse_overlay_cidr(raw: &str) -> Option<(Ipv4Addr, u8)> {
    let (ip_s, pfx_s) = raw.trim().split_once('/')?;
    let ip: Ipv4Addr = ip_s.trim().parse().ok()?;
    let pfx: u8 = pfx_s.trim().parse().ok()?;
    if !(8..=30).contains(&pfx) {
        return None;
    }
    let mask = !0u32 << (32 - pfx);
    let net = Ipv4Addr::from(u32::from(ip) & mask);
    let [a, b, _, _] = net.octets();
    if a == 0 || a == 127 || (a == 169 && b == 254) || a >= 224 {
        return None;
    }
    Some((net, pfx))
}

/// Updates the process-wide active overlay IPv4 CIDR used to prevent P2P tunnel-in-tunnel loops.
pub fn set_overlay_cidr(net: Ipv4Addr, prefix_len: u8) {
    if !(8..=30).contains(&prefix_len) {
        return;
    }
    let mask = !0u32 << (32 - prefix_len);
    let canonical = u32::from(net) & mask;
    ACTIVE_OVERLAY_CIDR.store(((canonical as u64) << 32) | (prefix_len as u64), Ordering::Release);
}

/// Convenience wrapper parsing and applying an overlay CIDR string (returns `true` if valid).
pub fn set_overlay_cidr_str(raw: &str) -> bool {
    if let Some((net, pfx)) = parse_overlay_cidr(raw) {
        set_overlay_cidr(net, pfx);
        true
    } else {
        false
    }
}

/// Returns the active overlay `(network, prefix_len)`.
pub fn overlay_cidr() -> (Ipv4Addr, u8) {
    let packed = ACTIVE_OVERLAY_CIDR.load(Ordering::Acquire);
    let net = Ipv4Addr::from((packed >> 32) as u32);
    let pfx = (packed & 0xff) as u8;
    (net, pfx)
}

/// Additional co-resident overlay / VPN / TUN / container IPv4 CIDRs (e.g. EasyTier, WireGuard,
/// Docker bridges, Windows Hyper-V vEthernet) registered dynamically by the host runtime so
/// MoraLink never advertises or punches through another overlay's virtual subnet.
static EXTRA_OVERLAY_CIDRS: OnceLock<RwLock<Vec<(Ipv4Addr, u8)>>> = OnceLock::new();

fn extra_overlay_cidrs_lock() -> &'static RwLock<Vec<(Ipv4Addr, u8)>> {
    EXTRA_OVERLAY_CIDRS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Replaces the dynamically detected co-resident overlay/virtual IPv4 CIDR exclusion list.
/// Loopback, unspecified, and `/0` prefixes are ignored for safety.
pub fn set_extra_overlay_cidrs(cidrs: Vec<(Ipv4Addr, u8)>) {
    let mut cleaned = Vec::new();
    for (ip, pfx) in cidrs {
        if !(8..=32).contains(&pfx) {
            continue;
        }
        let mask = if pfx == 32 { !0u32 } else { !0u32 << (32 - pfx) };
        let net = Ipv4Addr::from(u32::from(ip) & mask);
        let [a, ..] = net.octets();
        if a == 0 || a == 127 || a >= 224 {
            continue;
        }
        if !cleaned.contains(&(net, pfx)) {
            cleaned.push((net, pfx));
        }
    }
    *extra_overlay_cidrs_lock()
        .write()
        .unwrap_or_else(|e| e.into_inner()) = cleaned;
}

/// Returns a snapshot of currently registered extra co-resident overlay IPv4 CIDRs.
pub fn extra_overlay_cidrs() -> Vec<(Ipv4Addr, u8)> {
    extra_overlay_cidrs_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Returns `true` when `ip` lies inside MoraLink's active overlay CIDR (default `10.123.45.0/24`),
/// legacy CGNAT overlay (`100.64.0.0/10`), APIPA link-local (`169.254.0.0/16`), RFC 2544
/// benchmarking/proxy-TUN space (`198.18.0.0/15`, widely used by Clash/Mihomo/sing-box), or any
/// dynamically registered co-resident VPN/TUN/container subnet.
pub fn is_overlay_virtual_ip(ip: IpAddr) -> bool {
    let v4 = match ip {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => mapped,
            None => return false,
        },
    };
    if v4.is_loopback() || v4.is_unspecified() {
        return false;
    }
    let [a, b, _, _] = v4.octets();
    if (a == 100 && (64..=127).contains(&b))
        || (a == 169 && b == 254)
        || (a == 198 && (b == 18 || b == 19))
    {
        return true;
    }
    let (net, pfx) = overlay_cidr();
    let mask = if pfx == 0 { 0u32 } else { !0u32 << (32 - pfx) };
    if (u32::from(v4) & mask) == u32::from(net) {
        return true;
    }
    let guard = extra_overlay_cidrs_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner());
    guard.iter().any(|&(enet, epfx)| {
        let emask = if epfx == 32 { !0u32 } else { !0u32 << (32 - epfx) };
        (u32::from(v4) & emask) == u32::from(enet)
    })
}

fn is_in_excluded_cidrs(ip: IpAddr, cidrs: &[(Ipv4Addr, u8)]) -> bool {
    if cidrs.is_empty() {
        return false;
    }
    let v4 = match ip {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => mapped,
            None => return false,
        },
    };
    if v4.is_loopback() || v4.is_unspecified() {
        return false;
    }
    cidrs.iter().any(|&(net, pfx)| {
        if !(8..=32).contains(&pfx) {
            return false;
        }
        let mask = if pfx == 32 { !0u32 } else { !0u32 << (32 - pfx) };
        (u32::from(v4) & mask) == (u32::from(net) & mask)
    })
}

/// Returns `true` when `addr` lies inside MoraLink's own overlay CIDR (default `10.123.45.0/24`),
/// legacy CGNAT overlay (`100.64.0.0/10`), or APIPA link-local (`169.254.0.0/16`). Such addresses
/// MUST NEVER be used as P2P underlay direct candidates, otherwise UDP P2P packets recursively
/// encapsulate inside `moralink0`!
pub fn is_overlay_virtual_addr(addr: SocketAddr) -> bool {
    is_overlay_virtual_ip(addr.ip())
}

/// Exponential per-address cooldown applied after a Direct candidate triggers `Direct -> Relay`
/// failover: `15s -> 60s -> 180s -> 300s` (capped at 5 minutes). Prevents rapid `Direct <-> Relay`
/// flap loops and stops persistently failing or redundant interfaces (e.g. a secondary NIC on the
/// same subnet) from being re-probed every 30-60s indefinitely.
fn direct_failover_cooldown(streak: u32) -> Duration {
    match streak {
        0 | 1 => Duration::from_secs(15),
        2 => Duration::from_secs(60),
        3 => Duration::from_secs(180),
        _ => Duration::from_secs(300),
    }
}

/// Exponential backoff for Relay-mode direct-candidate hole-punch probes so an unreachable
/// direct NAT never sustains a high-rate UDP flood (avoiding ISP/firewall rate-limits/blocks),
/// while still upgrading normal Relay -> Direct sessions in ~120-250ms.
fn relay_direct_probe_delay(attempt: u32) -> Duration {
    match attempt {
        0..=4 => Duration::from_millis(120),
        5..=10 => Duration::from_millis(500),
        11..=14 => Duration::from_secs(3),
        _ => Duration::from_secs(30),
    }
}

/// Binds a non-blocking UDP socket with high-throughput OS socket buffers (8 MiB rx / 4 MiB tx)
/// so 60fps keyframe bursts over Ch1/TUN/Ch2 never overflow Windows' 64 KiB or Linux's 208 KiB defaults.
/// Note: Keep default IP_TOS (0x00) on WAN P2P sockets because some ISP/enterprise NATs drop or
/// mis-hash non-zero DSCP UDP datagrams during hole punching.
pub(crate) fn bind_high_throughput_udp(bind_addr: SocketAddr) -> Result<UdpSocket, P2pError> {
    Ok(UdpSocket::from_std(bind_high_throughput_std_udp(bind_addr)?)?)
}

/// Runtime-agnostic form of [`bind_high_throughput_udp`]. Bind this once and hand the socket to
/// every `PeerLinkEndpoint::from_shared_socket` across control-plane reconnects: a runtime that
/// is still tearing down can keep a cloned descriptor open, which would otherwise make rebinding
/// a fixed local port fail with `Address in use` on every retry.
pub fn bind_high_throughput_std_udp(
    bind_addr: SocketAddr,
) -> Result<std::net::UdpSocket, P2pError> {
    let domain = Domain::for_address(bind_addr);
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_recv_buffer_size(UDP_RECV_BUF_BYTES);
    let _ = sock.set_send_buffer_size(UDP_SEND_BUF_BYTES);
    sock.set_nonblocking(true)?;
    sock.bind(&bind_addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    #[cfg(target_os = "windows")]
    disable_windows_udp_connreset(&std_sock);
    Ok(std_sock)
}

/// On Windows, Winsock2 defaults `SIO_UDP_CONNRESET = TRUE`, causing any ICMP unreachable reply
/// from a dead/LAN-only direct probe candidate to fail subsequent `recv_from()` calls on the same
/// unconnected UDP socket (`WSAECONNRESET` / `WSAEHOSTUNREACH`). Disabling it prevents P2P
/// handshakes from being aborted when probing multiple direct candidates concurrently.
#[cfg(target_os = "windows")]
fn disable_windows_udp_connreset(sock: &std::net::UdpSocket) {
    use std::os::windows::io::AsRawSocket;
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAIoctl(
            s: usize,
            dw_io_control_code: u32,
            lpv_in_buffer: *const std::ffi::c_void,
            cb_in_buffer: u32,
            lpv_out_buffer: *mut std::ffi::c_void,
            cb_out_buffer: u32,
            lpcb_bytes_returned: *mut u32,
            lp_overlapped: *mut std::ffi::c_void,
            lp_completion_routine: *mut std::ffi::c_void,
        ) -> i32;
    }
    let mut enable: u32 = 0;
    let mut bytes_returned: u32 = 0;
    unsafe {
        let _ = WSAIoctl(
            sock.as_raw_socket() as usize,
            SIO_UDP_CONNRESET,
            (&mut enable as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}

fn is_transient_udp_recv_err(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
    ) || matches!(
        e.raw_os_error(),
        Some(10040 | 10051 | 10052 | 10054 | 10061 | 10064 | 10065)
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PeerPathKind {
    Direct,
    Relay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSnapshot {
    pub active_addr: SocketAddr,
    pub kind: PeerPathKind,
    pub rtt_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PathProbeMsg {
    probe_id: u64,
    sent_ms: u64,
}

/// Encrypted in-band control messages carried over `Channel::Control` (`Channel = 0`).
/// Older MoraLink nodes silently ignore `Channel::Control`, so this protocol is 100%
/// backward-compatible while letting upgraded nodes refresh STUN/WAN candidates live and
/// coordinate simultaneous Cone-NAT & symmetric-NAT birthday hole-punching over Relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum LinkControlMsg {
    PeerEndpoints {
        #[serde(default)]
        candidates: Vec<SocketAddr>,
        #[serde(default)]
        punch_now: bool,
        #[serde(default)]
        is_reply: bool,
    },
    BirthdayPunch {
        round: usize,
        seed: u64,
        recipient_role: String,
    },
}

/// Minimum gap between outbound `PeerEndpoints` sync control frames over Relay.
const CONTROL_SYNC_MIN_INTERVAL: Duration = Duration::from_secs(3);
/// Minimum gap between synchronized punch replies on `Channel::Control` to prevent ping-pong.
const CONTROL_PUNCH_REPLY_MIN_INTERVAL: Duration = Duration::from_millis(1500);
/// Minimum gap between inbound `BirthdayPunch` rounds accepted from a remote peer.
const BIRTHDAY_INBOUND_MIN_INTERVAL: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy)]
struct CandidateFailoverBackoff {
    streak: u32,
    until: Instant,
    last_failed_at: Instant,
}

/// Returns `true` when `addr` is an RFC1918 private LAN IPv4 address (`10/8`, `172.16/12`, `192.168/16`).
fn is_private_lan_addr(addr: SocketAddr) -> bool {
    match addr.ip() {
        std::net::IpAddr::V4(v4) => v4.is_private(),
        std::net::IpAddr::V6(_) => false,
    }
}

/// Guards `Relay -> Direct` hot-upgrade so PeerLink never downgrades from a fast Relay (e.g.
/// 15–25ms domestic relay) onto a much slower indirect/SNAT tunnel loop (e.g. another VPN
/// subnet proxy advertising a `192.168.x.x` address that actually hairpins across the Pacific
/// at 340–500ms).
fn should_upgrade_relay_to_direct(from: SocketAddr, direct_rtt_ms: u32, relay_rtt_ms: u32) -> bool {
    if relay_rtt_ms > 0 {
        // Refuse upgrading if "Direct" is both >40ms AND >1.5x worse than the live Relay path.
        // Still allows slight overhead (e.g. 35ms direct vs 20ms relay) to offload relay bandwidth.
        if direct_rtt_ms > relay_rtt_ms.saturating_add(40)
            && direct_rtt_ms.saturating_mul(2) > relay_rtt_ms.saturating_mul(3)
        {
            return false;
        }
        // An RFC1918 private LAN candidate with >= 220ms RTT that doesn't materially beat Relay
        // is almost certainly an SNAT'd third-party overlay/proxy tunnel, not a real L2 LAN path.
        if is_private_lan_addr(from)
            && direct_rtt_ms >= 220
            && direct_rtt_ms.saturating_add(30) >= relay_rtt_ms
        {
            return false;
        }
    } else {
        // Relay RTT not yet measured: defer upgrading high-RTT candidates (>=150ms) and
        // suspiciously slow RFC1918 private LAN candidates (>=80ms) until a live Relay ProbeAck
        // gives us a real baseline RTT to compare against.
        if direct_rtt_ms >= 150 || (is_private_lan_addr(from) && direct_rtt_ms >= 80) {
            return false;
        }
    }
    true
}

const NOISE_PROTOCOL_NAME: &[u8] = b"Noise_IK_25519_ChaChaPoly_BLAKE3_AstmoraLink_v1";
const NOISE_HANDSHAKE_SIG_DOMAIN: &[u8] = b"astmora-link/noise-ik-binding/v1\0";

#[derive(Debug, Clone, Serialize)]
struct LegacyHandshakeInitPayload<'a> {
    ed25519_pub: Ed25519PublicKey,
    ticket_cbor: &'a [u8],
    is_ai_automation: bool,
    sig: &'a [u8],
}

#[derive(Clone)]
struct CloneableSymmetricState {
    ck: Zeroizing<[u8; 32]>,
    h: [u8; 32],
}

impl CloneableSymmetricState {
    fn new(session_id: u64, responder_static_pub: &X25519PublicKey) -> Self {
        let init_hash = *blake3::hash(NOISE_PROTOCOL_NAME).as_bytes();
        let mut st = Self {
            ck: Zeroizing::new(init_hash),
            h: init_hash,
        };
        st.mix_hash(&session_id.to_be_bytes());
        st.mix_hash(responder_static_pub.as_bytes());
        st
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.h);
        hasher.update(data);
        self.h = *hasher.finalize().as_bytes();
    }

    fn mix_key(&mut self, ikm: &[u8]) -> Zeroizing<[u8; 32]> {
        let mut okm = Zeroizing::new([0u8; 64]);
        let mut hasher = blake3::Hasher::new_keyed(&self.ck);
        hasher.update(ikm);
        hasher.finalize_xof().fill(&mut *okm);
        self.ck.copy_from_slice(&okm[..32]);
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(&okm[32..64]);
        k
    }

    fn encrypt_and_hash(&mut self, key: &[u8; 32], pt: &[u8]) -> Result<Vec<u8>, P2pError> {
        let cipher = ChaCha20Poly1305::new(key.into());
        let nonce = make_nonce(0);
        let ct = cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: pt, aad: &self.h })
            .map_err(|_| P2pError::AeadFailed)?;
        self.mix_hash(&ct);
        Ok(ct)
    }

    fn decrypt_and_hash(&mut self, key: &[u8; 32], ct: &[u8]) -> Result<Vec<u8>, P2pError> {
        let cipher = ChaCha20Poly1305::new(key.into());
        let nonce = make_nonce(0);
        let pt = cipher
            .decrypt(Nonce::from_slice(&nonce), Payload { msg: ct, aad: &self.h })
            .map_err(|_| P2pError::AeadFailed)?;
        self.mix_hash(ct);
        Ok(pt)
    }

    fn split(&self) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
        let mut okm = Zeroizing::new([0u8; 64]);
        let mut hasher = blake3::Hasher::new_keyed(&self.ck);
        hasher.update(b"split-transport-keys");
        hasher.finalize_xof().fill(&mut *okm);
        let mut k1 = Zeroizing::new([0u8; 32]);
        let mut k2 = Zeroizing::new([0u8; 32]);
        k1.copy_from_slice(&okm[..32]);
        k2.copy_from_slice(&okm[32..64]);
        (k1, k2)
    }
}

/// Non-destructive Noise IK initiator state: `try_finish(&self, ...)` clones the symmetric state
/// before verifying a `HandshakeResp`, so a single spoofed or malformed UDP datagram can never
/// destroy an in-progress `PeerLink::connect` handshake.
#[derive(Clone)]
struct NonDestructiveInitiatorHandshake {
    session_id: u64,
    eph_secret: StaticSecret,
    local_static_x: StaticSecret,
    responder_expected_ed: Ed25519PublicKey,
    sym: CloneableSymmetricState,
}

impl NonDestructiveInitiatorHandshake {
    fn start(
        session_id: u64,
        local_keys: &NodeKeypair,
        responder_ed_pub: Ed25519PublicKey,
        responder_x_pub: X25519PublicKey,
        signed_ticket: &SignedTicket,
        is_ai_automation: bool,
        legacy_seq_encoding: bool,
    ) -> Result<(Self, Vec<u8>), P2pError> {
        let mut sym = CloneableSymmetricState::new(session_id, &responder_x_pub);
        let eph_secret = StaticSecret::random_from_rng(OsRng);
        let eph_pub = RawX25519Pub::from(&eph_secret);
        let local_static_x = StaticSecret::from(*local_keys.x25519_secret_bytes());
        let rs_raw = RawX25519Pub::from(*responder_x_pub.as_bytes());

        sym.mix_hash(eph_pub.as_bytes());
        let es = Zeroizing::new(*eph_secret.diffie_hellman(&rs_raw).as_bytes());
        let k1 = sym.mix_key(&*es);
        let enc_s = sym.encrypt_and_hash(&k1, local_keys.x25519_public().as_bytes())?;
        let ss = Zeroizing::new(*local_static_x.diffie_hellman(&rs_raw).as_bytes());
        let k2 = sym.mix_key(&*ss);

        let sig = local_keys.sign(NOISE_HANDSHAKE_SIG_DOMAIN, &sym.h);
        let ticket_cbor = signed_ticket.to_cbor_bytes()?;
        let mut payload_bytes = Vec::new();
        if legacy_seq_encoding {
            let legacy = LegacyHandshakeInitPayload {
                ed25519_pub: local_keys.ed25519_public(),
                ticket_cbor: &ticket_cbor,
                is_ai_automation,
                sig: &sig,
            };
            ciborium::into_writer(&legacy, &mut payload_bytes)
                .map_err(|e| P2pError::Codec(e.to_string()))?;
        } else {
            let payload = HandshakeInitPayload {
                ed25519_pub: local_keys.ed25519_public(),
                ticket_cbor,
                is_ai_automation,
                sig: sig.to_vec(),
            };
            ciborium::into_writer(&payload, &mut payload_bytes)
                .map_err(|e| P2pError::Codec(e.to_string()))?;
        }
        let enc_payload = sym.encrypt_and_hash(&k2, &payload_bytes)?;

        let hdr = OuterHeader {
            pkt_type: PktType::HandshakeInit,
            session_id,
            counter: 0,
        };
        let mut pkt = Vec::with_capacity(HEADER_LEN + 32 + enc_s.len() + enc_payload.len());
        pkt.extend_from_slice(&hdr.encode());
        pkt.extend_from_slice(eph_pub.as_bytes());
        pkt.extend_from_slice(&enc_s);
        pkt.extend_from_slice(&enc_payload);

        Ok((
            Self {
                session_id,
                eph_secret,
                local_static_x,
                responder_expected_ed: responder_ed_pub,
                sym,
            },
            pkt,
        ))
    }

    fn try_finish(&self, resp_pkt: &[u8]) -> Result<(SessionCipher, HandshakeRespPayload), P2pError> {
        let hdr = OuterHeader::decode(resp_pkt)?;
        if hdr.pkt_type != PktType::HandshakeResp || hdr.session_id != self.session_id {
            return Err(P2pError::Handshake("unexpected handshake response header".into()));
        }
        let body = &resp_pkt[HEADER_LEN..];
        if body.len() < 32 + 16 {
            return Err(P2pError::PacketTooShort);
        }
        let re_bytes: [u8; 32] = body[..32].try_into().unwrap();
        let re_pub = RawX25519Pub::from(re_bytes);
        let enc_payload = &body[32..];

        let mut sym = self.sym.clone();
        sym.mix_hash(re_pub.as_bytes());
        let ee = Zeroizing::new(*self.eph_secret.diffie_hellman(&re_pub).as_bytes());
        let _ = sym.mix_key(&*ee);
        let se = Zeroizing::new(*self.local_static_x.diffie_hellman(&re_pub).as_bytes());
        let k3 = sym.mix_key(&*se);

        let transcript_before_payload = sym.h;
        let payload_bytes = sym.decrypt_and_hash(&k3, enc_payload)?;
        let resp: HandshakeRespPayload = ciborium::from_reader(payload_bytes.as_slice())
            .map_err(|e| P2pError::Codec(e.to_string()))?;

        if resp.ed25519_pub != self.responder_expected_ed {
            return Err(P2pError::Handshake("responder Ed25519 pubkey mismatch".into()));
        }
        let sig_arr: [u8; 64] = resp
            .sig
            .as_slice()
            .try_into()
            .map_err(|_| P2pError::Handshake("bad responder signature length".into()))?;
        resp.ed25519_pub
            .verify(NOISE_HANDSHAKE_SIG_DOMAIN, &transcript_before_payload, &sig_arr)
            .map_err(|_| P2pError::Handshake("responder Ed25519 signature invalid".into()))?;

        let (k_i2r, k_r2i) = sym.split();
        let cipher = SessionCipher::new(self.session_id, *k_i2r, *k_r2i);
        Ok((cipher, resp))
    }
}

struct ActivePathState {
    active_addr: SocketAddr,
    kind: PeerPathKind,
    rtt_ms: u32,
    relay_rtt_ms: u32,
    relay_addr: Option<SocketAddr>,
    signed_relay_ticket: Option<SignedRelayTicket>,
    direct_candidates: Vec<SocketAddr>,
    direct_consecutive_acks: HashMap<SocketAddr, u32>,
    better_direct_acks: HashMap<SocketAddr, u32>,
    failed_direct_backoff: HashMap<SocketAddr, CandidateFailoverBackoff>,
    direct_since: Option<Instant>,
    last_rx: Instant,
    last_direct_data_rx: Instant,
    missed_direct_probes: u32,
    last_relay_rebind: Option<Instant>,
    force_rebind_and_probe: bool,
    sync_candidates_pending: bool,
    direct_socket: Option<Arc<UdpSocket>>,
}

impl ActivePathState {
    fn resolve_send_target(&self, main_sock: &Arc<UdpSocket>) -> (Arc<UdpSocket>, SocketAddr) {
        let dst = self.active_addr;
        let sock = if self.kind == PeerPathKind::Direct && Some(dst) != self.relay_addr {
            self.direct_socket
                .as_ref()
                .cloned()
                .unwrap_or_else(|| main_sock.clone())
        } else {
            main_sock.clone()
        };
        (sock, dst)
    }

    /// Merges freshly advertised peer direct candidates (from in-band `Channel::Control` sync)
    /// into `direct_candidates`, prioritizing fresh candidates at the front so stale NAT ports
    /// from earlier hours never crowd out new STUN endpoints.
    ///
    /// Returns `(had_brand_new_candidate, ready_probe_targets)`.
    fn merge_synced_candidates(
        &mut self,
        incoming: &[SocketAddr],
        excluded_cidrs: &[(Ipv4Addr, u8)],
        now: Instant,
    ) -> (bool, Vec<SocketAddr>) {
        let mut fresh_clean: Vec<SocketAddr> = Vec::new();
        for &cand in incoming {
            if !cand.ip().is_unspecified()
                && !cand.ip().is_loopback()
                && !is_overlay_virtual_addr(cand)
                && !is_in_excluded_cidrs(cand.ip(), excluded_cidrs)
                && Some(cand) != self.relay_addr
                && !fresh_clean.contains(&cand)
            {
                fresh_clean.push(cand);
            }
        }
        let mut had_brand_new = false;
        if !fresh_clean.is_empty() {
            for &cand in &fresh_clean {
                if !self.direct_candidates.contains(&cand) {
                    had_brand_new = true;
                    self.reset_direct_failure(cand);
                } else if !self.recently_failed_within(cand, now, Duration::from_secs(5)) {
                    // Freshly confirmed live by peer: clear old long-term cooldown so we retry promptly.
                    self.reset_direct_failure(cand);
                }
            }
            let mut merged = Vec::with_capacity(16);
            if self.kind == PeerPathKind::Direct && !is_overlay_virtual_addr(self.active_addr) {
                merged.push(self.active_addr);
            }
            for cand in fresh_clean {
                if !merged.contains(&cand) && merged.len() < 16 {
                    merged.push(cand);
                }
            }
            for &existing in &self.direct_candidates {
                if !is_in_excluded_cidrs(existing.ip(), excluded_cidrs)
                    && !merged.contains(&existing)
                    && merged.len() < 16
                {
                    merged.push(existing);
                }
            }
            self.direct_candidates = merged;
        }
        let ready: Vec<SocketAddr> = self
            .direct_candidates
            .iter()
            .copied()
            .filter(|&cand| {
                cand != self.active_addr
                    && Some(cand) != self.relay_addr
                    && !is_overlay_virtual_addr(cand)
                    && !is_in_excluded_cidrs(cand.ip(), excluded_cidrs)
                    && !self.is_direct_in_cooldown(cand, now)
            })
            .collect();
        (had_brand_new, ready)
    }
    /// Records a Direct failover for `addr`, incrementing its failure streak (saturating),
    /// computing and storing its exponential cooldown expiry, and returning the cooldown duration.
    fn record_direct_failure(&mut self, addr: SocketAddr, now: Instant) -> Duration {
        self.prune_stale_direct_failures(now);
        if !self.failed_direct_backoff.contains_key(&addr)
            && self.failed_direct_backoff.len() >= MAX_FAILED_DIRECT_BACKOFF_ENTRIES
        {
            // Evict the stalest entry (preferring already-expired cooldowns) so the map stays bounded.
            let evict_key = self
                .failed_direct_backoff
                .iter()
                .min_by_key(|(_, b)| (now < b.until, b.last_failed_at))
                .map(|(&k, _)| k);
            if let Some(k) = evict_key {
                self.failed_direct_backoff.remove(&k);
            }
        }
        let entry = self
            .failed_direct_backoff
            .entry(addr)
            .or_insert(CandidateFailoverBackoff {
                streak: 0,
                until: now,
                last_failed_at: now,
            });
        entry.streak = entry.streak.saturating_add(1);
        let dur = direct_failover_cooldown(entry.streak);
        entry.until = now + dur;
        entry.last_failed_at = now;
        dur
    }

    /// Returns `true` while `addr` is inside its active post-failover cooldown window.
    fn is_direct_in_cooldown(&self, addr: SocketAddr, now: Instant) -> bool {
        self.failed_direct_backoff
            .get(&addr)
            .is_some_and(|b| now < b.until)
    }

    /// Returns `true` if `addr` failed over within the recent `window` (short stale-packet flap guard).
    fn recently_failed_within(&self, addr: SocketAddr, now: Instant, window: Duration) -> bool {
        self.failed_direct_backoff
            .get(&addr)
            .is_some_and(|b| now.saturating_duration_since(b.last_failed_at) < window)
    }

    /// Earliest cooldown expiry among currently cooled-down direct candidates (excluding `active_addr`).
    fn earliest_direct_cooldown_expiry(&self, now: Instant) -> Option<Instant> {
        self.direct_candidates
            .iter()
            .filter(|&&cand| cand != self.active_addr && !is_overlay_virtual_addr(cand))
            .filter_map(|cand| self.failed_direct_backoff.get(cand))
            .filter(|b| now < b.until)
            .map(|b| b.until)
            .min()
    }

    /// Returns `true` when at least one valid direct candidate (excluding `active_addr` and
    /// overlay virtual IPs) is currently NOT in post-failover cooldown.
    fn has_ready_direct_candidate(&self, now: Instant) -> bool {
        self.direct_candidates.iter().any(|&cand| {
            cand != self.active_addr
                && !is_overlay_virtual_addr(cand)
                && !self.is_direct_in_cooldown(cand, now)
        })
    }

    /// Returns the current failure streak recorded for `addr` (0 if none).
    fn direct_failure_streak(&self, addr: SocketAddr) -> u32 {
        self.failed_direct_backoff
            .get(&addr)
            .map_or(0, |b| b.streak)
    }

    /// Clears any recorded failover streak and cooldown for `addr`.
    fn reset_direct_failure(&mut self, addr: SocketAddr) {
        self.failed_direct_backoff.remove(&addr);
    }

    /// Records live authenticated traffic/probes on the active Direct address.
    /// Resets `missed_direct_probes`, and once the active Direct address has delivered sustained
    /// healthy traffic for at least [`DIRECT_HEALTHY_RESET_WINDOW`], clears its failure streak.
    fn note_direct_healthy(&mut self, addr: SocketAddr, now: Instant) {
        if self.kind != PeerPathKind::Direct || self.active_addr != addr {
            return;
        }
        self.missed_direct_probes = 0;
        if self.failed_direct_backoff.is_empty() {
            return;
        }
        let since = *self.direct_since.get_or_insert(now);
        if now.saturating_duration_since(since) >= DIRECT_HEALTHY_RESET_WINDOW {
            self.reset_direct_failure(addr);
        }
    }

    /// Prunes expired failover records whose last failure is older than
    /// [`DIRECT_FAILOVER_STREAK_DECAY`], while keeping recently expired records so an immediate
    /// repeat failure steps up to the next exponential backoff tier.
    fn prune_stale_direct_failures(&mut self, now: Instant) {
        self.failed_direct_backoff.retain(|_, b| {
            now < b.until
                || now.saturating_duration_since(b.last_failed_at) < DIRECT_FAILOVER_STREAK_DECAY
        });
    }
}

/// Parameters to initiate an on-demand `PeerLink` session.
pub struct ConnectConfig {
    pub session_id: u64,
    pub local_keys: Arc<NodeKeypair>,
    pub remote_node_id: NodeId,
    pub remote_ed25519_pub: Ed25519PublicKey,
    pub remote_x25519_pub: X25519PublicKey,
    pub direct_candidates: Vec<SocketAddr>,
    pub relay_addr: Option<SocketAddr>,
    pub signed_ticket: SignedTicket,
    pub signed_relay_ticket: Option<SignedRelayTicket>,
    pub is_ai_automation: bool,
    pub idle_timeout: Option<Duration>,
}

/// Live encrypted `PeerLink` session supporting `Ch1` reserved datagrams and `Ch2` KCP+yamux streams.
pub struct PeerLink {
    session_id: u64,
    remote_node_id: NodeId,
    cipher: Arc<SessionCipher>,
    socket: Arc<UdpSocket>,
    path_state: Arc<RwLock<ActivePathState>>,
    hint_notify: Arc<Notify>,
    mux: Arc<StreamMux>,
    ext_rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    tun_rx: Mutex<mpsc::Receiver<Vec<u8>>>,
    closed: Arc<AtomicBool>,
    close_tx: mpsc::Sender<()>,
    shared_senders: Option<SessionSendersMap>,
    shared_active_links: Option<WeakActiveLinksMap>,
    shared_live_links: Option<WeakLiveLinksMap>,
    tasks: Vec<JoinHandle<()>>,
}

impl PeerLink {
    /// Initiates a 1-RTT Noise IK session on a fresh ephemeral UDP socket.
    /// Nodes with an active `PeerLinkEndpoint` should prefer `PeerLinkEndpoint::connect`
    /// so initiator packets reuse the STUN-mapped port advertised to peers for NAT hole punching!
    pub async fn connect(cfg: ConnectConfig) -> Result<Self, P2pError> {
        let bind_addr: SocketAddr = "0.0.0.0:0".parse().unwrap();
        let socket = Arc::new(bind_high_throughput_udp(bind_addr)?);
        let (udp_in_tx, udp_in_rx) = mpsc::channel(PACKET_CHANNEL_CAP);
        let sock_reader = socket.clone();
        let expected_sid = cfg.session_id;
        let reader_task = tokio::spawn(async move {
            let mut rbuf = vec![0u8; 65_535];
            loop {
                if udp_in_tx.is_closed() {
                    break;
                }
                let first = match sock_reader.recv_from(&mut rbuf).await {
                    Ok(pair) => pair,
                    Err(e) if is_transient_udp_recv_err(&e) => {
                        debug!(session_id = expected_sid, "ignoring transient UDP recv error: {e}");
                        continue;
                    }
                    Err(e) => {
                        debug!(session_id = expected_sid, "unexpected UDP recv error (continuing): {e}");
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        continue;
                    }
                };
                let mut cur = Some(first);
                let mut drained = 0usize;
                while let Some((n, from)) = cur.take() {
                    if let Ok(hdr) = OuterHeader::decode(&rbuf[..n])
                        && hdr.session_id == expected_sid
                        && udp_in_tx.send((rbuf[..n].to_vec(), from)).await.is_err()
                    {
                        return;
                    }
                    drained += 1;
                    if drained >= 32 {
                        break;
                    }
                    match sock_reader.try_recv_from(&mut rbuf) {
                        Ok(pair) => cur = Some(pair),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                        Err(e) if is_transient_udp_recv_err(&e) => continue,
                        Err(_) => break,
                    }
                }
            }
        });
        Self::connect_over_channel(
            cfg,
            socket,
            udp_in_rx,
            Some(reader_task),
            None,
            None,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn connect_over_channel(
        cfg: ConnectConfig,
        socket: Arc<UdpSocket>,
        mut udp_in_rx: mpsc::Receiver<(Vec<u8>, SocketAddr)>,
        reader_task: Option<JoinHandle<()>>,
        shared_senders: Option<SessionSendersMap>,
        shared_live_links: Option<WeakLiveLinksMap>,
        local_candidates: Option<Arc<RwLock<Vec<SocketAddr>>>>,
        excluded_direct_cidrs: Option<Arc<RwLock<Vec<(Ipv4Addr, u8)>>>>,
    ) -> Result<Self, P2pError> {
        // 1. Bind relay first if configured so relay head-start is immediately ready.
        //    Keep the encoded `RelayBind` packet so we resend it alongside `HandshakeInit` retries
        //    until `RelayBindAck` arrives (protecting against first-packet UDP loss over WAN).
        let relay_bind_pkt = match (cfg.relay_addr, cfg.signed_relay_ticket.as_ref()) {
            (Some(_), Some(rt)) => Some(encode_relay_bind(cfg.session_id, rt)?),
            _ => None,
        };
        let mut relay_bound = false;
        if let (Some(relay_addr), Some(bind_pkt)) = (cfg.relay_addr, relay_bind_pkt.as_ref()) {
            let _ = socket.send_to(bind_pkt, relay_addr).await;
        }
        let local_is_v4 = socket.local_addr().map(|a| a.is_ipv4()).unwrap_or(true);

        // 2. Build compact 1-RTT Noise IK HandshakeInit (~700B, fits inside 1272B/1472B MTU cleanly)
        //    plus a legacy CBOR-array fallback for interop with older un-upgraded peers.
        let (compact_state, compact_pkt) = NonDestructiveInitiatorHandshake::start(
            cfg.session_id,
            &cfg.local_keys,
            cfg.remote_ed25519_pub,
            cfg.remote_x25519_pub,
            &cfg.signed_ticket,
            cfg.is_ai_automation,
            false,
        )?;
        let (legacy_state, legacy_pkt) = NonDestructiveInitiatorHandshake::start(
            cfg.session_id,
            &cfg.local_keys,
            cfg.remote_ed25519_pub,
            cfg.remote_x25519_pub,
            &cfg.signed_ticket,
            cfg.is_ai_automation,
            true,
        )?;

        // 3. Fire HandshakeInit concurrently to relay AND direct candidates (with quick retries).
        debug!(
            session_id = cfg.session_id,
            local_port = socket.local_addr().map(|a| a.port()).unwrap_or(0),
            relay = ?cfg.relay_addr,
            direct = ?cfg.direct_candidates,
            init_len = compact_pkt.len(),
            legacy_init_len = legacy_pkt.len(),
            "PeerLink initiator starting handshake"
        );
        let start_at = tokio::time::Instant::now();
        let mut last_send_at = start_at;
        let deadline = start_at + HANDSHAKE_TIMEOUT;
        let mut attempt: usize = 0;
        let mut next_send_at = Some(start_at);

        let handshake_res: Result<(Arc<SessionCipher>, SocketAddr, PeerPathKind, u32), P2pError> = loop {
            tokio::select! {
                _ = async {
                    match next_send_at {
                        Some(when) => tokio::time::sleep_until(when).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    attempt = attempt.saturating_add(1);
                    last_send_at = tokio::time::Instant::now();
                    let send_pkt = if attempt >= 4 && attempt % 2 == 0 {
                        &legacy_pkt
                    } else {
                        &compact_pkt
                    };
                    if let Some(relay_addr) = cfg.relay_addr {
                        if !relay_bound
                            && attempt > 1
                            && let Some(bind_pkt) = relay_bind_pkt.as_ref()
                        {
                            let _ = socket.send_to(bind_pkt, relay_addr).await;
                        }
                        let _ = socket.send_to(send_pkt, relay_addr).await;
                    }
                    for cand in &cfg.direct_candidates {
                        if cand.is_ipv4() == local_is_v4 && !is_overlay_virtual_addr(*cand) {
                            let _ = socket.send_to(send_pkt, cand).await;
                        }
                    }
                    next_send_at = HANDSHAKE_RETRY_OFFSETS_MS
                        .get(attempt)
                        .map(|&ms| start_at + Duration::from_millis(ms));
                }
                recv = udp_in_rx.recv() => {
                    let Some((raw, from)) = recv else {
                        break Err(P2pError::Handshake("endpoint channel closed".into()));
                    };
                    let pkt = &raw;
                    if is_relay_bind_ack(pkt, cfg.session_id) {
                        relay_bound = true;
                        debug!(session_id = cfg.session_id, %from, "PeerLink initiator received RelayBindAck");
                        if let Some(relay_addr) = cfg.relay_addr {
                            let _ = socket.send_to(&compact_pkt, relay_addr).await;
                        }
                        continue;
                    }
                    if let Ok(hdr) = OuterHeader::decode(pkt)
                        && hdr.pkt_type == PktType::HandshakeResp
                        && hdr.session_id == cfg.session_id
                    {
                        if is_overlay_virtual_addr(from) && Some(from) != cfg.relay_addr {
                            debug!(session_id = cfg.session_id, %from, "ignoring HandshakeResp from overlay virtual IP");
                            continue;
                        }
                        // Verify HandshakeResp non-destructively so a single spoofed/corrupted UDP
                        // datagram never consumes `compact_state`/`legacy_state` and kills connect.
                        let finished = compact_state
                            .try_finish(pkt)
                            .or_else(|_| legacy_state.try_finish(pkt));
                        let Ok((cipher, _resp)) = finished else {
                            debug!(session_id = cfg.session_id, %from, "ignoring invalid/spoofed HandshakeResp");
                            continue;
                        };
                        let kind = if Some(from) == cfg.relay_addr {
                            PeerPathKind::Relay
                        } else {
                            PeerPathKind::Direct
                        };
                        let initial_rtt_ms = last_send_at.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        break Ok((Arc::new(cipher), from, kind, initial_rtt_ms));
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    break Err(P2pError::Timeout);
                }
            }
        };

        let (cipher, initial_addr, initial_kind, initial_rtt_ms) = match handshake_res {
            Ok(v) => v,
            Err(e) => {
                if let Some(t) = reader_task {
                    t.abort();
                }
                if let Some(senders) = shared_senders {
                    senders.lock().await.remove(&cfg.session_id);
                }
                return Err(e);
            }
        };

        if initial_kind == PeerPathKind::Relay {
            info!(
                session_id = cfg.session_id,
                local_port = socket.local_addr().map(|a| a.port()).unwrap_or(0),
                %initial_addr,
                ?initial_kind,
                rtt_ms = initial_rtt_ms,
                direct_candidates = ?cfg.direct_candidates,
                "PeerLink initiator handshake completed"
            );
        } else {
            info!(
                session_id = cfg.session_id,
                local_port = socket.local_addr().map(|a| a.port()).unwrap_or(0),
                %initial_addr,
                ?initial_kind,
                rtt_ms = initial_rtt_ms,
                "PeerLink initiator handshake completed"
            );
        }

        let mut link = Self::spawn_established(
            true,
            cfg.session_id,
            cfg.remote_node_id,
            cipher,
            socket,
            initial_addr,
            initial_kind,
            initial_rtt_ms,
            cfg.relay_addr,
            cfg.signed_relay_ticket,
            cfg.direct_candidates,
            udp_in_rx,
            cfg.idle_timeout.unwrap_or(DEFAULT_IDLE_TIMEOUT),
            shared_senders,
            None,
            shared_live_links,
            local_candidates,
            excluded_direct_cidrs,
        );
        if let Some(t) = reader_task {
            link.tasks.push(t);
        }
        Ok(link)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_established(
        is_initiator: bool,
        session_id: u64,
        remote_node_id: NodeId,
        cipher: Arc<SessionCipher>,
        socket: Arc<UdpSocket>,
        initial_addr: SocketAddr,
        initial_kind: PeerPathKind,
        initial_rtt_ms: u32,
        relay_addr: Option<SocketAddr>,
        signed_relay_ticket: Option<SignedRelayTicket>,
        direct_candidates: Vec<SocketAddr>,
        mut udp_in_rx: mpsc::Receiver<(Vec<u8>, SocketAddr)>,
        idle_timeout: Duration,
        shared_senders: Option<SessionSendersMap>,
        shared_active_links: Option<WeakActiveLinksMap>,
        shared_live_links: Option<WeakLiveLinksMap>,
        local_candidates: Option<Arc<RwLock<Vec<SocketAddr>>>>,
        excluded_direct_cidrs: Option<Arc<RwLock<Vec<(Ipv4Addr, u8)>>>>,
    ) -> Self {
        let direct_candidates: Vec<SocketAddr> = direct_candidates
            .into_iter()
            .filter(|a| !is_overlay_virtual_addr(*a))
            .collect();
        let now = Instant::now();
        let path_state = Arc::new(RwLock::new(ActivePathState {
            active_addr: initial_addr,
            kind: initial_kind,
            rtt_ms: initial_rtt_ms,
            relay_rtt_ms: if initial_kind == PeerPathKind::Relay {
                initial_rtt_ms
            } else {
                0
            },
            relay_addr,
            signed_relay_ticket,
            direct_candidates,
            direct_consecutive_acks: HashMap::new(),
            better_direct_acks: HashMap::new(),
            failed_direct_backoff: HashMap::new(),
            direct_since: (initial_kind == PeerPathKind::Direct).then_some(now),
            last_rx: now,
            last_direct_data_rx: now,
            missed_direct_probes: 0,
            last_relay_rebind: None,
            force_rebind_and_probe: false,
            sync_candidates_pending: false,
            direct_socket: None,
        }));

        let (ch2_in_tx, ch2_in_rx) = mpsc::channel(PACKET_CHANNEL_CAP);
        let (ch2_out_tx, mut ch2_out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (ext_tx, ext_rx) = mpsc::channel(PACKET_CHANNEL_CAP);
        let (tun_tx, tun_rx) = mpsc::channel(PACKET_CHANNEL_CAP);
        let (birthday_in_tx, mut birthday_in_rx) =
            mpsc::channel::<(Vec<u8>, SocketAddr, Option<Arc<UdpSocket>>)>(256);
        let closed = Arc::new(AtomicBool::new(false));
        let (close_tx, mut close_rx) = mpsc::channel::<()>(1);
        let hint_notify = Arc::new(Notify::new());

        let mux = Arc::new(StreamMux::spawn(is_initiator, ch2_in_rx, ch2_out_tx));

        // Outbound Ch2 sender task (always reads current active_addr + direct_socket -> automatic Path Migration!).
        let tx_sock = socket.clone();
        let tx_cipher = cipher.clone();
        let tx_path = path_state.clone();
        let tx_task = tokio::spawn(async move {
            while let Some(kcp_pkt) = ch2_out_rx.recv().await {
                let (sock, dst) = tx_path.read().unwrap().resolve_send_target(&tx_sock);
                if let Ok(wire_pkt) = tx_cipher.seal_data(Channel::StreamMux, &kcp_pkt) {
                    let _ = sock.send_to(&wire_pkt, dst).await;
                }
            }
        });

        // Inbound demuxer + Path Migration prober + synchronized punch + idle teardown task.
        let rx_sock = socket.clone();
        let rx_cipher = cipher.clone();
        let rx_path = path_state.clone();
        let rx_hint_notify = hint_notify.clone();
        let rx_mux = mux.clone();
        let rx_closed = closed.clone();
        let rx_shared_senders = shared_senders.clone();
        let rx_shared_active_links = shared_active_links.clone();
        let rx_shared_live_links = shared_live_links.clone();
        let rx_local_candidates = local_candidates.clone();
        let rx_excluded_cidrs = excluded_direct_cidrs.clone();
        let rx_task = tokio::spawn(async move {
            let start = Instant::now();
            let mut probe_seq = 0u64;
            let mut direct_keepalive_ticks = 0u64;
            // Start with attempt 0 (120ms burst for 5 shots, then 500ms -> 3s -> 30s backoff)
            // during initial Relay head-start; post-failover starts at attempt 5 (500ms -> 3s -> 30s).
            let mut relay_probe_attempt: u32 = if initial_kind == PeerPathKind::Relay { 0 } else { 5 };
            let mut last_control_sync_sent: Option<Instant> = None;
            let mut last_punch_reply_sent: Option<Instant> = None;
            let mut relay_since: Option<Instant> = (initial_kind == PeerPathKind::Relay).then_some(start);
            let mut birthday_rounds: usize = 0;
            let mut birthday_failed_campaigns: u32 = 0;
            let mut birthday_next_allowed_at: Option<Instant> = None;
            let mut last_inbound_birthday_at: Option<Instant> = None;
            let birthday_in_flight = Arc::new(AtomicBool::new(false));
            let mut active_direct_sock_reader: Option<JoinHandle<()>> = None;

            let snapshot_local_candidates = |relay_opt: Option<SocketAddr>| -> Vec<SocketAddr> {
                let Some(ref lc) = rx_local_candidates else {
                    return Vec::new();
                };
                lc.read()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .copied()
                    .filter(|&a| {
                        !a.ip().is_unspecified()
                            && !a.ip().is_loopback()
                            && !is_overlay_virtual_addr(a)
                            && Some(a) != relay_opt
                    })
                    .take(12)
                    .collect()
            };

            let now_tokio = tokio::time::Instant::now();
            let mut next_keepalive_at = now_tokio
                + if initial_kind == PeerPathKind::Relay {
                    RELAY_KEEPALIVE_INTERVAL
                } else {
                    PROBE_INTERVAL
                };
            let mut next_relay_direct_probe_at = if initial_kind == PeerPathKind::Relay
                && !rx_path.read().unwrap().direct_candidates.is_empty()
            {
                Some(now_tokio)
            } else {
                None
            };

            // Measure live Relay RTT immediately on Relay startup so the SNAT/loop guard in
            // `should_upgrade_relay_to_direct` obtains `relay_rtt_ms > 0` without waiting 1s.
            // Also push our latest local STUN/LAN candidates in-band over `Channel::Control`
            // so both peers punch simultaneously with fresh endpoints.
            if initial_kind == PeerPathKind::Relay {
                probe_seq += 1;
                let msg = PathProbeMsg {
                    probe_id: probe_seq,
                    sent_ms: start.elapsed().as_millis() as u64,
                };
                if let Ok(bytes) = serde_json::to_vec(&msg)
                    && let Ok(pkt) = rx_cipher.seal(PktType::Probe, &bytes)
                {
                    let _ = rx_sock.send_to(&pkt, initial_addr).await;
                }
                let our_cands = snapshot_local_candidates(Some(initial_addr));
                if !our_cands.is_empty() {
                    let ctrl = LinkControlMsg::PeerEndpoints {
                        candidates: our_cands,
                        punch_now: true,
                        is_reply: false,
                    };
                    if let Ok(bytes) = serde_json::to_vec(&ctrl)
                        && let Ok(pkt) = rx_cipher.seal_data(Channel::Control, &bytes)
                    {
                        let _ = rx_sock.send_to(&pkt, initial_addr).await;
                        last_control_sync_sent = Some(Instant::now());
                    }
                }
            }

            loop {
                let next_wake = match next_relay_direct_probe_at {
                    Some(t) => t.min(next_keepalive_at),
                    None => next_keepalive_at,
                };
                tokio::select! {
                    _ = close_rx.recv() => {
                        if let Some(t) = active_direct_sock_reader.take() {
                            t.abort();
                        }
                        if !rx_closed.swap(true, Ordering::AcqRel)
                            && let Ok(close_pkt) = rx_cipher.seal(PktType::Close, &[])
                        {
                            let (sock, dst) = rx_path.read().unwrap().resolve_send_target(&rx_sock);
                            let _ = sock.send_to(&close_pkt, dst).await;
                        }
                        rx_mux.abort();
                        break;
                    }
                    _ = rx_hint_notify.notified() => {
                        let (relay_bind_opt, immediate_probes, relay_probe_addr, sync_relay_target) = {
                            let mut st = rx_path.write().unwrap();
                            let force_rebind = std::mem::take(&mut st.force_rebind_and_probe);
                            let sync_pending = std::mem::take(&mut st.sync_candidates_pending);
                            if force_rebind {
                                st.direct_socket = None;
                                if let Some(t) = active_direct_sock_reader.take() {
                                    t.abort();
                                }
                            }
                            if st.kind == PeerPathKind::Relay && !st.direct_candidates.is_empty() {
                                relay_probe_attempt = 0;
                                next_relay_direct_probe_at = Some(tokio::time::Instant::now());
                            }
                            let sync_target = if (sync_pending || force_rebind) && st.kind == PeerPathKind::Relay {
                                st.relay_addr.or(Some(st.active_addr))
                            } else {
                                None
                            };
                            if force_rebind {
                                let bind = st.relay_addr.and_then(|r_addr| {
                                    st.signed_relay_ticket.clone().map(|rt| (r_addr, rt))
                                });
                                let mut probes: Vec<SocketAddr> = Vec::new();
                                for cand in std::iter::once(st.active_addr)
                                    .chain(st.relay_addr)
                                    .chain(st.direct_candidates.iter().copied())
                                {
                                    if !is_overlay_virtual_addr(cand) && !probes.contains(&cand) {
                                        probes.push(cand);
                                    }
                                }
                                if bind.is_some() {
                                    st.last_relay_rebind = Some(Instant::now());
                                }
                                (bind, probes, None, sync_target)
                            } else {
                                let r_addr = if st.kind == PeerPathKind::Relay && st.relay_rtt_ms == 0 {
                                    Some(st.active_addr)
                                } else {
                                    None
                                };
                                (None, Vec::new(), r_addr, sync_target)
                            }
                        };
                        if let Some((r_addr, rt)) = relay_bind_opt
                            && let Ok(bind_pkt) = encode_relay_bind(session_id, &rt)
                        {
                            let _ = rx_sock.send_to(&bind_pkt, r_addr).await;
                        }
                        if let Some(r_target) = sync_relay_target {
                            let our_cands = snapshot_local_candidates(Some(r_target));
                            if !our_cands.is_empty() {
                                let ctrl = LinkControlMsg::PeerEndpoints {
                                    candidates: our_cands,
                                    punch_now: true,
                                    is_reply: false,
                                };
                                if let Ok(bytes) = serde_json::to_vec(&ctrl)
                                    && let Ok(pkt) = rx_cipher.seal_data(Channel::Control, &bytes)
                                {
                                    let _ = rx_sock.send_to(&pkt, r_target).await;
                                    last_control_sync_sent = Some(Instant::now());
                                }
                            }
                        }
                        let probe_targets: Vec<SocketAddr> = if !immediate_probes.is_empty() {
                            immediate_probes
                        } else {
                            relay_probe_addr.into_iter().collect()
                        };
                        if !probe_targets.is_empty() {
                            probe_seq += 1;
                            let msg = PathProbeMsg {
                                probe_id: probe_seq,
                                sent_ms: start.elapsed().as_millis() as u64,
                            };
                            if let Ok(bytes) = serde_json::to_vec(&msg)
                                && let Ok(pkt) = rx_cipher.seal(PktType::Probe, &bytes)
                            {
                                for target in probe_targets {
                                    let _ = rx_sock.send_to(&pkt, target).await;
                                }
                            }
                        }
                    }
                    maybe_pkt = async {
                        tokio::select! {
                            biased;
                            p = udp_in_rx.recv() => p.map(|(raw, from)| (raw, from, None)),
                            bp = birthday_in_rx.recv() => bp,
                        }
                    } => {
                        let Some((mut raw, from, incoming_alt_sock)) = maybe_pkt else { break; };
                        let Ok((hdr, data_channel)) = rx_cipher.open_payload_in_place(&mut raw) else { continue; };
                        let now_rx = Instant::now();
                        // If an authenticated packet arrived on a temporary birthday-punch socket,
                        // adopt it as this link's active direct socket and attach a dedicated reader.
                        if let Some(win_sock) = incoming_alt_sock {
                            let should_adopt = {
                                let mut st = rx_path.write().unwrap();
                                if st.kind == PeerPathKind::Relay
                                    && Some(from) != st.relay_addr
                                    && !is_overlay_virtual_addr(from)
                                {
                                    st.direct_socket = Some(win_sock.clone());
                                    if !st.direct_candidates.contains(&from)
                                        && st.direct_candidates.len() < 16
                                    {
                                        st.direct_candidates.insert(0, from);
                                    }
                                    st.reset_direct_failure(from);
                                    true
                                } else {
                                    false
                                }
                            };
                            if should_adopt {
                                if let Some(old) = active_direct_sock_reader.take() {
                                    old.abort();
                                }
                                let reader_sock = win_sock.clone();
                                let reader_tx = birthday_in_tx.clone();
                                let reader_closed = rx_closed.clone();
                                active_direct_sock_reader = Some(tokio::spawn(async move {
                                    let mut rbuf = vec![0u8; 65_535];
                                    while !reader_closed.load(Ordering::Acquire) {
                                        match reader_sock.recv_from(&mut rbuf).await {
                                            Ok((n, src)) => {
                                                if let Ok(h) = OuterHeader::decode(&rbuf[..n])
                                                    && h.session_id == session_id
                                                    && reader_tx
                                                        .send((rbuf[..n].to_vec(), src, None))
                                                        .await
                                                        .is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            Err(e) if is_transient_udp_recv_err(&e) => continue,
                                            Err(_) => {
                                                tokio::time::sleep(Duration::from_millis(5)).await;
                                            }
                                        }
                                    }
                                }));
                                info!(session_id, %from, "PeerLink adopted birthday-punch direct UDP socket");
                            }
                        }
                        let mut transitioned_to_direct = false;
                        let mut transitioned_to_relay = false;
                        let mut has_direct_cands = false;
                        let mut wake_direct_probe = false;
                        let mut immediate_direct_probe_target: Option<SocketAddr> = None;
                        let mut sync_punch_targets: Vec<SocketAddr> = Vec::new();
                        let mut sync_control_reply: Option<(SocketAddr, LinkControlMsg)> = None;
                        let mut inbound_birthday_plan: Option<(usize, u64, BirthdayRole, Vec<SocketAddr>)> = None;
                        {
                            let mut st = rx_path.write().unwrap();
                            st.last_rx = now_rx;
                            st.last_relay_rebind = None;
                            if hdr.pkt_type == PktType::Data {
                                if Some(from) != st.relay_addr && !is_overlay_virtual_addr(from) {
                                    st.last_direct_data_rx = now_rx;
                                    // Live authenticated Data from the active Direct peer proves the
                                    // direct path is actively delivering frames (e.g. 60fps video bursts);
                                    // reset missed probe counter so delayed/dropped keepalive probes
                                    // never yank a healthy Direct stream onto high-latency Relay!
                                    if st.kind == PeerPathKind::Direct && from == st.active_addr {
                                        st.note_direct_healthy(from, now_rx);
                                    } else if st.kind == PeerPathKind::Relay {
                                        let in_cooldown = st.is_direct_in_cooldown(from, now_rx);
                                        if !st.direct_candidates.contains(&from)
                                            && st.direct_candidates.len() < 16
                                        {
                                            st.direct_candidates.push(from);
                                            if !in_cooldown {
                                                wake_direct_probe = true;
                                            }
                                        }
                                        // If responder receives authenticated non-relay Data directly,
                                        // adopt the peer's direct addr once past the 2s stale-packet
                                        // flap guard so mismatched initiator/responder cooldown timers
                                        // can never deadlock symmetric Relay -> Direct recovery.
                                        let recently_failed = st.recently_failed_within(
                                            from,
                                            now_rx,
                                            Duration::from_secs(2),
                                        );
                                        if !is_initiator && !recently_failed {
                                            st.active_addr = from;
                                            st.kind = PeerPathKind::Direct;
                                            st.direct_since = Some(now_rx);
                                            st.missed_direct_probes = 0;
                                            transitioned_to_direct = true;
                                            info!(session_id, %from, "PeerLink responder migrated to direct path");
                                        }
                                    }
                                } else if Some(from) == st.relay_addr
                                    && st.kind == PeerPathKind::Direct
                                    && st.direct_since.is_none_or(|since| {
                                        now_rx.duration_since(since) >= Duration::from_millis(2500)
                                    })
                                    && now_rx.duration_since(st.last_direct_data_rx)
                                        >= DIRECT_TO_RELAY_FOLLOW_COOLDOWN
                                {
                                    // Peer failed over Direct -> Relay and is now sending Data via Relay; follow immediately.
                                    let prev_addr = st.active_addr;
                                    let backoff = st.record_direct_failure(prev_addr, now_rx);
                                    let streak = st.direct_failure_streak(prev_addr);
                                    st.active_addr = from;
                                    st.kind = PeerPathKind::Relay;
                                    st.direct_since = None;
                                    st.direct_socket = None;
                                    if let Some(t) = active_direct_sock_reader.take() {
                                        t.abort();
                                    }
                                    st.direct_consecutive_acks.clear();
                                    st.better_direct_acks.clear();
                                    st.missed_direct_probes = 0;
                                    transitioned_to_relay = true;
                                    has_direct_cands = !st.direct_candidates.is_empty();
                                    info!(
                                        session_id,
                                        %from,
                                        %prev_addr,
                                        failover_streak = streak,
                                        backoff_secs = backoff.as_secs(),
                                        "PeerLink followed peer failover Direct -> Relay"
                                    );
                                }
                            }
                        }
                        if wake_direct_probe && !transitioned_to_direct {
                            relay_probe_attempt = 0;
                            next_relay_direct_probe_at = Some(tokio::time::Instant::now());
                        }
                        match hdr.pkt_type {
                            PktType::Data => {
                                match data_channel {
                                    Some(Channel::StreamMux) => {
                                        let _ = ch2_in_tx.send(raw).await;
                                    }
                                    Some(Channel::RealtimeExt) => {
                                        let _ = ext_tx.try_send(raw);
                                    }
                                    Some(Channel::TunIp) => {
                                        let _ = tun_tx.try_send(raw);
                                    }
                                    Some(Channel::Control) => {
                                        if let Ok(ctrl) = serde_json::from_slice::<LinkControlMsg>(&raw) {
                                            match ctrl {
                                                LinkControlMsg::PeerEndpoints {
                                                    candidates,
                                                    punch_now,
                                                    is_reply,
                                                } => {
                                                    let (is_relay, had_new, ready, relay_target) = {
                                                        let excl = rx_excluded_cidrs
                                                            .as_ref()
                                                            .map(|c| c.read().unwrap_or_else(|e| e.into_inner()).clone())
                                                            .unwrap_or_default();
                                                        let mut st = rx_path.write().unwrap();
                                                        let (had_new, ready) =
                                                            st.merge_synced_candidates(&candidates, &excl, now_rx);
                                                        (
                                                            st.kind == PeerPathKind::Relay,
                                                            had_new,
                                                            ready,
                                                            st.relay_addr.or(Some(from)),
                                                        )
                                                    };
                                                    if is_relay && (punch_now || had_new) {
                                                        let reply_allowed = last_punch_reply_sent
                                                            .is_none_or(|t| {
                                                                now_rx.saturating_duration_since(t)
                                                                    >= CONTROL_PUNCH_REPLY_MIN_INTERVAL
                                                            });
                                                        if reply_allowed || had_new {
                                                            if !is_reply
                                                                && let Some(r_target) = relay_target
                                                            {
                                                                let our_cands = snapshot_local_candidates(Some(r_target));
                                                                if !our_cands.is_empty() || !ready.is_empty() {
                                                                    sync_control_reply = Some((
                                                                        r_target,
                                                                        LinkControlMsg::PeerEndpoints {
                                                                            candidates: our_cands,
                                                                            punch_now: true,
                                                                            is_reply: true,
                                                                        },
                                                                    ));
                                                                    last_punch_reply_sent = Some(now_rx);
                                                                }
                                                            }
                                                            if !ready.is_empty() {
                                                                sync_punch_targets = ready;
                                                                if had_new || relay_probe_attempt >= 5 {
                                                                    relay_probe_attempt = 1;
                                                                    next_relay_direct_probe_at = Some(
                                                                        tokio::time::Instant::now()
                                                                            + Duration::from_millis(120),
                                                                    );
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                LinkControlMsg::BirthdayPunch {
                                                    round,
                                                    seed,
                                                    recipient_role,
                                                } => {
                                                    let allowed = last_inbound_birthday_at
                                                        .is_none_or(|t| {
                                                            now_rx.saturating_duration_since(t)
                                                                >= BIRTHDAY_INBOUND_MIN_INTERVAL
                                                        })
                                                        && !birthday_in_flight.load(Ordering::Acquire);
                                                    let role = match recipient_role.as_str() {
                                                        "opener" => Some(BirthdayRole::Opener),
                                                        "sprayer" => Some(BirthdayRole::Sprayer),
                                                        "hybrid" => Some(BirthdayRole::Hybrid),
                                                        _ => None,
                                                    };
                                                    if allowed && let Some(role) = role {
                                                        let (is_relay, pub_eps) = {
                                                            let st = rx_path.read().unwrap();
                                                            let eps: Vec<SocketAddr> = st
                                                                .direct_candidates
                                                                .iter()
                                                                .copied()
                                                                .filter(|a| is_public_ipv4_endpoint(*a))
                                                                .collect();
                                                            (st.kind == PeerPathKind::Relay, eps)
                                                        };
                                                        if is_relay && !pub_eps.is_empty() {
                                                            last_inbound_birthday_at = Some(now_rx);
                                                            inbound_birthday_plan =
                                                                Some((round, seed, role, pub_eps));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    None => {}
                                }
                            }
                            PktType::Probe => {
                                // Never echo or learn P2P probes arriving from overlay virtual IPs (100.64.0.0/10):
                                // prevents recursive tunnel-in-tunnel path upgrades on either side!
                                if is_overlay_virtual_addr(from) {
                                    continue;
                                }
                                // Echo Probe back on the exact source address (using direct_socket if adopted).
                                let echo_sock = {
                                    let st = rx_path.read().unwrap();
                                    if Some(from) != st.relay_addr {
                                        st.direct_socket
                                            .as_ref()
                                            .cloned()
                                            .unwrap_or_else(|| rx_sock.clone())
                                    } else {
                                        rx_sock.clone()
                                    }
                                };
                                if let Ok(ack) = rx_cipher.seal(PktType::ProbeAck, &raw) {
                                    let _ = echo_sock.send_to(&ack, from).await;
                                }
                                // Authenticated keepalive Probe arriving directly from active_addr proves live direct
                                // traffic (fixes false `since_rx_ms=0/15ms` stalls); also learn NAT-translated candidates.
                                let learned_while_relay = {
                                    let mut st = rx_path.write().unwrap();
                                    if st.kind == PeerPathKind::Direct && from == st.active_addr {
                                        st.note_direct_healthy(from, now_rx);
                                    }
                                    if Some(from) != st.relay_addr
                                        && !st.direct_candidates.contains(&from)
                                        && st.direct_candidates.len() < 16
                                    {
                                        st.direct_candidates.insert(0, from);
                                        st.kind == PeerPathKind::Relay
                                            && !st.is_direct_in_cooldown(from, now_rx)
                                    } else {
                                        false
                                    }
                                };
                                if learned_while_relay {
                                    relay_probe_attempt = 0;
                                    next_relay_direct_probe_at = Some(tokio::time::Instant::now());
                                }
                            }
                            PktType::ProbeAck => {
                                if is_overlay_virtual_addr(from) {
                                    continue;
                                }
                                if let Ok(msg) = serde_json::from_slice::<PathProbeMsg>(&raw) {
                                    let now_ms = start.elapsed().as_millis() as u64;
                                    let rtt_ms = now_ms.saturating_sub(msg.sent_ms) as u32;
                                    let mut st = rx_path.write().unwrap();
                                    if Some(from) != st.relay_addr {
                                        let in_cooldown = st.is_direct_in_cooldown(from, now_rx);
                                        if st.active_addr == from && st.kind == PeerPathKind::Direct {
                                            st.rtt_ms = rtt_ms;
                                            st.note_direct_healthy(from, now_rx);
                                        } else if in_cooldown {
                                            // Candidate recently failed over; wait for cooldown to prevent flap loops.
                                        } else if st.kind != PeerPathKind::Direct {
                                            if !should_upgrade_relay_to_direct(from, rtt_ms, st.relay_rtt_ms) {
                                                debug!(
                                                    session_id,
                                                    %from,
                                                    direct_rtt_ms = rtt_ms,
                                                    relay_rtt_ms = st.relay_rtt_ms,
                                                    "skipping Relay -> Direct upgrade to slower/SNAT candidate"
                                                );
                                                st.direct_consecutive_acks.remove(&from);
                                            } else {
                                                let count = st.direct_consecutive_acks.entry(from).or_insert(0);
                                                *count += 1;
                                                if *count >= DIRECT_UPGRADE_REQUIRED_ACKS {
                                                    st.active_addr = from;
                                                    st.kind = PeerPathKind::Direct;
                                                    st.direct_since = Some(now_rx);
                                                    st.rtt_ms = rtt_ms;
                                                    st.last_direct_data_rx = now_rx;
                                                    st.missed_direct_probes = 0;
                                                    st.direct_consecutive_acks.clear();
                                                    st.better_direct_acks.clear();
                                                    transitioned_to_direct = true;
                                                    immediate_direct_probe_target = Some(from);
                                                    info!(session_id, %from, rtt_ms, "PeerLink hot-upgraded Relay -> Direct P2P");
                                                } else {
                                                    // Fire confirming 2nd Probe immediately instead of waiting
                                                    // up to 30s on Relay backoff (prevents NAT pinhole expiry!).
                                                    immediate_direct_probe_target = Some(from);
                                                }
                                            }
                                        } else {
                                            // Multi-WAN / roaming best-RTT re-evaluation: if an alternate direct
                                            // candidate is consistently >=15ms faster and <=60% of current RTT,
                                            // migrate seamlessly without interrupting active streams.
                                            let cur_rtt = st.rtt_ms;
                                            if cur_rtt >= 20
                                                && rtt_ms.saturating_add(15) < cur_rtt
                                                && rtt_ms.saturating_mul(10) <= cur_rtt.saturating_mul(6)
                                            {
                                                let wins = st.better_direct_acks.entry(from).or_insert(0);
                                                *wins += 1;
                                                if *wins >= DIRECT_UPGRADE_REQUIRED_ACKS {
                                                    st.active_addr = from;
                                                    st.direct_since = Some(now_rx);
                                                    st.rtt_ms = rtt_ms;
                                                    st.last_direct_data_rx = now_rx;
                                                    st.missed_direct_probes = 0;
                                                    st.better_direct_acks.clear();
                                                    info!(session_id, %from, old_rtt_ms = cur_rtt, new_rtt_ms = rtt_ms, "PeerLink migrated to lower-RTT Direct path");
                                                }
                                            } else {
                                                st.better_direct_acks.remove(&from);
                                            }
                                        }
                                    } else if st.active_addr == from {
                                        st.rtt_ms = rtt_ms;
                                        st.relay_rtt_ms = rtt_ms.max(1);
                                    }
                                }
                            }
                            PktType::Close => {
                                debug!(session_id, "PeerLink closed by remote peer");
                                rx_mux.abort();
                                break;
                            }
                            _ => {}
                        }
                        if let Some((r_target, reply_msg)) = sync_control_reply
                            && let Ok(bytes) = serde_json::to_vec(&reply_msg)
                            && let Ok(pkt) = rx_cipher.seal_data(Channel::Control, &bytes)
                        {
                            let _ = rx_sock.send_to(&pkt, r_target).await;
                        }
                        if !sync_punch_targets.is_empty() {
                            probe_seq += 1;
                            let msg = PathProbeMsg {
                                probe_id: probe_seq,
                                sent_ms: start.elapsed().as_millis() as u64,
                            };
                            if let Ok(bytes) = serde_json::to_vec(&msg) {
                                for target in sync_punch_targets {
                                    if let Ok(pkt) = rx_cipher.seal(PktType::Probe, &bytes) {
                                        let _ = rx_sock.send_to(&pkt, target).await;
                                    }
                                }
                            }
                        }
                        if let Some((round, seed, role, pub_eps)) = inbound_birthday_plan {
                            spawn_birthday_punch_round(
                                session_id,
                                round,
                                seed,
                                role,
                                pub_eps,
                                rx_sock.clone(),
                                rx_cipher.clone(),
                                start,
                                birthday_in_tx.clone(),
                                birthday_in_flight.clone(),
                                rx_closed.clone(),
                            );
                        }
                        if let Some(direct_target) = immediate_direct_probe_target {
                            probe_seq += 1;
                            let msg = PathProbeMsg {
                                probe_id: probe_seq,
                                sent_ms: start.elapsed().as_millis() as u64,
                            };
                            let probe_sock = rx_path
                                .read()
                                .unwrap()
                                .direct_socket
                                .as_ref()
                                .cloned()
                                .unwrap_or_else(|| rx_sock.clone());
                            if let Ok(bytes) = serde_json::to_vec(&msg)
                                && let Ok(pkt) = rx_cipher.seal(PktType::Probe, &bytes)
                            {
                                let _ = probe_sock.send_to(&pkt, direct_target).await;
                            }
                        }
                        if transitioned_to_direct {
                            relay_since = None;
                            birthday_rounds = 0;
                            next_relay_direct_probe_at = None;
                            next_keepalive_at = tokio::time::Instant::now() + PROBE_INTERVAL;
                        } else if transitioned_to_relay {
                            relay_since = Some(now_rx);
                            // Measure live Relay RTT right away on Direct -> Relay failover.
                            let relay_target = rx_path.read().unwrap().active_addr;
                            probe_seq += 1;
                            let msg = PathProbeMsg {
                                probe_id: probe_seq,
                                sent_ms: start.elapsed().as_millis() as u64,
                            };
                            if let Ok(bytes) = serde_json::to_vec(&msg)
                                && let Ok(pkt) = rx_cipher.seal(PktType::Probe, &bytes)
                            {
                                let _ = rx_sock.send_to(&pkt, relay_target).await;
                            }
                            relay_probe_attempt = 3;
                            let now_after = tokio::time::Instant::now();
                            next_keepalive_at = now_after + RELAY_KEEPALIVE_INTERVAL;
                            next_relay_direct_probe_at = if has_direct_cands {
                                let now_std = Instant::now();
                                let wait = {
                                    let st = rx_path.read().unwrap();
                                    if st.has_ready_direct_candidate(now_std) {
                                        relay_direct_probe_delay(relay_probe_attempt)
                                    } else {
                                        st.earliest_direct_cooldown_expiry(now_std)
                                            .map(|until| {
                                                until
                                                    .saturating_duration_since(now_std)
                                                    .max(Duration::from_millis(50))
                                            })
                                            .unwrap_or_else(|| {
                                                relay_direct_probe_delay(relay_probe_attempt)
                                            })
                                    }
                                };
                                Some(now_after + wait)
                            } else {
                                None
                            };
                        }
                    }
                    _ = tokio::time::sleep_until(next_wake) => {
                        let now_tick = tokio::time::Instant::now();
                        let keepalive_due = now_tick >= next_keepalive_at
                            || next_relay_direct_probe_at.is_none_or(|t| next_keepalive_at <= t);
                        let relay_direct_due = next_relay_direct_probe_at
                            .is_some_and(|t| now_tick >= t || t <= next_keepalive_at);
                        let (
                            targets,
                            should_close,
                            dead_reason,
                            rebind_relay,
                            is_relay_now,
                            failed_over_to_relay,
                            has_direct_cands,
                            sent_direct_probe,
                            earliest_cooldown_wait,
                            relay_addr_now,
                            direct_sock_now,
                            public_v4_cands,
                        ) = {
                            let mut st = rx_path.write().unwrap();
                            let now_std = Instant::now();
                            st.prune_stale_direct_failures(now_std);
                            let since_rx = now_std.duration_since(st.last_rx);
                            let idle = since_rx > idle_timeout;
                            let dead_timeout = RELAY_DEAD_TIMEOUT.min(idle_timeout);
                            let path_dead = match st.kind {
                                PeerPathKind::Relay => since_rx >= dead_timeout,
                                PeerPathKind::Direct => {
                                    st.relay_addr.is_none() && since_rx >= dead_timeout
                                }
                            };
                            let mut rebind = None;
                            let mut failed_over = false;
                            // Automatic Direct -> Relay failover when direct UDP stalls (either no packets for >2.5s
                            // OR 5 consecutive unanswered direct probes at 500ms = 2.5s, catching asymmetric blackholes too)
                            // so Wi-Fi/5G handoffs or NAT expirations never drop live streams or tunnels.
                            if keepalive_due && st.kind == PeerPathKind::Direct {
                                let missed_after = st.missed_direct_probes.saturating_add(1);
                                if (since_rx >= DIRECT_FAILOVER_TIMEOUT
                                    || missed_after >= DIRECT_FAILOVER_MISSED_PROBES)
                                    && let Some(r_addr) = st.relay_addr
                                {
                                    let failed_addr = st.active_addr;
                                    let backoff = st.record_direct_failure(failed_addr, now_std);
                                    let streak = st.direct_failure_streak(failed_addr);
                                    st.active_addr = r_addr;
                                    st.kind = PeerPathKind::Relay;
                                    st.direct_since = None;
                                    st.direct_socket = None;
                                    if let Some(t) = active_direct_sock_reader.take() {
                                        t.abort();
                                    }
                                    st.direct_consecutive_acks.clear();
                                    st.better_direct_acks.clear();
                                    st.missed_direct_probes = 0;
                                    failed_over = true;
                                    rebind = st.signed_relay_ticket.clone().map(|rt| (r_addr, rt));
                                    if rebind.is_some() {
                                        st.last_relay_rebind = Some(now_std);
                                    }
                                    info!(
                                        session_id,
                                        %r_addr,
                                        %failed_addr,
                                        since_rx_ms = since_rx.as_millis() as u64,
                                        failover_streak = streak,
                                        backoff_secs = backoff.as_secs(),
                                        "PeerLink direct path stalled; failed over Direct -> Relay"
                                    );
                                } else {
                                    st.missed_direct_probes = missed_after;
                                }
                            } else if keepalive_due
                                && st.kind == PeerPathKind::Relay
                                && !path_dead
                                && since_rx >= RELAY_REBIND_AFTER_SILENCE
                                && st
                                    .last_relay_rebind
                                    .is_none_or(|t| now_std.duration_since(t) >= RELAY_REBIND_INTERVAL)
                                && let Some(r_addr) = st.relay_addr.or(Some(st.active_addr))
                                && let Some(rt) = st.signed_relay_ticket.clone()
                            {
                                st.last_relay_rebind = Some(now_std);
                                rebind = Some((r_addr, rt));
                            }
                            let mut t = Vec::new();
                            let mut sent_direct = false;
                            let mut cooldown_wait = None;
                            if st.kind == PeerPathKind::Relay {
                                if relay_direct_due && !failed_over {
                                    for &cand in &st.direct_candidates {
                                        if cand != st.active_addr
                                            && !is_overlay_virtual_addr(cand)
                                            && !st.is_direct_in_cooldown(cand, now_std)
                                        {
                                            t.push(cand);
                                            sent_direct = true;
                                        }
                                    }
                                }
                                if !sent_direct && !st.has_ready_direct_candidate(now_std) {
                                    cooldown_wait = st.earliest_direct_cooldown_expiry(now_std).map(
                                        |until| {
                                            until
                                                .saturating_duration_since(now_std)
                                                .max(Duration::from_millis(50))
                                        },
                                    );
                                }
                                if keepalive_due || failed_over {
                                    t.push(st.active_addr);
                                }
                            } else if keepalive_due {
                                direct_keepalive_ticks = direct_keepalive_ticks.saturating_add(1);
                                if direct_keepalive_ticks % MULTIPATH_REPROBE_EVERY_TICKS == 0 {
                                    // Periodic low-overhead multi-path check for faster direct candidates (every 30s).
                                    for &cand in &st.direct_candidates {
                                        if cand != st.active_addr
                                            && !is_overlay_virtual_addr(cand)
                                            && !st.is_direct_in_cooldown(cand, now_std)
                                        {
                                            t.push(cand);
                                        }
                                    }
                                }
                                t.push(st.active_addr);
                            }
                            let pub_v4s: Vec<SocketAddr> = if st.kind == PeerPathKind::Relay {
                                st.direct_candidates
                                    .iter()
                                    .copied()
                                    .filter(|a| is_public_ipv4_endpoint(*a))
                                    .collect()
                            } else {
                                Vec::new()
                            };
                            (
                                t,
                                idle || path_dead,
                                path_dead.then_some((st.kind, since_rx.as_millis() as u64)),
                                rebind,
                                st.kind == PeerPathKind::Relay,
                                failed_over,
                                !st.direct_candidates.is_empty(),
                                sent_direct,
                                cooldown_wait,
                                st.relay_addr.or((st.kind == PeerPathKind::Relay).then_some(st.active_addr)),
                                st.direct_socket.clone(),
                                pub_v4s,
                            )
                        };
                        let attempt_before_tick = relay_probe_attempt;
                        if failed_over_to_relay {
                            relay_since = Some(Instant::now());
                            // Wake right when cooldown expires with a 2-shot fast recovery burst
                            // (attempts 3..=4 at 120ms, then normal 500ms -> 3s -> 30s backoff)
                            // instead of burning through backoff ticks while every candidate is cooled down.
                            relay_probe_attempt = 3;
                            next_keepalive_at = now_tick + RELAY_KEEPALIVE_INTERVAL;
                            next_relay_direct_probe_at = if has_direct_cands {
                                Some(
                                    now_tick
                                        + earliest_cooldown_wait.unwrap_or_else(|| {
                                            relay_direct_probe_delay(relay_probe_attempt)
                                        }),
                                )
                            } else {
                                None
                            };
                        } else if is_relay_now {
                            if keepalive_due {
                                next_keepalive_at = now_tick + RELAY_KEEPALIVE_INTERVAL;
                            }
                            if relay_direct_due {
                                if has_direct_cands {
                                    if sent_direct_probe {
                                        let delay = relay_direct_probe_delay(relay_probe_attempt);
                                        relay_probe_attempt = relay_probe_attempt.saturating_add(1);
                                        next_relay_direct_probe_at = Some(now_tick + delay);
                                    } else if let Some(wait) = earliest_cooldown_wait {
                                        // All candidates are in post-failover cooldown: do NOT burn
                                        // relay_probe_attempt; wake directly when cooldown expires.
                                        relay_probe_attempt = 3;
                                        next_relay_direct_probe_at = Some(now_tick + wait);
                                    } else {
                                        let delay = relay_direct_probe_delay(relay_probe_attempt);
                                        relay_probe_attempt = relay_probe_attempt.saturating_add(1);
                                        next_relay_direct_probe_at = Some(now_tick + delay);
                                    }
                                } else {
                                    next_relay_direct_probe_at = None;
                                }
                            }
                        } else {
                            next_relay_direct_probe_at = None;
                            if keepalive_due {
                                next_keepalive_at = now_tick + PROBE_INTERVAL;
                            }
                        }
                        if should_close {
                            if let Some((kind, since_rx_ms)) = dead_reason {
                                info!(
                                    session_id,
                                    ?kind,
                                    since_rx_ms,
                                    "PeerLink path unresponsive; closing so caller can redial"
                                );
                            } else {
                                debug!(session_id, "PeerLink idle timeout reached; tearing down");
                            }
                            if let Some(t) = active_direct_sock_reader.take() {
                                t.abort();
                            }
                            rx_mux.abort();
                            break;
                        }
                        if let Some((r_addr, rt)) = rebind_relay
                            && let Ok(bind_pkt) = encode_relay_bind(session_id, &rt)
                        {
                            let _ = rx_sock.send_to(&bind_pkt, r_addr).await;
                        }
                        // During slow Relay backoff ticks (3s / 30s), coordinate simultaneous hole-punching
                        // over `Channel::Control` right before firing our direct probes so both CGNAT peers
                        // open pinholes within 1 Relay RTT instead of missing each other by up to 30 seconds.
                        if is_relay_now
                            && sent_direct_probe
                            && attempt_before_tick >= 11
                            && let Some(r_addr) = relay_addr_now
                        {
                            let now_sync = Instant::now();
                            if last_control_sync_sent.is_none_or(|t| {
                                now_sync.saturating_duration_since(t) >= CONTROL_SYNC_MIN_INTERVAL
                            }) {
                                let our_cands = snapshot_local_candidates(Some(r_addr));
                                let ctrl = LinkControlMsg::PeerEndpoints {
                                    candidates: our_cands,
                                    punch_now: true,
                                    is_reply: false,
                                };
                                if let Ok(bytes) = serde_json::to_vec(&ctrl)
                                    && let Ok(pkt) = rx_cipher.seal_data(Channel::Control, &bytes)
                                {
                                    let _ = rx_sock.send_to(&pkt, r_addr).await;
                                    last_control_sync_sent = Some(now_sync);
                                }
                            }
                        }
                        // Synchronized symmetric-NAT birthday-attack escalation: only fires on Initiator
                        // after staying stuck on Relay >= 20s with public IPv4 candidates.
                        if is_initiator
                            && is_relay_now
                            && !pub_v4_cands_empty(&public_v4_cands)
                            && !birthday_in_flight.load(Ordering::Acquire)
                            && let Some(r_addr) = relay_addr_now
                        {
                            let now_bp = Instant::now();
                            let stuck_long_enough = relay_since.is_some_and(|since| {
                                now_bp.saturating_duration_since(since) >= BIRTHDAY_ESCALATION_DELAY
                            });
                            let cooldown_ready =
                                birthday_next_allowed_at.is_none_or(|next| now_bp >= next);
                            if stuck_long_enough && cooldown_ready {
                                let round = birthday_rounds;
                                let (local_role, remote_role) = match round {
                                    0 => (BirthdayRole::Opener, BirthdayRole::Sprayer),
                                    1 => (BirthdayRole::Sprayer, BirthdayRole::Opener),
                                    _ => (BirthdayRole::Hybrid, BirthdayRole::Hybrid),
                                };
                                let seed = OsRng.next_u64();
                                birthday_rounds += 1;
                                if birthday_rounds >= BIRTHDAY_MAX_ROUNDS {
                                    birthday_rounds = 0;
                                    birthday_failed_campaigns =
                                        birthday_failed_campaigns.saturating_add(1);
                                    let shift = (birthday_failed_campaigns - 1).min(4);
                                    let cd = BIRTHDAY_COOLDOWN_INITIAL
                                        .saturating_mul(1u32 << shift)
                                        .min(BIRTHDAY_COOLDOWN_MAX);
                                    birthday_next_allowed_at = Some(now_bp + cd);
                                } else {
                                    birthday_next_allowed_at =
                                        Some(now_bp + BIRTHDAY_WINDOW + BIRTHDAY_ROUND_GAP);
                                }
                                let ctrl = LinkControlMsg::BirthdayPunch {
                                    round,
                                    seed,
                                    recipient_role: remote_role.as_str().to_string(),
                                };
                                if let Ok(bytes) = serde_json::to_vec(&ctrl)
                                    && let Ok(pkt) = rx_cipher.seal_data(Channel::Control, &bytes)
                                {
                                    let _ = rx_sock.send_to(&pkt, r_addr).await;
                                }
                                spawn_birthday_punch_round(
                                    session_id,
                                    round,
                                    seed,
                                    local_role,
                                    public_v4_cands,
                                    rx_sock.clone(),
                                    rx_cipher.clone(),
                                    start,
                                    birthday_in_tx.clone(),
                                    birthday_in_flight.clone(),
                                    rx_closed.clone(),
                                );
                            }
                        }
                        if !targets.is_empty() {
                            probe_seq += 1;
                            let msg = PathProbeMsg {
                                probe_id: probe_seq,
                                sent_ms: start.elapsed().as_millis() as u64,
                            };
                            if let Ok(bytes) = serde_json::to_vec(&msg) {
                                for target in targets {
                                    let sock = if Some(target) != relay_addr_now {
                                        direct_sock_now.as_ref().unwrap_or(&rx_sock)
                                    } else {
                                        &rx_sock
                                    };
                                    if let Ok(pkt) = rx_cipher.seal(PktType::Probe, &bytes) {
                                        let _ = sock.send_to(&pkt, target).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(t) = active_direct_sock_reader.take() {
                t.abort();
            }
            rx_closed.store(true, Ordering::Release);
            if let Some(senders) = rx_shared_senders {
                senders.lock().await.remove(&session_id);
            }
            if let Some(active) = rx_shared_active_links.and_then(|w| w.upgrade()) {
                active.lock().await.remove(&session_id);
            }
            if let Some(live) = rx_shared_live_links.and_then(|w| w.upgrade()) {
                live.lock().await.remove(&session_id);
            }
        });

        if let Some(live) = shared_live_links.as_ref().and_then(|w| w.upgrade()) {
            let ctrl = LiveLinkControl {
                path_state: Arc::downgrade(&path_state),
                hint_notify: hint_notify.clone(),
            };
            if let Ok(mut guard) = live.try_lock() {
                guard.insert(session_id, ctrl);
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    live.lock().await.insert(session_id, ctrl);
                });
            }
        }

        Self {
            session_id,
            remote_node_id,
            cipher,
            socket,
            path_state,
            hint_notify,
            mux,
            ext_rx: Mutex::new(ext_rx),
            tun_rx: Mutex::new(tun_rx),
            closed,
            close_tx,
            shared_senders,
            shared_active_links,
            shared_live_links,
            tasks: vec![tx_task, rx_task],
        }
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn remote_node_id(&self) -> NodeId {
        self.remote_node_id
    }

    pub fn path_snapshot(&self) -> PathSnapshot {
        let st = self.path_state.read().unwrap();
        PathSnapshot {
            active_addr: st.active_addr,
            kind: st.kind,
            rtt_ms: st.rtt_ms,
        }
    }

    /// Waits briefly for an initial `Relay -> Direct` hot-upgrade (typically 10–150ms on domestic
    /// WAN) so streaming callers can pick the optimal bitrate and parity without over-throttling.
    /// Returns immediately if the link is already on `Direct` or closed.
    pub async fn wait_for_direct(&self, max_wait: Duration) -> PathSnapshot {
        let snap = self.path_snapshot();
        if snap.kind == PeerPathKind::Direct || max_wait.is_zero() || self.is_closed() {
            return snap;
        }
        let deadline = tokio::time::Instant::now() + max_wait;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline || self.is_closed() {
                return self.path_snapshot();
            }
            let step = (deadline - now).min(Duration::from_millis(25));
            tokio::time::sleep(step).await;
            let cur = self.path_snapshot();
            if cur.kind == PeerPathKind::Direct {
                return cur;
            }
        }
    }

    /// Merges late-arriving `IncomingHint` peer candidates & relay info into an already-active
    /// `PeerLink` so responders that received `HandshakeInit` before `IncomingHint` still punch
    /// and probe all peer direct endpoints for `Relay -> Direct` hot-upgrade.
    pub fn merge_peer_hint(
        &self,
        peer_candidates: &[SocketAddr],
        relay_addr: Option<SocketAddr>,
        relay_ticket: Option<SignedRelayTicket>,
    ) {
        let should_notify = {
            let mut st = self.path_state.write().unwrap();
            let mut changed = false;
            if st.relay_addr.is_none()
                && let Some(ra) = relay_addr
            {
                st.relay_addr = Some(ra);
                if st.active_addr == ra {
                    st.kind = PeerPathKind::Relay;
                    st.direct_since = None;
                    changed = true;
                }
            }
            if st.signed_relay_ticket.is_none() {
                st.signed_relay_ticket = relay_ticket;
            }
            for &cand in peer_candidates {
                if !cand.ip().is_unspecified()
                    && !cand.ip().is_loopback()
                    && !is_overlay_virtual_addr(cand)
                    && Some(cand) != st.relay_addr
                    && !st.direct_candidates.contains(&cand)
                    && st.direct_candidates.len() < 16
                {
                    st.direct_candidates.push(cand);
                    st.reset_direct_failure(cand);
                    changed = true;
                }
            }
            changed && st.kind == PeerPathKind::Relay
        };
        if should_notify {
            self.hint_notify.notify_one();
        }
    }

    /// Immediately notifies this link that the host network/NAT changed: clears stale direct
    /// failover cooldowns and triggers an immediate `RelayBind` + `Probe` burst.
    pub fn on_network_changed(&self) {
        if self.is_closed() {
            return;
        }
        {
            let mut st = self.path_state.write().unwrap();
            st.failed_direct_backoff.clear();
            st.missed_direct_probes = 0;
            st.last_relay_rebind = None;
            st.force_rebind_and_probe = true;
        }
        self.hint_notify.notify_one();
    }

    /// Opens a new ordered reliable stream over `Ch2` (Action RPC, PortForward, or File).
    pub async fn open_stream(&self, header: StreamHeader) -> Result<PeerStream, P2pError> {
        self.mux.open_stream(header).await
    }

    /// Accepts the next incoming stream on `Ch2`.
    pub async fn accept_stream(&self) -> Option<(StreamHeader, PeerStream)> {
        self.mux.accept_stream().await
    }

    /// Sends a low-latency encrypted datagram on reserved `Ch1` (for external `astmora-desk` reuse).
    pub async fn send_ext_datagram(&self, payload: &[u8]) -> Result<(), P2pError> {
        let pkt = self.cipher.seal_data(Channel::RealtimeExt, payload)?;
        let (sock, dst) = self.path_state.read().unwrap().resolve_send_target(&self.socket);
        match sock.try_send_to(&pkt, dst) {
            Ok(_) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                sock.send_to(&pkt, dst).await?;
                Ok(())
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Receives a decrypted datagram from reserved `Ch1`.
    pub async fn recv_ext_datagram(&self) -> Option<Vec<u8>> {
        self.ext_rx.lock().await.recv().await
    }

    /// Receives up to `max` queued `Ch1` datagrams under one lock/wakeup so 60fps video bursts
    /// drain in batches without per-shard mutex & scheduler overhead.
    pub async fn recv_ext_batch(&self, out: &mut Vec<Vec<u8>>, max: usize) -> bool {
        out.clear();
        let limit = max.max(1);
        let mut rx = self.ext_rx.lock().await;
        let Some(first) = rx.recv().await else {
            return false;
        };
        out.push(first);
        while out.len() < limit {
            match rx.try_recv() {
                Ok(pkt) => out.push(pkt),
                Err(_) => break,
            }
        }
        true
    }

    /// Sends an L3 IP packet over encrypted `PeerLink Ch3 (TunIp)`.
    pub async fn send_tun_packet(&self, ip_packet: &[u8]) -> Result<(), P2pError> {
        let pkt = self.cipher.seal_data(Channel::TunIp, ip_packet)?;
        let (sock, dst) = self.path_state.read().unwrap().resolve_send_target(&self.socket);
        sock.send_to(&pkt, dst).await?;
        Ok(())
    }

    /// Receives a decrypted L3 IP packet from `PeerLink Ch3 (TunIp)`.
    pub async fn recv_tun_packet(&self) -> Option<Vec<u8>> {
        self.tun_rx.lock().await.recv().await
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Immediately terminates the session (used on `<1s` revocation push or graceful shutdown).
    pub async fn close(&self) {
        let was_closed = self.closed.swap(true, Ordering::AcqRel);
        if !was_closed
            && let Ok(close_pkt) = self.cipher.seal(PktType::Close, &[])
        {
            let (sock, dst) = self.path_state.read().unwrap().resolve_send_target(&self.socket);
            let _ = sock.send_to(&close_pkt, dst).await;
        }
        let _ = self.close_tx.try_send(());
        self.mux.abort();
        for t in &self.tasks {
            t.abort();
        }
        if let Some(senders) = &self.shared_senders {
            senders.lock().await.remove(&self.session_id);
        }
        if let Some(active) = self.shared_active_links.as_ref().and_then(|w| w.upgrade()) {
            active.lock().await.remove(&self.session_id);
        }
        if let Some(live) = self.shared_live_links.as_ref().and_then(|w| w.upgrade()) {
            live.lock().await.remove(&self.session_id);
        }
    }
}

impl Drop for PeerLink {
    fn drop(&mut self) {
        let was_closed = self.closed.swap(true, Ordering::AcqRel);
        if !was_closed
            && let Ok(close_pkt) = self.cipher.seal(PktType::Close, &[])
        {
            let (sock, dst) = self.path_state.read().unwrap().resolve_send_target(&self.socket);
            let _ = sock.try_send_to(&close_pkt, dst);
        }
        self.mux.abort();
        for t in &self.tasks {
            t.abort();
        }
        if let Some(senders) = self.shared_senders.take() {
            if let Ok(mut guard) = senders.try_lock() {
                guard.remove(&self.session_id);
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let sid = self.session_id;
                handle.spawn(async move {
                    senders.lock().await.remove(&sid);
                });
            }
        }
        if let Some(active) = self.shared_active_links.take().and_then(|w| w.upgrade()) {
            if let Ok(mut guard) = active.try_lock() {
                guard.remove(&self.session_id);
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let sid = self.session_id;
                handle.spawn(async move {
                    active.lock().await.remove(&sid);
                });
            }
        }
        if let Some(live) = self.shared_live_links.take().and_then(|w| w.upgrade()) {
            if let Ok(mut guard) = live.try_lock() {
                guard.remove(&self.session_id);
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let sid = self.session_id;
                handle.spawn(async move {
                    live.lock().await.remove(&sid);
                });
            }
        }
    }
}

fn pub_v4_cands_empty(cands: &[SocketAddr]) -> bool {
    cands.is_empty()
}

/// Runs one bounded symmetric-NAT birthday-punch round (`Opener`, `Sprayer`, or `Hybrid`)
/// without blocking `PeerLink`'s main packet demux loop.
#[allow(clippy::too_many_arguments)]
fn spawn_birthday_punch_round(
    session_id: u64,
    round: usize,
    seed: u64,
    role: BirthdayRole,
    public_v4_endpoints: Vec<SocketAddr>,
    main_sock: Arc<UdpSocket>,
    cipher: Arc<SessionCipher>,
    start: Instant,
    birthday_in_tx: mpsc::Sender<(Vec<u8>, SocketAddr, Option<Arc<UdpSocket>>)>,
    in_flight: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
) {
    if in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        struct ResetGuard(Arc<AtomicBool>);
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _guard = ResetGuard(in_flight);

        let mut known_endpoints = public_v4_endpoints;
        known_endpoints.sort_unstable();
        known_endpoints.dedup();
        let mut target_ips: Vec<IpAddr> = known_endpoints.iter().map(SocketAddr::ip).collect();
        target_ips.sort_unstable();
        target_ips.dedup();
        target_ips.truncate(2);
        known_endpoints.truncate(4);
        if known_endpoints.is_empty() || target_ips.is_empty() {
            return;
        }

        let (socket_count, spray_count) = match role {
            BirthdayRole::Opener => (BIRTHDAY_SOCKET_COUNT, 0),
            BirthdayRole::Sprayer => (0, BIRTHDAY_SPRAY_PORTS),
            BirthdayRole::Hybrid => (BIRTHDAY_SOCKET_COUNT / 2, BIRTHDAY_SPRAY_PORTS / 2),
        };
        let exclude_ports: Vec<u16> = known_endpoints.iter().map(SocketAddr::port).collect();
        let spray_ports = generate_birthday_ports(seed, spray_count, &exclude_ports);

        debug!(
            session_id,
            round,
            role = role.as_str(),
            socket_count,
            spray_count = spray_ports.len(),
            ?known_endpoints,
            "starting synchronized PeerLink birthday-punch round"
        );

        let mut opener_handles = Vec::new();
        if socket_count > 0 {
            let bind_v4: SocketAddr = "0.0.0.0:0".parse().unwrap();
            let won = Arc::new(AtomicBool::new(false));
            for i in 0..socket_count {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                let Ok(sock) = UdpSocket::bind(bind_v4).await else {
                    continue;
                };
                let sock = Arc::new(sock);
                let msg = PathProbeMsg {
                    probe_id: 0xB000_0000u64 | ((round as u64) << 16) | (i as u64),
                    sent_ms: start.elapsed().as_millis() as u64,
                };
                if let Ok(bytes) = serde_json::to_vec(&msg) {
                    for &ep in &known_endpoints {
                        if let Ok(pkt) = cipher.seal(PktType::Probe, &bytes) {
                            let _ = sock.send_to(&pkt, ep).await;
                        }
                    }
                }
                let tx = birthday_in_tx.clone();
                let won_c = won.clone();
                let closed_c = closed.clone();
                opener_handles.push(tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let deadline = tokio::time::Instant::now() + BIRTHDAY_WINDOW;
                    while !won_c.load(Ordering::Acquire) && !closed_c.load(Ordering::Acquire) {
                        let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remain.is_zero() {
                            break;
                        }
                        match tokio::time::timeout(remain, sock.recv_from(&mut buf)).await {
                            Ok(Ok((n, from))) => {
                                if let Ok(hdr) = OuterHeader::decode(&buf[..n])
                                    && hdr.session_id == session_id
                                    && matches!(hdr.pkt_type, PktType::Probe | PktType::ProbeAck)
                                    && !is_overlay_virtual_addr(from)
                                    && !won_c.swap(true, Ordering::AcqRel)
                                {
                                    let _ = tx.send((buf[..n].to_vec(), from, Some(sock.clone()))).await;
                                    break;
                                }
                            }
                            Ok(Err(e)) if is_transient_udp_recv_err(&e) => continue,
                            _ => break,
                        }
                    }
                }));
            }
        }

        if !spray_ports.is_empty() {
            for (batch_idx, chunk) in spray_ports.chunks(BIRTHDAY_SPRAY_PACE_BATCH).enumerate() {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                for (j, &port) in chunk.iter().enumerate() {
                    let msg = PathProbeMsg {
                        probe_id: 0xB100_0000u64 | ((round as u64) << 16) | ((batch_idx * 16 + j) as u64),
                        sent_ms: start.elapsed().as_millis() as u64,
                    };
                    if let Ok(bytes) = serde_json::to_vec(&msg) {
                        for &ip in &target_ips {
                            let dst = SocketAddr::new(ip, port);
                            if let Ok(pkt) = cipher.seal(PktType::Probe, &bytes) {
                                let _ = main_sock.send_to(&pkt, dst).await;
                            }
                        }
                    }
                }
                tokio::time::sleep(BIRTHDAY_SPRAY_PACE_INTERVAL).await;
            }
        }

        for h in opener_handles {
            let _ = h.await;
        }
    });
}

/// Authenticated inbound `PeerLink` accepted on a target node after offline ticket + policy checks.
pub struct AcceptedPeerLink {
    pub link: Arc<PeerLink>,
    pub ticket: CapabilityTicket,
    pub permissions: EffectivePermissions,
}

/// Hint recorded when the control server pushes `IncomingHint`, allowing the responder to
/// pre-bind the relay and fire outbound NAT-punch packets concurrently.
struct IncomingSessionHint {
    relay_addr: Option<SocketAddr>,
    relay_ticket: Option<SignedRelayTicket>,
    peer_candidates: Vec<SocketAddr>,
    created_at: Instant,
}

#[derive(Clone)]
struct LiveLinkControl {
    path_state: Weak<RwLock<ActivePathState>>,
    hint_notify: Arc<Notify>,
}

type ActiveLinksMap = Arc<Mutex<HashMap<u64, (Arc<PeerLink>, CapabilityTicket)>>>;
type WeakActiveLinksMap = Weak<Mutex<HashMap<u64, (Arc<PeerLink>, CapabilityTicket)>>>;
type LiveLinksMap = Arc<Mutex<HashMap<u64, LiveLinkControl>>>;
type WeakLiveLinksMap = Weak<Mutex<HashMap<u64, LiveLinkControl>>>;
type SessionSendersMap = Arc<Mutex<HashMap<u64, mpsc::Sender<(Vec<u8>, SocketAddr)>>>>;
type StunWaitersMap =
    Arc<Mutex<HashMap<crate::stun::TransactionId, tokio::sync::oneshot::Sender<SocketAddr>>>>;

/// Drop guard ensuring a cancelled `PeerLinkEndpoint::connect` future cleans up its
/// `session_senders` registration rather than leaking an orphaned entry in the demux map.
struct PendingSessionGuard {
    session_id: u64,
    senders: Option<SessionSendersMap>,
}

impl PendingSessionGuard {
    fn disarm(&mut self) {
        self.senders = None;
    }
}

impl Drop for PendingSessionGuard {
    fn drop(&mut self) {
        if let Some(senders) = self.senders.take() {
            if let Ok(mut guard) = senders.try_lock() {
                guard.remove(&self.session_id);
            } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let sid = self.session_id;
                handle.spawn(async move {
                    senders.lock().await.remove(&sid);
                });
            }
        }
    }
}

/// Multi-session UDP listener running inside every `Node` (`astmora-node` / mobile runtime).
pub struct PeerLinkEndpoint {
    local_addr: SocketAddr,
    socket: Arc<UdpSocket>,
    verifier: Arc<std::sync::Mutex<TicketVerifier>>,
    policy: Arc<RwLock<LocalSovereigntyPolicy>>,
    hints: Arc<Mutex<HashMap<u64, IncomingSessionHint>>>,
    stun_waiters: StunWaitersMap,
    session_senders: SessionSendersMap,
    active_links: ActiveLinksMap,
    live_links: LiveLinksMap,
    local_candidates: Arc<RwLock<Vec<SocketAddr>>>,
    excluded_direct_cidrs: Arc<RwLock<Vec<(Ipv4Addr, u8)>>>,
    accepted_rx: Mutex<mpsc::Receiver<AcceptedPeerLink>>,
    task: JoinHandle<()>,
}

impl PeerLinkEndpoint {
    pub async fn bind(
        bind_addr: SocketAddr,
        local_keys: Arc<NodeKeypair>,
        domain_id: impl Into<String>,
        server_root_pubkey: Ed25519PublicKey,
        policy: LocalSovereigntyPolicy,
    ) -> Result<Self, P2pError> {
        let socket = Arc::new(bind_high_throughput_udp(bind_addr)?);
        Self::start(socket, local_keys, domain_id, server_root_pubkey, policy).await
    }

    /// Builds an endpoint on a caller-owned, already bound UDP socket. The endpoint works on a
    /// cloned descriptor, so the caller can hand the same socket to later runtimes as well: a
    /// fixed `--udp-bind` port stays owned by the process instead of one runtime.
    pub async fn from_shared_socket(
        socket: Arc<std::net::UdpSocket>,
        local_keys: Arc<NodeKeypair>,
        domain_id: impl Into<String>,
        server_root_pubkey: Ed25519PublicKey,
        policy: LocalSovereigntyPolicy,
    ) -> Result<Self, P2pError> {
        let socket = Arc::new(UdpSocket::from_std(socket.try_clone()?)?);
        Self::start(socket, local_keys, domain_id, server_root_pubkey, policy).await
    }

    async fn start(
        socket: Arc<UdpSocket>,
        local_keys: Arc<NodeKeypair>,
        domain_id: impl Into<String>,
        server_root_pubkey: Ed25519PublicKey,
        policy: LocalSovereigntyPolicy,
    ) -> Result<Self, P2pError> {
        let local_addr = socket.local_addr()?;
        let verifier = Arc::new(std::sync::Mutex::new(TicketVerifier::new(
            domain_id,
            server_root_pubkey,
            local_keys.node_id(),
        )));
        let policy = Arc::new(RwLock::new(policy));
        let hints: Arc<Mutex<HashMap<u64, IncomingSessionHint>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stun_waiters: StunWaitersMap = Arc::new(Mutex::new(HashMap::new()));
        let session_senders: SessionSendersMap = Arc::new(Mutex::new(HashMap::new()));
        let active_links: ActiveLinksMap = Arc::new(Mutex::new(HashMap::new()));
        let live_links: LiveLinksMap = Arc::new(Mutex::new(HashMap::new()));
        let local_candidates: Arc<RwLock<Vec<SocketAddr>>> = Arc::new(RwLock::new(Vec::new()));
        let excluded_direct_cidrs: Arc<RwLock<Vec<(Ipv4Addr, u8)>>> =
            Arc::new(RwLock::new(Vec::new()));
        let (accepted_tx, accepted_rx) = mpsc::channel(64);

        let task = tokio::spawn(run_endpoint_demux(
            socket.clone(),
            local_keys,
            verifier.clone(),
            policy.clone(),
            hints.clone(),
            stun_waiters.clone(),
            session_senders.clone(),
            active_links.clone(),
            live_links.clone(),
            local_candidates.clone(),
            excluded_direct_cidrs.clone(),
            accepted_tx,
        ));

        Ok(Self {
            local_addr,
            socket,
            verifier,
            policy,
            hints,
            stun_waiters,
            session_senders,
            active_links,
            live_links,
            local_candidates,
            excluded_direct_cidrs,
            accepted_rx: Mutex::new(accepted_rx),
            task,
        })
    }

    /// Initiates a 1-RTT Noise IK `PeerLink` multiplexed over THIS endpoint's bound UDP socket,
    /// so outbound packets use the exact STUN-mapped NAT port advertised to the remote peer!
    pub async fn connect(&self, cfg: ConnectConfig) -> Result<PeerLink, P2pError> {
        let session_id = cfg.session_id;
        let (udp_in_tx, udp_in_rx) = mpsc::channel(PACKET_CHANNEL_CAP);
        self.session_senders
            .lock()
            .await
            .insert(session_id, udp_in_tx);
        let mut guard = PendingSessionGuard {
            session_id,
            senders: Some(self.session_senders.clone()),
        };
        let res = PeerLink::connect_over_channel(
            cfg,
            self.socket.clone(),
            udp_in_rx,
            None,
            Some(self.session_senders.clone()),
            Some(Arc::downgrade(&self.live_links)),
            Some(self.local_candidates.clone()),
            Some(self.excluded_direct_cidrs.clone()),
        )
        .await;
        if res.is_ok() {
            guard.disarm();
        }
        res
    }

    /// Registers remote SD-WAN subnets currently routed into this node's TUN interface (e.g.
    /// `192.168.31.0/24 dev moralink0`) so in-band `Channel::Control` candidate refreshes never
    /// accept a peer LAN IP that would recursively loop back through TUN.
    pub fn set_excluded_direct_cidrs(&self, cidrs: Vec<(Ipv4Addr, u8)>) {
        *self
            .excluded_direct_cidrs
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cidrs;
    }

    /// Updates this node's latest local physical LAN + STUN-mapped direct candidates.
    /// Whenever the candidate set changes, every live Relay session (inbound AND outbound)
    /// is woken immediately to sync fresh candidates over `Channel::Control` and punch simultaneously.
    pub fn set_local_candidates(&self, candidates: Vec<SocketAddr>) {
        let mut cleaned: Vec<SocketAddr> = Vec::new();
        for addr in candidates {
            if !addr.ip().is_unspecified()
                && !addr.ip().is_loopback()
                && !is_overlay_virtual_addr(addr)
                && !cleaned.contains(&addr)
            {
                cleaned.push(addr);
            }
        }
        let changed = {
            let mut guard = self
                .local_candidates
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if *guard == cleaned {
                false
            } else {
                *guard = cleaned;
                true
            }
        };
        if !changed {
            return;
        }
        let live = self.live_links.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut guard = live.lock().await;
                let mut to_notify: Vec<Arc<Notify>> = Vec::new();
                guard.retain(|_, ctrl| {
                    let Some(ps) = ctrl.path_state.upgrade() else {
                        return false;
                    };
                    let mut st = ps.write().unwrap_or_else(|e| e.into_inner());
                    if st.kind == PeerPathKind::Relay {
                        st.sync_candidates_pending = true;
                        to_notify.push(ctrl.hint_notify.clone());
                    }
                    true
                });
                drop(guard);
                for n in to_notify {
                    n.notify_one();
                }
            });
        }
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn update_policy(&self, policy: LocalSovereigntyPolicy) {
        *self.policy.write().unwrap() = policy;
    }

    /// Probes a STUN responder (such as `astmora-server`'s built-in UDP relay STUN endpoint)
    /// using THIS endpoint's bound UDP socket to discover the exact NAT-mapped public address.
    pub async fn probe_stun(
        &self,
        stun_server: SocketAddr,
        timeout: Duration,
    ) -> Result<SocketAddr, P2pError> {
        let (tx_id, req) = crate::stun::binding_request();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.stun_waiters.lock().await.insert(tx_id, tx);

        let half = (timeout / 2).max(Duration::from_millis(120));
        let _ = self.socket.send_to(&req, stun_server).await;

        let res = tokio::select! {
            got = tokio::time::timeout(timeout, rx) => {
                match got {
                    Ok(Ok(addr)) => Ok(addr),
                    _ => Err(P2pError::Timeout),
                }
            }
            _ = async {
                tokio::time::sleep(half).await;
                let _ = self.socket.send_to(&req, stun_server).await;
                std::future::pending::<()>().await;
            } => unreachable!(),
        };
        if res.is_err() {
            self.stun_waiters.lock().await.remove(&tx_id);
        }
        res
    }

    /// Registers an incoming session hint pushed by the control server, binds the relay,
    /// and fires outbound NAT-punch packets to peer candidates concurrently.
    pub async fn prepare_incoming(
        &self,
        session_id: u64,
        relay_addr: Option<SocketAddr>,
        relay_ticket: Option<&SignedRelayTicket>,
        peer_candidates: Vec<SocketAddr>,
    ) -> Result<(), P2pError> {
        let peer_candidates: Vec<SocketAddr> = peer_candidates
            .into_iter()
            .filter(|c| !is_overlay_virtual_addr(*c))
            .collect();
        {
            let mut hints = self.hints.lock().await;
            if hints.len() >= 128 {
                let now = Instant::now();
                hints.retain(|_, h| now.duration_since(h.created_at) < Duration::from_secs(60));
            }
            hints.insert(
                session_id,
                IncomingSessionHint {
                    relay_addr,
                    relay_ticket: relay_ticket.cloned(),
                    peer_candidates: peer_candidates.clone(),
                    created_at: Instant::now(),
                },
            );
        }
        if let (Some(addr), Some(rt)) = (relay_addr, relay_ticket) {
            let pkt = encode_relay_bind(session_id, rt)?;
            self.socket.send_to(&pkt, addr).await?;
        }
        // If HandshakeInit already arrived before this IncomingHint, merge candidates straight
        // into the live PeerLink so its probe loop punches & upgrades Relay -> Direct immediately.
        if let Some((link, _)) = self.active_links.lock().await.get(&session_id).cloned() {
            link.merge_peer_hint(&peer_candidates, relay_addr, relay_ticket.cloned());
        }
        // Fire lightweight UDP NAT-hole-punching packets toward peer candidates so our NAT
        // opens an inbound pinhole before the initiator's direct HandshakeInit arrives.
        const PUNCH_MARKER: &[u8] = b"AMLP";
        for cand in &peer_candidates {
            if !cand.ip().is_unspecified()
                && !cand.ip().is_loopback()
                && !is_overlay_virtual_addr(*cand)
            {
                let _ = self.socket.send_to(PUNCH_MARKER, cand).await;
            }
        }
        Ok(())
    }

    /// Applies an instant `<1s` revocation push and terminates every matching active `PeerLink`!
    pub async fn apply_revocation(
        &self,
        target: astmora_identity::RevokeTarget,
        revoked_at_ts: i64,
    ) -> usize {
        {
            let mut v = self.verifier.lock().unwrap_or_else(|e| e.into_inner());
            v.apply_revocation(target, revoked_at_ts);
        }
        let to_kill: Vec<Arc<PeerLink>> = {
            let mut active = self.active_links.lock().await;
            let v = self.verifier.lock().unwrap_or_else(|e| e.into_inner());
            let mut kill_sids = Vec::new();
            for (sid, (_, tkt)) in active.iter() {
                if v.is_session_revoked(tkt) {
                    kill_sids.push(*sid);
                }
            }
            let mut links = Vec::with_capacity(kill_sids.len());
            for sid in kill_sids {
                if let Some((link, _)) = active.remove(&sid) {
                    links.push(link);
                }
            }
            links
        };
        let count = to_kill.len();
        for link in to_kill {
            link.close().await;
        }
        count
    }

    pub async fn accept(&self) -> Option<AcceptedPeerLink> {
        self.accepted_rx.lock().await.recv().await
    }

    /// Notifies ALL live links (both inbound accepted AND outbound initiated) on this endpoint
    /// that the host network changed.
    pub async fn notify_network_changed(&self) {
        let mut to_notify: Vec<Arc<Notify>> = Vec::new();
        {
            let mut guard = self.live_links.lock().await;
            guard.retain(|_, ctrl| {
                let Some(ps) = ctrl.path_state.upgrade() else {
                    return false;
                };
                let mut st = ps.write().unwrap_or_else(|e| e.into_inner());
                st.failed_direct_backoff.clear();
                st.missed_direct_probes = 0;
                st.last_relay_rebind = None;
                st.force_rebind_and_probe = true;
                st.sync_candidates_pending = true;
                to_notify.push(ctrl.hint_notify.clone());
                true
            });
        }
        for n in to_notify {
            n.notify_one();
        }
    }

    /// Stops the packet demux and tears down every session accepted on this endpoint. Sessions
    /// this node initiated belong to whoever dialled them and end when their owner drops them.
    pub fn shutdown(&self) {
        self.task.abort();
        let active = self.active_links.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut guard = active.lock().await;
                for (_, (link, _)) in guard.drain() {
                    link.close().await;
                }
            });
        }
    }
}

impl Drop for PeerLinkEndpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_endpoint_demux(
    socket: Arc<UdpSocket>,
    local_keys: Arc<NodeKeypair>,
    verifier: Arc<std::sync::Mutex<TicketVerifier>>,
    policy: Arc<RwLock<LocalSovereigntyPolicy>>,
    hints: Arc<Mutex<HashMap<u64, IncomingSessionHint>>>,
    stun_waiters: StunWaitersMap,
    session_senders: SessionSendersMap,
    active_links: ActiveLinksMap,
    live_links: LiveLinksMap,
    local_candidates: Arc<RwLock<Vec<SocketAddr>>>,
    excluded_direct_cidrs: Arc<RwLock<Vec<(Ipv4Addr, u8)>>>,
    accepted_tx: mpsc::Sender<AcceptedPeerLink>,
) {
    let mut buf = vec![0u8; 65_535];
    // Lock-free 1-entry hot route cache: avoids async Mutex + HashMap lookup + Sender clone
    // on 99.9% of continuous 60fps video packets from the active session.
    let mut cached_route: Option<(u64, mpsc::Sender<(Vec<u8>, SocketAddr)>)> = None;

    loop {
        let first = match socket.recv_from(&mut buf).await {
            Ok(pair) => pair,
            Err(_) => continue,
        };
        let mut cur = Some(first);
        let mut drained = 0usize;
        while let Some((n, from)) = cur.take() {
            let pkt = &buf[..n];
            let mut handled_fast = false;
            if crate::stun::is_stun_message(pkt) {
                if let Ok(Some((tx_id, mapped))) = crate::stun::parse_binding_success(pkt)
                    && let Some(waiter) = stun_waiters.lock().await.remove(&tx_id)
                {
                    let _ = waiter.send(mapped);
                }
                handled_fast = true;
            } else if let Ok(hdr) = OuterHeader::decode(pkt) {
                // Route all existing inbound & outbound session packets (including RelayBindAck & HandshakeResp!)
                // by session_id so initiators share this endpoint's STUN-mapped UDP port cleanly.
                let is_relay_bind_req = hdr.pkt_type == PktType::RelayBind && hdr.counter == 0;
                if hdr.pkt_type != PktType::HandshakeInit && !is_relay_bind_req {
                    if let Some((cid, ref tx)) = cached_route
                        && cid == hdr.session_id
                    {
                        if tx.try_send((pkt.to_vec(), from)).is_err() && tx.is_closed() {
                            cached_route = None;
                            session_senders.lock().await.remove(&hdr.session_id);
                            active_links.lock().await.remove(&hdr.session_id);
                        }
                    } else {
                        let sender_opt = session_senders.lock().await.get(&hdr.session_id).cloned();
                        if let Some(tx) = sender_opt {
                            if tx.try_send((pkt.to_vec(), from)).is_err() && tx.is_closed() {
                                session_senders.lock().await.remove(&hdr.session_id);
                                active_links.lock().await.remove(&hdr.session_id);
                            } else {
                                cached_route = Some((hdr.session_id, tx));
                            }
                        }
                    }
                    handled_fast = true;
                } else if hdr.pkt_type == PktType::HandshakeInit {
                    // Reject HandshakeInit arriving over MoraLink's own overlay virtual IP (100.64.0.0/10)
                    // so we never establish a recursive tunnel-in-tunnel session!
                    if is_overlay_virtual_addr(from) {
                        debug!(session_id = hdr.session_id, %from, "ignoring HandshakeInit from overlay virtual IP");
                        handled_fast = true;
                    } else if !session_senders.lock().await.contains_key(&hdr.session_id) {
                        if let Ok(pending) = PendingResponderHandshake::receive(pkt, &local_keys) {
                            let now_ts = unix_now_secs();
                            let ticket_res = {
                                let mut v = verifier.lock().unwrap_or_else(|e| e.into_inner());
                                v.verify_connect_ticket(
                                    &pending.signed_ticket,
                                    &pending.init_payload.ed25519_pub,
                                    now_ts,
                                )
                            };
                            match ticket_res {
                                Ok(ticket) => {
                                    let perms_res = {
                                        let pol = policy.read().unwrap().clone();
                                        pol.evaluate_inbound(
                                            &ticket.caps,
                                            &ticket.allowed_targets,
                                            ticket.allowed_actions.as_deref(),
                                            ticket.confirm_required,
                                            pending.init_payload.is_ai_automation,
                                            InboundConfirmation::None,
                                        )
                                    };
                                    match perms_res {
                                        Ok(permissions) => {
                                            match pending.accept(&local_keys, permissions.virtual_display_only) {
                                                Ok((cipher, resp_pkt)) => {
                                                    if socket.send_to(&resp_pkt, from).await.is_ok() {
                                                        let hint = hints.lock().await.remove(&hdr.session_id);
                                                        let relay_addr = hint.as_ref().and_then(|h| h.relay_addr);
                                                        let relay_ticket = hint.as_ref().and_then(|h| h.relay_ticket.clone());
                                                        let peer_candidates = hint.map(|h| h.peer_candidates).unwrap_or_default();
                                                        let initial_kind = if Some(from) == relay_addr {
                                                            PeerPathKind::Relay
                                                        } else {
                                                            PeerPathKind::Direct
                                                        };
                                                        let (udp_in_tx, udp_in_rx) = mpsc::channel(PACKET_CHANNEL_CAP);
                                                        session_senders
                                                            .lock()
                                                            .await
                                                            .insert(hdr.session_id, udp_in_tx);
                                                        let link = Arc::new(PeerLink::spawn_established(
                                                            false,
                                                            hdr.session_id,
                                                            ticket.src_node_id,
                                                            Arc::new(cipher),
                                                            socket.clone(),
                                                            from,
                                                            initial_kind,
                                                            0,
                                                            relay_addr,
                                                            relay_ticket,
                                                            peer_candidates,
                                                            udp_in_rx,
                                                            DEFAULT_IDLE_TIMEOUT,
                                                            Some(session_senders.clone()),
                                                            Some(Arc::downgrade(&active_links)),
                                                            Some(Arc::downgrade(&live_links)),
                                                            Some(local_candidates.clone()),
                                                            Some(excluded_direct_cidrs.clone()),
                                                        ));
                                                        if !link.is_closed() {
                                                            active_links
                                                                .lock()
                                                                .await
                                                                .insert(hdr.session_id, (link.clone(), ticket.clone()));
                                                        }
                                                        if accepted_tx
                                                            .send(AcceptedPeerLink {
                                                                link,
                                                                ticket,
                                                                permissions,
                                                            })
                                                            .await
                                                            .is_err()
                                                        {
                                                            return;
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    warn!(%from, "failed to build HandshakeResp: {e}");
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            warn!(%from, session_id = hdr.session_id, "local sovereignty rejected session: {e}");
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!(%from, session_id = hdr.session_id, "ticket verification rejected: {e}");
                                }
                            }
                        } else {
                            debug!(%from, session_id = hdr.session_id, "dropped invalid HandshakeInit");
                        }
                    }
                }
            }
            drained += 1;
            if !handled_fast || drained >= 32 {
                break;
            }
            match socket.try_recv_from(&mut buf) {
                Ok(pair) => cur = Some(pair),
                Err(_) => break,
            }
        }
    }
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::StreamKind;
    use crate::relay::RelayServer;
    use astmora_identity::{Capability, CapabilitySet, RelayTicket};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn relay_headstart_hot_migrates_to_direct_without_breaking_active_stream() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.test";
        let now = unix_now_secs();
        let session_id = 0x1234_5678_9abc_def0;

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();

        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Control]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();

        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: domain.into(),
            session_id,
            src_node_id: alice.node_id(),
            dst_node_id: bob.node_id(),
            iss_ts: now,
            exp_ts: now + 300,
            max_bps: 0,
        };
        let signed_rt = SignedRelayTicket::sign(&relay_ticket, &server_kp).unwrap();

        // Bob binds to relay first.
        bob_ep
            .prepare_incoming(session_id, Some(relay.local_addr()), Some(&signed_rt), vec![])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let bob_direct_addr = bob_ep.local_addr();

        // Alice connects with relay + direct candidate; verify Ch2 stream works cleanly!
        let alice_link = PeerLink::connect(ConnectConfig {
            session_id,
            local_keys: alice.clone(),
            remote_node_id: bob.node_id(),
            remote_ed25519_pub: bob.ed25519_public(),
            remote_x25519_pub: bob.x25519_public(),
            direct_candidates: vec![bob_direct_addr],
            relay_addr: Some(relay.local_addr()),
            signed_ticket,
            signed_relay_ticket: Some(signed_rt),
            is_ai_automation: false,
            idle_timeout: Some(Duration::from_secs(30)),
        })
        .await
        .unwrap();

        let accepted = bob_ep.accept().await.unwrap();

        // Echo server on Bob's accepted stream.
        let bob_link = accepted.link.clone();
        let echo_task = tokio::spawn(async move {
            let (hdr, mut stream) = bob_link.accept_stream().await.unwrap();
            assert_eq!(hdr.stream, StreamKind::Rpc);
            let mut buf = [0u8; 64];
            for _ in 0..2 {
                let n = stream.read(&mut buf).await.unwrap();
                stream.write_all(&buf[..n]).await.unwrap();
                stream.flush().await.unwrap();
            }
        });

        let mut s = alice_link
            .open_stream(StreamHeader {
                stream: StreamKind::Rpc,
            })
            .await
            .unwrap();
        s.write_all(b"msg-before-upgrade").await.unwrap();
        s.flush().await.unwrap();
        let mut out = [0u8; 64];
        let n = s.read(&mut out).await.unwrap();
        assert_eq!(&out[..n], b"msg-before-upgrade");

        // Wait briefly for direct probes to guarantee Direct path (even if started via Relay).
        tokio::time::sleep(Duration::from_millis(650)).await;
        assert_eq!(alice_link.path_snapshot().kind, PeerPathKind::Direct);

        // Same open stream continues seamlessly after Path Migration!
        s.write_all(b"msg-after-direct").await.unwrap();
        s.flush().await.unwrap();
        let n2 = s.read(&mut out).await.unwrap();
        assert_eq!(&out[..n2], b"msg-after-direct");

        echo_task.await.unwrap();
        alice_link.close().await;
        bob_ep.shutdown();
        relay.shutdown();
    }

    #[tokio::test]
    async fn endpoint_stun_probe_discovers_mapped_addr_and_ch1_works_end_to_end() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.stun.test";
        let now = unix_now_secs();
        let session_id = 0x55aa_1122_3344_7788;

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();

        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        // STUN probe through PeerLinkEndpoint's live demux socket returns exact bound port!
        let mapped = bob_ep
            .probe_stun(relay.local_addr(), Duration::from_secs(2))
            .await
            .expect("STUN binding should succeed");
        assert_eq!(mapped, bob_ep.local_addr());

        // Verify Ch1 RealtimeExt datagrams work cleanly alongside active demux.
        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Observe, Capability::PortForward]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();
        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: domain.into(),
            session_id,
            src_node_id: alice.node_id(),
            dst_node_id: bob.node_id(),
            iss_ts: now,
            exp_ts: now + 300,
            max_bps: 0,
        };
        let signed_rt = SignedRelayTicket::sign(&relay_ticket, &server_kp).unwrap();
        bob_ep
            .prepare_incoming(session_id, Some(relay.local_addr()), Some(&signed_rt), vec![])
            .await
            .unwrap();

        let alice_link = PeerLink::connect(ConnectConfig {
            session_id,
            local_keys: alice.clone(),
            remote_node_id: bob.node_id(),
            remote_ed25519_pub: bob.ed25519_public(),
            remote_x25519_pub: bob.x25519_public(),
            direct_candidates: vec![mapped],
            relay_addr: Some(relay.local_addr()),
            signed_ticket,
            signed_relay_ticket: Some(signed_rt),
            is_ai_automation: false,
            idle_timeout: Some(Duration::from_secs(30)),
        })
        .await
        .unwrap();
        let accepted = bob_ep.accept().await.unwrap();

        alice_link.send_ext_datagram(b"ch1-hello").await.unwrap();
        let got = tokio::time::timeout(Duration::from_secs(2), accepted.link.recv_ext_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"ch1-hello");

        accepted.link.send_ext_datagram(b"ch1-pong").await.unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(2), alice_link.recv_ext_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, b"ch1-pong");

        alice_link.close().await;
        bob_ep.shutdown();
        relay.shutdown();
    }

    #[tokio::test]
    async fn direct_path_fails_over_to_relay_when_direct_stalls() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.failover.test";
        let now = unix_now_secs();
        let session_id = 0x9988_7766_5544_3322;

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();

        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Observe]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();
        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: domain.into(),
            session_id,
            src_node_id: alice.node_id(),
            dst_node_id: bob.node_id(),
            iss_ts: now,
            exp_ts: now + 300,
            max_bps: 0,
        };
        let signed_rt = SignedRelayTicket::sign(&relay_ticket, &server_kp).unwrap();

        bob_ep
            .prepare_incoming(session_id, Some(relay.local_addr()), Some(&signed_rt), vec![])
            .await
            .unwrap();
        let alice_link = PeerLink::connect(ConnectConfig {
            session_id,
            local_keys: alice.clone(),
            remote_node_id: bob.node_id(),
            remote_ed25519_pub: bob.ed25519_public(),
            remote_x25519_pub: bob.x25519_public(),
            direct_candidates: vec![bob_ep.local_addr()],
            relay_addr: Some(relay.local_addr()),
            signed_ticket,
            signed_relay_ticket: Some(signed_rt),
            is_ai_automation: false,
            idle_timeout: Some(Duration::from_secs(30)),
        })
        .await
        .unwrap();
        let accepted = bob_ep.accept().await.unwrap();

        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(alice_link.path_snapshot().kind, PeerPathKind::Direct);

        // Simulate sudden asymmetric direct-path blackhole by pointing Alice's active_addr at a dead port.
        // Even while Bob's incoming probes keep Alice's `last_rx` fresh, 8 missed ProbeAcks (~2s) must
        // automatically trigger Direct -> Relay failover and keep Ch1 traffic flowing!
        {
            let dead_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let dead_addr = dead_sock.local_addr().unwrap();
            drop(dead_sock);
            let mut st = alice_link.path_state.write().unwrap();
            st.active_addr = dead_addr;
            st.direct_candidates.clear();
        }

        let mut failed_over = false;
        for _ in 0..35 {
            if alice_link.path_snapshot().kind == PeerPathKind::Relay {
                failed_over = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(failed_over, "alice_link should fail over Direct -> Relay on stalled path");

        // Ch1 datagram still flows through Relay seamlessly after Direct -> Relay failover!
        alice_link.send_ext_datagram(b"survived-failover").await.unwrap();
        let got = tokio::time::timeout(Duration::from_secs(2), accepted.link.recv_ext_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"survived-failover");

        // Bob should also have followed the Direct -> Relay failover on receiving Data over Relay.
        assert_eq!(accepted.link.path_snapshot().kind, PeerPathKind::Relay);

        alice_link.close().await;
        bob_ep.shutdown();
        relay.shutdown();
    }

    #[tokio::test]
    async fn direct_path_does_not_fail_over_while_direct_data_flows() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.nofailover.test";
        let now = unix_now_secs();
        let session_id = 0xaaaa_bbbb_cccc_dddd;

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();
        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Observe]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();
        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: domain.into(),
            session_id,
            src_node_id: alice.node_id(),
            dst_node_id: bob.node_id(),
            iss_ts: now,
            exp_ts: now + 300,
            max_bps: 0,
        };
        let signed_rt = SignedRelayTicket::sign(&relay_ticket, &server_kp).unwrap();

        bob_ep
            .prepare_incoming(session_id, Some(relay.local_addr()), Some(&signed_rt), vec![])
            .await
            .unwrap();
        let alice_link = PeerLink::connect(ConnectConfig {
            session_id,
            local_keys: alice.clone(),
            remote_node_id: bob.node_id(),
            remote_ed25519_pub: bob.ed25519_public(),
            remote_x25519_pub: bob.x25519_public(),
            direct_candidates: vec![bob_ep.local_addr()],
            relay_addr: Some(relay.local_addr()),
            signed_ticket,
            signed_relay_ticket: Some(signed_rt),
            is_ai_automation: false,
            idle_timeout: Some(Duration::from_secs(30)),
        })
        .await
        .unwrap();
        let accepted = bob_ep.accept().await.unwrap();

        let snap = alice_link.wait_for_direct(Duration::from_secs(1)).await;
        assert_eq!(snap.kind, PeerPathKind::Direct);

        // Simulate high missed_direct_probes (e.g. lost/delayed keepalive probes during 60fps bursts)
        // followed by a single live Data packet from Bob's active direct address: counter MUST reset!
        {
            let mut st = alice_link.path_state.write().unwrap();
            st.missed_direct_probes = DIRECT_FAILOVER_MISSED_PROBES - 1;
        }
        accepted.link.send_ext_datagram(b"video-shard").await.unwrap();
        let got = tokio::time::timeout(Duration::from_secs(1), alice_link.recv_ext_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"video-shard");
        assert_eq!(alice_link.path_state.read().unwrap().missed_direct_probes, 0);
        assert_eq!(alice_link.path_snapshot().kind, PeerPathKind::Direct);

        alice_link.close().await;
        accepted.link.close().await;
        bob_ep.shutdown();
        relay.shutdown();
    }

    #[tokio::test]
    async fn endpoint_connect_reuses_bound_socket_port_for_nat_hole_punching() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.shared-port";
        let now = unix_now_secs();
        let session_id = 0x5566_7788_99aa_bbcc;

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();

        let alice_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            alice.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Tun]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();
        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: domain.into(),
            session_id,
            src_node_id: alice.node_id(),
            dst_node_id: bob.node_id(),
            iss_ts: now,
            exp_ts: now + 60,
            max_bps: 100_000_000,
        };
        let signed_relay = SignedRelayTicket::sign(&relay_ticket, &server_kp).unwrap();

        // Bob receives Alice's advertised endpoint address (alice_ep.local_addr()) in IncomingHint.
        bob_ep
            .prepare_incoming(
                session_id,
                Some(relay.local_addr()),
                Some(&signed_relay),
                vec![alice_ep.local_addr()],
            )
            .await
            .unwrap();

        let alice_link = alice_ep
            .connect(ConnectConfig {
                session_id,
                local_keys: alice.clone(),
                remote_node_id: bob.node_id(),
                remote_ed25519_pub: bob.ed25519_public(),
                remote_x25519_pub: bob.x25519_public(),
                direct_candidates: vec![bob_ep.local_addr()],
                relay_addr: Some(relay.local_addr()),
                signed_ticket,
                signed_relay_ticket: Some(signed_relay),
                is_ai_automation: false,
                idle_timeout: None,
            })
            .await
            .unwrap();

        let accepted = tokio::time::timeout(Duration::from_secs(3), bob_ep.accept())
            .await
            .unwrap()
            .unwrap();

        // Wait briefly for Direct path confirmation; Bob must see Alice's exact bound endpoint port!
        let mut upgraded = false;
        for _ in 0..20 {
            let a_snap = alice_link.path_snapshot();
            let b_snap = accepted.link.path_snapshot();
            if a_snap.kind == PeerPathKind::Direct && b_snap.kind == PeerPathKind::Direct {
                assert_eq!(a_snap.active_addr, bob_ep.local_addr());
                assert_eq!(b_snap.active_addr, alice_ep.local_addr());
                upgraded = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(upgraded, "shared PeerLinkEndpoint::connect must reach Direct P2P on exact bound port");

        alice_link.close().await;
        accepted.link.close().await;
        alice_ep.shutdown();
        bob_ep.shutdown();
        relay.shutdown();
    }

    #[tokio::test]
    async fn shared_socket_endpoint_rebuilds_on_same_port_and_shutdown_closes_accepted_sessions() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.shared-socket";
        let now = unix_now_secs();
        let session_id = 0x6a6b_6c6d_7e7f_8081;
        let policy = LocalSovereigntyPolicy::unattended_server();

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();

        let socket = Arc::new(
            bind_high_throughput_std_udp("127.0.0.1:0".parse().unwrap()).unwrap(),
        );
        let bound = socket.local_addr().unwrap();
        assert!(
            bind_high_throughput_std_udp(bound).is_err(),
            "the port must stay owned by the caller's socket"
        );

        // An earlier runtime of the same process comes and goes while the socket stays bound.
        let retired = PeerLinkEndpoint::from_shared_socket(
            socket.clone(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            policy.clone(),
        )
        .await
        .unwrap();
        retired.shutdown();
        drop(retired);

        let bob_ep = PeerLinkEndpoint::from_shared_socket(
            socket.clone(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            policy.clone(),
        )
        .await
        .unwrap();
        assert_eq!(bob_ep.local_addr(), bound);
        let alice_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            alice.clone(),
            domain,
            server_kp.ed25519_public(),
            policy,
        )
        .await
        .unwrap();

        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Tun]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();
        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: domain.into(),
            session_id,
            src_node_id: alice.node_id(),
            dst_node_id: bob.node_id(),
            iss_ts: now,
            exp_ts: now + 60,
            max_bps: 100_000_000,
        };
        let signed_relay = SignedRelayTicket::sign(&relay_ticket, &server_kp).unwrap();

        bob_ep
            .prepare_incoming(
                session_id,
                Some(relay.local_addr()),
                Some(&signed_relay),
                vec![alice_ep.local_addr()],
            )
            .await
            .unwrap();

        let alice_link = alice_ep
            .connect(ConnectConfig {
                session_id,
                local_keys: alice.clone(),
                remote_node_id: bob.node_id(),
                remote_ed25519_pub: bob.ed25519_public(),
                remote_x25519_pub: bob.x25519_public(),
                direct_candidates: vec![bob_ep.local_addr()],
                relay_addr: Some(relay.local_addr()),
                signed_ticket,
                signed_relay_ticket: Some(signed_relay),
                is_ai_automation: false,
                idle_timeout: None,
            })
            .await
            .unwrap();
        let accepted = tokio::time::timeout(Duration::from_secs(3), bob_ep.accept())
            .await
            .unwrap()
            .unwrap();

        // The endpoint is still shared, so `shutdown` must not consume it, and it must release
        // the session this endpoint accepted.
        bob_ep.shutdown();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !accepted.link.is_closed() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("shutdown must close sessions accepted on the endpoint");
        assert_eq!(bob_ep.local_addr(), bound);

        alice_link.close().await;
        alice_ep.shutdown();
        bob_ep.shutdown();
        relay.shutdown();
    }

    #[test]
    fn handshake_retry_schedule_and_relay_probe_backoff_bounds() {
        assert_eq!(HANDSHAKE_RETRY_OFFSETS_MS.len(), 7);
        assert_eq!(HANDSHAKE_RETRY_OFFSETS_MS[0], 0);
        assert!(
            HANDSHAKE_RETRY_OFFSETS_MS
                .windows(2)
                .all(|w| w[1] > w[0]),
            "handshake retry offsets must be strictly increasing"
        );
        assert!(
            Duration::from_millis(*HANDSHAKE_RETRY_OFFSETS_MS.last().unwrap()) < HANDSHAKE_TIMEOUT
        );

        assert_eq!(relay_direct_probe_delay(0), Duration::from_millis(120));
        assert_eq!(relay_direct_probe_delay(4), Duration::from_millis(120));
        assert_eq!(relay_direct_probe_delay(5), Duration::from_millis(500));
        assert_eq!(relay_direct_probe_delay(10), Duration::from_millis(500));
        assert_eq!(relay_direct_probe_delay(11), Duration::from_secs(3));
        assert_eq!(relay_direct_probe_delay(14), Duration::from_secs(3));
        assert_eq!(relay_direct_probe_delay(15), Duration::from_secs(30));
        assert_eq!(relay_direct_probe_delay(100), Duration::from_secs(30));
    }

    #[tokio::test]
    async fn relay_unreachable_candidate_and_failed_handshake_do_not_flood() {
        use std::sync::atomic::AtomicUsize;

        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.antiflood.test";
        let now = unix_now_secs();

        // 1. Verify Relay link with an unreachable direct candidate backs off cleanly.
        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();
        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let blackhole_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let blackhole_addr = blackhole_sock.local_addr().unwrap();
        let probe_hits = Arc::new(AtomicUsize::new(0));
        let bh_rx = blackhole_sock.clone();
        let bh_hits = probe_hits.clone();
        let bh_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while bh_rx.recv_from(&mut buf).await.is_ok() {
                bh_hits.fetch_add(1, Ordering::SeqCst);
            }
        });

        let session_id = 0x7777_8888_1111_2222;
        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Observe]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();
        let relay_ticket = RelayTicket {
            tid: RelayTicket::new_tid(),
            domain_id: domain.into(),
            session_id,
            src_node_id: alice.node_id(),
            dst_node_id: bob.node_id(),
            iss_ts: now,
            exp_ts: now + 300,
            max_bps: 0,
        };
        let signed_rt = SignedRelayTicket::sign(&relay_ticket, &server_kp).unwrap();
        bob_ep
            .prepare_incoming(session_id, Some(relay.local_addr()), Some(&signed_rt), vec![])
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;

        let alice_link = PeerLink::connect(ConnectConfig {
            session_id,
            local_keys: alice.clone(),
            remote_node_id: bob.node_id(),
            remote_ed25519_pub: bob.ed25519_public(),
            remote_x25519_pub: bob.x25519_public(),
            direct_candidates: vec![blackhole_addr],
            relay_addr: Some(relay.local_addr()),
            signed_ticket: signed_ticket.clone(),
            signed_relay_ticket: Some(signed_rt),
            is_ai_automation: false,
            idle_timeout: Some(Duration::from_secs(30)),
        })
        .await
        .unwrap();
        let _accepted = bob_ep.accept().await.unwrap();
        assert_eq!(alice_link.path_snapshot().kind, PeerPathKind::Relay);

        // Reset hit counter after initial handshake and observe 1.4s of Relay direct-probing.
        // Schedule: 5 shots at 120ms (0..600ms) + 2 shots at 500ms (~1100ms) => ~7-8 packets total.
        probe_hits.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1400)).await;
        let relay_probe_count = probe_hits.load(Ordering::SeqCst);
        assert!(
            (5..=9).contains(&relay_probe_count),
            "expected bounded Relay backoff probes (5..=9 in 1.4s), got {relay_probe_count}"
        );

        alice_link.close().await;
        bob_ep.shutdown();
        relay.shutdown();

        // 2. Verify failed 5s HandshakeInit uses exponential schedule (exactly 7 sends, not 41).
        probe_hits.store(0, Ordering::SeqCst);
        let res = PeerLink::connect(ConnectConfig {
            session_id: 0x3333_4444_5555_6666,
            local_keys: alice.clone(),
            remote_node_id: bob.node_id(),
            remote_ed25519_pub: bob.ed25519_public(),
            remote_x25519_pub: bob.x25519_public(),
            direct_candidates: vec![blackhole_addr],
            relay_addr: None,
            signed_ticket,
            signed_relay_ticket: None,
            is_ai_automation: false,
            idle_timeout: None,
        })
        .await;
        assert!(matches!(res, Err(P2pError::Timeout)));
        let hs_sends = probe_hits.load(Ordering::SeqCst);
        assert_eq!(
            hs_sends,
            HANDSHAKE_RETRY_OFFSETS_MS.len(),
            "failed handshake must send exact exponential retry count (7), got {hs_sends}"
        );
        bh_task.abort();
    }

    #[test]
    fn overlay_virtual_addresses_are_never_allowed_as_direct_candidates() {
        assert!(is_overlay_virtual_addr("100.64.0.1:53643".parse().unwrap()));
        assert!(is_overlay_virtual_addr("100.127.255.254:16882".parse().unwrap()));
        assert!(is_overlay_virtual_addr("169.254.1.2:9999".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("100.63.255.254:16882".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("192.168.10.104:44843".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("198.51.100.18:16882".parse().unwrap()));
    }

    fn make_test_path_state(
        active_addr: SocketAddr,
        kind: PeerPathKind,
        now: Instant,
    ) -> ActivePathState {
        ActivePathState {
            active_addr,
            kind,
            rtt_ms: 10,
            relay_rtt_ms: if kind == PeerPathKind::Relay { 10 } else { 0 },
            relay_addr: Some("203.0.113.10:16881".parse().unwrap()),
            signed_relay_ticket: None,
            direct_candidates: vec![active_addr],
            direct_consecutive_acks: HashMap::new(),
            better_direct_acks: HashMap::new(),
            failed_direct_backoff: HashMap::new(),
            direct_since: (kind == PeerPathKind::Direct).then_some(now),
            last_rx: now,
            last_direct_data_rx: now,
            missed_direct_probes: 0,
            last_relay_rebind: None,
            force_rebind_and_probe: false,
            sync_candidates_pending: false,
            direct_socket: None,
        }
    }

    #[test]
    fn direct_failover_cooldown_schedule_is_exponential_and_capped() {
        assert_eq!(direct_failover_cooldown(0), Duration::from_secs(15));
        assert_eq!(direct_failover_cooldown(1), Duration::from_secs(15));
        assert_eq!(direct_failover_cooldown(2), Duration::from_secs(60));
        assert_eq!(direct_failover_cooldown(3), Duration::from_secs(180));
        assert_eq!(direct_failover_cooldown(4), Duration::from_secs(300));
        assert_eq!(direct_failover_cooldown(5), Duration::from_secs(300));
        assert_eq!(direct_failover_cooldown(u32::MAX), Duration::from_secs(300));

        let t0 = Instant::now();
        let wlan: SocketAddr = "192.168.31.105:16882".parse().unwrap();
        let eth: SocketAddr = "192.168.31.104:16882".parse().unwrap();
        let mut st = make_test_path_state(wlan, PeerPathKind::Direct, t0);

        assert_eq!(st.record_direct_failure(wlan, t0), Duration::from_secs(15));
        assert_eq!(st.direct_failure_streak(wlan), 1);
        assert_eq!(
            st.record_direct_failure(wlan, t0 + Duration::from_secs(16)),
            Duration::from_secs(60)
        );
        assert_eq!(st.direct_failure_streak(wlan), 2);
        assert_eq!(
            st.record_direct_failure(wlan, t0 + Duration::from_secs(77)),
            Duration::from_secs(180)
        );
        assert_eq!(st.direct_failure_streak(wlan), 3);
        assert_eq!(
            st.record_direct_failure(wlan, t0 + Duration::from_secs(260)),
            Duration::from_secs(300)
        );
        assert_eq!(st.direct_failure_streak(wlan), 4);
        assert_eq!(
            st.record_direct_failure(wlan, t0 + Duration::from_secs(565)),
            Duration::from_secs(300)
        );
        assert_eq!(st.direct_failure_streak(wlan), 5);

        // An independent candidate starts at the first tier unaffected by wlan's streak.
        assert!(!st.is_direct_in_cooldown(eth, t0 + Duration::from_secs(565)));
        assert_eq!(
            st.record_direct_failure(eth, t0 + Duration::from_secs(565)),
            Duration::from_secs(15)
        );
        assert_eq!(st.direct_failure_streak(eth), 1);
    }

    #[test]
    fn direct_failover_cooldown_expiry_allows_retry_while_preserving_streak() {
        let t0 = Instant::now();
        let wlan: SocketAddr = "192.168.31.105:16882".parse().unwrap();
        let mut st = make_test_path_state(wlan, PeerPathKind::Direct, t0);

        // 1st failure: 15s cooldown.
        assert_eq!(st.record_direct_failure(wlan, t0), Duration::from_secs(15));
        assert!(st.is_direct_in_cooldown(wlan, t0 + Duration::from_secs(14)));

        // At cooldown expiry, periodic pruning must NOT drop the streak counter; retry is allowed.
        let t1 = t0 + Duration::from_secs(15);
        st.prune_stale_direct_failures(t1);
        assert!(!st.is_direct_in_cooldown(wlan, t1));
        assert_eq!(st.direct_failure_streak(wlan), 1);

        // Immediate repeat failure steps up to 60s instead of resetting to 15s.
        let t2 = t1 + Duration::from_secs(2);
        assert_eq!(st.record_direct_failure(wlan, t2), Duration::from_secs(60));
        assert!(st.is_direct_in_cooldown(wlan, t2 + Duration::from_secs(59)));
        let t3 = t2 + Duration::from_secs(60);
        st.prune_stale_direct_failures(t3);
        assert!(!st.is_direct_in_cooldown(wlan, t3));
        assert_eq!(st.direct_failure_streak(wlan), 2);

        // Next repeat failure steps up to 180s, then 300s cap even across expiry + prune.
        assert_eq!(st.record_direct_failure(wlan, t3), Duration::from_secs(180));
        let t4 = t3 + Duration::from_secs(180);
        st.prune_stale_direct_failures(t4);
        assert!(!st.is_direct_in_cooldown(wlan, t4));
        assert_eq!(st.direct_failure_streak(wlan), 3);

        assert_eq!(st.record_direct_failure(wlan, t4), Duration::from_secs(300));
        let t5 = t4 + Duration::from_secs(300);
        st.prune_stale_direct_failures(t5);
        assert!(!st.is_direct_in_cooldown(wlan, t5));
        assert_eq!(st.direct_failure_streak(wlan), 4);
        assert_eq!(
            st.record_direct_failure(wlan, t5 + Duration::from_secs(5)),
            Duration::from_secs(300)
        );
        assert_eq!(st.direct_failure_streak(wlan), 5);
    }

    #[test]
    fn direct_failover_streak_resets_on_sustained_direct_health_or_explicit_reset() {
        let t0 = Instant::now();
        let wlan: SocketAddr = "192.168.31.105:16882".parse().unwrap();
        let eth: SocketAddr = "192.168.31.104:16882".parse().unwrap();
        let mut st = make_test_path_state(wlan, PeerPathKind::Direct, t0);

        // Explicit reset clears streak and active cooldown.
        assert_eq!(st.record_direct_failure(wlan, t0), Duration::from_secs(15));
        assert_eq!(
            st.record_direct_failure(wlan, t0 + Duration::from_secs(15)),
            Duration::from_secs(60)
        );
        assert_eq!(
            st.record_direct_failure(wlan, t0 + Duration::from_secs(75)),
            Duration::from_secs(180)
        );
        st.reset_direct_failure(wlan);
        assert_eq!(st.direct_failure_streak(wlan), 0);
        assert!(!st.is_direct_in_cooldown(wlan, t0 + Duration::from_secs(76)));
        assert_eq!(
            st.record_direct_failure(wlan, t0 + Duration::from_secs(76)),
            Duration::from_secs(15)
        );

        // Sustained healthy Direct delivery (>= 30s) clears only the active Direct address's streak.
        let t_fail2 = t0 + Duration::from_secs(92);
        assert_eq!(st.record_direct_failure(wlan, t_fail2), Duration::from_secs(60));
        assert_eq!(st.record_direct_failure(eth, t_fail2), Duration::from_secs(15));
        assert_eq!(st.direct_failure_streak(wlan), 2);
        assert_eq!(st.direct_failure_streak(eth), 1);

        let t_back_on_wlan = t_fail2 + Duration::from_secs(61);
        st.active_addr = wlan;
        st.kind = PeerPathKind::Direct;
        st.direct_since = Some(t_back_on_wlan);
        st.missed_direct_probes = 3;

        // Just under 30s healthy: missed probes reset, but streak stays preserved against flap loops.
        st.note_direct_healthy(wlan, t_back_on_wlan + Duration::from_secs(29));
        assert_eq!(st.missed_direct_probes, 0);
        assert_eq!(st.direct_failure_streak(wlan), 2);

        // At 30s sustained healthy Direct delivery: wlan streak clears, eth's streak stays intact.
        st.note_direct_healthy(wlan, t_back_on_wlan + DIRECT_HEALTHY_RESET_WINDOW);
        assert_eq!(st.direct_failure_streak(wlan), 0);
        assert_eq!(st.direct_failure_streak(eth), 1);

        // Next failure on wlan starts fresh at 15s.
        assert_eq!(
            st.record_direct_failure(wlan, t_back_on_wlan + Duration::from_secs(40)),
            Duration::from_secs(15)
        );
        assert_eq!(st.direct_failure_streak(wlan), 1);
    }

    #[test]
    fn direct_failover_stale_streak_decays_and_map_stays_bounded() {
        let t0 = Instant::now();
        let wlan: SocketAddr = "192.168.31.105:16882".parse().unwrap();
        let mut st = make_test_path_state(wlan, PeerPathKind::Direct, t0);

        // Build streak to 3 (180s cooldown).
        let _ = st.record_direct_failure(wlan, t0);
        let _ = st.record_direct_failure(wlan, t0 + Duration::from_secs(15));
        let t_last = t0 + Duration::from_secs(75);
        assert_eq!(st.record_direct_failure(wlan, t_last), Duration::from_secs(180));
        assert_eq!(st.direct_failure_streak(wlan), 3);

        // Just before 10-minute decay window: entry is still kept.
        st.prune_stale_direct_failures(t_last + DIRECT_FAILOVER_STREAK_DECAY - Duration::from_secs(1));
        assert_eq!(st.direct_failure_streak(wlan), 3);

        // At 10-minute decay window: stale entry is pruned cleanly.
        let t_decayed = t_last + DIRECT_FAILOVER_STREAK_DECAY;
        st.prune_stale_direct_failures(t_decayed);
        assert_eq!(st.direct_failure_streak(wlan), 0);
        assert!(st.failed_direct_backoff.is_empty());

        // Verify decay also triggers inside record_direct_failure without an intervening prune.
        let _ = st.record_direct_failure(wlan, t_decayed);
        let t_second = t_decayed + Duration::from_secs(15);
        assert_eq!(st.record_direct_failure(wlan, t_second), Duration::from_secs(60));
        assert_eq!(
            st.record_direct_failure(wlan, t_second + DIRECT_FAILOVER_STREAK_DECAY),
            Duration::from_secs(15)
        );
        assert_eq!(st.direct_failure_streak(wlan), 1);

        // Bounded map size: inserting more than MAX_FAILED_DIRECT_BACKOFF_ENTRIES caps cleanly.
        let t_cap = t_second + DIRECT_FAILOVER_STREAK_DECAY + Duration::from_secs(1);
        st.failed_direct_backoff.clear();
        for i in 0..(MAX_FAILED_DIRECT_BACKOFF_ENTRIES + 8) {
            let addr: SocketAddr = format!("198.51.100.{}:16882", (i % 250) + 1).parse().unwrap();
            let _ = st.record_direct_failure(addr, t_cap + Duration::from_millis(i as u64));
        }
        assert_eq!(st.failed_direct_backoff.len(), MAX_FAILED_DIRECT_BACKOFF_ENTRIES);
        let newest: SocketAddr = format!(
            "198.51.100.{}:16882",
            ((MAX_FAILED_DIRECT_BACKOFF_ENTRIES + 7) % 250) + 1
        )
        .parse()
        .unwrap();
        assert_eq!(st.direct_failure_streak(newest), 1);
    }

    #[test]
    fn overlay_virtual_addr_blocks_active_cidr_and_legacy_cgnat() {
        assert!(is_overlay_virtual_addr("10.123.45.184:16882".parse().unwrap()));
        assert!(is_overlay_virtual_addr("10.123.45.110:53643".parse().unwrap()));
        assert!(is_overlay_virtual_addr("100.64.0.1:53643".parse().unwrap()));
        assert!(is_overlay_virtual_addr("169.254.1.2:53643".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("10.123.46.1:16882".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("192.168.10.110:16882".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("198.51.100.18:16882".parse().unwrap()));
    }

    #[test]
    fn cooldown_helpers_track_earliest_expiry_and_short_flap_guard() {
        let t0 = Instant::now();
        let lan: SocketAddr = "192.168.31.5:39039".parse().unwrap();
        let wan: SocketAddr = "198.51.100.5:39039".parse().unwrap();
        let mut st = make_test_path_state(lan, PeerPathKind::Relay, t0);
        st.active_addr = st.relay_addr.unwrap();
        st.direct_candidates = vec![lan, wan];

        assert_eq!(st.earliest_direct_cooldown_expiry(t0), None);
        assert!(!st.recently_failed_within(lan, t0, Duration::from_secs(2)));

        let _ = st.record_direct_failure(lan, t0); // 15s cooldown
        let _ = st.record_direct_failure(wan, t0 + Duration::from_secs(1)); // 15s cooldown (expires at t0+16s)

        assert_eq!(
            st.earliest_direct_cooldown_expiry(t0 + Duration::from_secs(2)),
            Some(t0 + Duration::from_secs(15))
        );
        assert!(st.recently_failed_within(lan, t0 + Duration::from_secs(1), Duration::from_secs(2)));
        assert!(!st.recently_failed_within(lan, t0 + Duration::from_secs(3), Duration::from_secs(2)));
        // After lan expires at t0+15s, earliest remaining active cooldown is wan at t0+16s.
        assert_eq!(
            st.earliest_direct_cooldown_expiry(t0 + Duration::from_secs(15)),
            Some(t0 + Duration::from_secs(16))
        );
        assert_eq!(
            st.earliest_direct_cooldown_expiry(t0 + Duration::from_secs(16)),
            None
        );
    }

    #[test]
    fn relay_to_direct_upgrade_blocks_slower_and_snat_loop_paths() {
        let lan: SocketAddr = "192.168.10.102:60922".parse().unwrap();
        let wan: SocketAddr = "203.0.113.44:32940".parse().unwrap();
        let overseas: SocketAddr = "198.51.100.18:16881".parse().unwrap();

        // Real fast LAN direct (2ms) and close WAN direct (35ms) upgrade over 20ms domestic relay.
        assert!(should_upgrade_relay_to_direct(lan, 2, 20));
        assert!(should_upgrade_relay_to_direct(wan, 35, 20));

        // Cross-Pacific SNAT loop (340ms) MUST NOT downgrade a 20ms domestic relay!
        assert!(!should_upgrade_relay_to_direct(lan, 340, 20));
        assert!(!should_upgrade_relay_to_direct(wan, 340, 20));

        // Even against a slow 350ms US relay, a private LAN IP replying at >=220ms that does not
        // beat the relay by >=30ms is an SNAT/overlay loop and must not be promoted.
        assert!(!should_upgrade_relay_to_direct(lan, 340, 350));
        assert!(!should_upgrade_relay_to_direct(lan, 339, 348));

        // Overseas direct server (163ms) still upgrades over overseas relay (170ms or 340ms).
        assert!(should_upgrade_relay_to_direct(overseas, 163, 170));
        assert!(should_upgrade_relay_to_direct(overseas, 163, 340));

        // Unknown relay RTT (0): fast LAN (<80ms) and fast WAN (<150ms) upgrade immediately,
        // while high-RTT WAN (>=150ms) and slow RFC1918 LAN (>=80ms) defer until relay_rtt_ms > 0.
        assert!(should_upgrade_relay_to_direct(lan, 15, 0));
        assert!(should_upgrade_relay_to_direct(lan, 79, 0));
        assert!(!should_upgrade_relay_to_direct(lan, 80, 0));
        assert!(!should_upgrade_relay_to_direct(lan, 340, 0));
        assert!(should_upgrade_relay_to_direct(wan, 149, 0));
        assert!(!should_upgrade_relay_to_direct(wan, 150, 0));
        assert!(!should_upgrade_relay_to_direct(overseas, 220, 0));
    }

    #[test]
    fn has_ready_direct_candidate_allows_alternate_candidate_during_cooldown() {
        let t0 = Instant::now();
        let wlan: SocketAddr = "192.168.31.5:39039".parse().unwrap();
        let eth: SocketAddr = "192.168.31.6:39039".parse().unwrap();
        let mut st = make_test_path_state(wlan, PeerPathKind::Relay, t0);
        st.active_addr = st.relay_addr.unwrap();
        st.direct_candidates = vec![wlan, eth];

        assert!(st.has_ready_direct_candidate(t0));
        let _ = st.record_direct_failure(wlan, t0);
        // `eth` is NOT in cooldown -> must remain ready immediately instead of waiting 15s for `wlan`!
        assert!(st.has_ready_direct_candidate(t0 + Duration::from_secs(1)));
        let _ = st.record_direct_failure(eth, t0 + Duration::from_secs(1));
        // Both candidates in cooldown -> no ready candidate until earliest expires.
        assert!(!st.has_ready_direct_candidate(t0 + Duration::from_secs(2)));
        assert!(st.has_ready_direct_candidate(t0 + Duration::from_secs(15)));
    }

    #[test]
    fn spoofed_handshake_resp_does_not_destroy_initiator_state() {
        let server = NodeKeypair::generate();
        let alice = NodeKeypair::generate();
        let bob = NodeKeypair::generate();
        let now = unix_now_secs();
        let sid = 0xdead_beef_cafe_1234;
        let ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: "personal.test".into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_1".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Control]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed = SignedTicket::sign(&ticket, &server).unwrap();

        for legacy in [false, true] {
            let (init_state, init_pkt) = NonDestructiveInitiatorHandshake::start(
                sid,
                &alice,
                bob.ed25519_public(),
                bob.x25519_public(),
                &signed,
                false,
                legacy,
            )
            .unwrap();

            // Craft spoofed HandshakeResp packets (truncated + random payload with valid header).
            let hdr = OuterHeader {
                pkt_type: PktType::HandshakeResp,
                session_id: sid,
                counter: 0,
            };
            let mut spoofed = hdr.encode().to_vec();
            spoofed.extend_from_slice(&[0x42u8; 96]);
            assert!(init_state.try_finish(&spoofed).is_err());
            assert!(init_state.try_finish(&hdr.encode()).is_err());

            // Real responder accepts the original HandshakeInit and initiator still succeeds!
            let pending = PendingResponderHandshake::receive(&init_pkt, &bob).unwrap();
            let (bob_cipher, resp_pkt) = pending.accept(&bob, false).unwrap();
            let (alice_cipher, resp) = init_state.try_finish(&resp_pkt).unwrap();
            assert_eq!(resp.ed25519_pub, bob.ed25519_public());

            let wire = alice_cipher.seal_data(Channel::Control, b"ok").unwrap();
            let (_, plain) = bob_cipher.open(&wire).unwrap();
            assert_eq!(&plain[1..], b"ok");
        }
    }

    #[tokio::test]
    async fn close_delivers_close_frame_and_cleans_up_endpoint_maps_and_cancelled_connect() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain = "personal.p2p.cleanup.test";
        let now = unix_now_secs();
        let session_id = 0x1122_3344_5566_7788;

        let alice_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            alice.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();
        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let cap_ticket = CapabilityTicket {
            tid: CapabilityTicket::new_tid(),
            domain_id: domain.into(),
            iss_ts: now,
            exp_ts: now + 60,
            src_node_id: alice.node_id(),
            src_pubkey: alice.ed25519_public(),
            actor_id: Some("acc_me".into()),
            key_id: Some("key_1".into()),
            dst_node_id: bob.node_id(),
            target_asset_id: None,
            caps: CapabilitySet::from_iter([Capability::Observe]),
            allowed_targets: vec![],
            allowed_actions: None,
            confirm_required: false,
            relay_max_bps: 0,
        };
        let signed_ticket = SignedTicket::sign(&cap_ticket, &server_kp).unwrap();

        // 1. Establish session via PeerLinkEndpoint::connect.
        let alice_link = alice_ep
            .connect(ConnectConfig {
                session_id,
                local_keys: alice.clone(),
                remote_node_id: bob.node_id(),
                remote_ed25519_pub: bob.ed25519_public(),
                remote_x25519_pub: bob.x25519_public(),
                direct_candidates: vec![bob_ep.local_addr()],
                relay_addr: None,
                signed_ticket: signed_ticket.clone(),
                signed_relay_ticket: None,
                is_ai_automation: false,
                idle_timeout: Some(Duration::from_secs(30)),
            })
            .await
            .unwrap();
        let accepted = tokio::time::timeout(Duration::from_secs(2), bob_ep.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(alice_ep.session_senders.lock().await.contains_key(&session_id));
        assert!(bob_ep.session_senders.lock().await.contains_key(&session_id));
        assert!(bob_ep.active_links.lock().await.contains_key(&session_id));

        // 2. Alice calls close(): must transmit PktType::Close so Bob closes promptly AND
        //    both endpoints remove session_id from session_senders & active_links!
        alice_link.close().await;
        assert!(!alice_ep.session_senders.lock().await.contains_key(&session_id));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !accepted.link.is_closed()
                || bob_ep.active_links.lock().await.contains_key(&session_id)
                || bob_ep.session_senders.lock().await.contains_key(&session_id)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("remote peer must receive PktType::Close and clean active_links + session_senders");

        // 3. Cancelling PeerLinkEndpoint::connect future must remove pending session_id via drop guard!
        let dead_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead_sock.local_addr().unwrap();
        drop(dead_sock);
        let cancel_sid = 0x9999_8888_7777_6666;
        let timed = tokio::time::timeout(
            Duration::from_millis(60),
            alice_ep.connect(ConnectConfig {
                session_id: cancel_sid,
                local_keys: alice.clone(),
                remote_node_id: bob.node_id(),
                remote_ed25519_pub: bob.ed25519_public(),
                remote_x25519_pub: bob.x25519_public(),
                direct_candidates: vec![dead_addr],
                relay_addr: None,
                signed_ticket,
                signed_relay_ticket: None,
                is_ai_automation: false,
                idle_timeout: None,
            }),
        )
        .await;
        assert!(timed.is_err());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !alice_ep.session_senders.lock().await.contains_key(&cancel_sid),
            "cancelled connect must not leak session_senders entry"
        );

        alice_ep.shutdown();
        bob_ep.shutdown();
    }

    #[tokio::test]
    async fn peer_link_network_changed_rebinds_relay_and_recovers_after_roam() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain_id = "test.relay.roam";

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain_id,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();
        let real_relay_addr = relay.local_addr();

        // Simulate a NAT router in front of Alice that rotates Alice's mapped UDP source port.
        let nat_front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let nat_front_addr = nat_front.local_addr().unwrap();
        let nat_up_1 = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let nat_up_2 = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let use_roamed = Arc::new(AtomicBool::new(false));
        let rebind_seen_after_roam = Arc::new(AtomicBool::new(false));
        let alice_front_peer: Arc<std::sync::Mutex<Option<SocketAddr>>> =
            Arc::new(std::sync::Mutex::new(None));

        let t_front = {
            let nat_front = nat_front.clone();
            let nat_up_1 = nat_up_1.clone();
            let nat_up_2 = nat_up_2.clone();
            let use_roamed = use_roamed.clone();
            let rebind_seen = rebind_seen_after_roam.clone();
            let alice_front_peer = alice_front_peer.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                while let Ok((n, from)) = nat_front.recv_from(&mut buf).await {
                    *alice_front_peer.lock().unwrap() = Some(from);
                    if use_roamed.load(Ordering::Acquire) {
                        let is_rebind = matches!(
                            OuterHeader::decode(&buf[..n]),
                            Ok(OuterHeader {
                                pkt_type: PktType::RelayBind,
                                ..
                            })
                        );
                        let _ = nat_up_2.send_to(&buf[..n], real_relay_addr).await;
                        if is_rebind {
                            rebind_seen.store(true, Ordering::Release);
                        }
                    } else {
                        let _ = nat_up_1.send_to(&buf[..n], real_relay_addr).await;
                    }
                }
            })
        };
        let t_up1 = {
            let nat_front = nat_front.clone();
            let nat_up_1 = nat_up_1.clone();
            let alice_front_peer = alice_front_peer.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                while let Ok((n, _)) = nat_up_1.recv_from(&mut buf).await {
                    let dst = *alice_front_peer.lock().unwrap();
                    if let Some(dst) = dst {
                        let _ = nat_front.send_to(&buf[..n], dst).await;
                    }
                }
            })
        };
        let t_up2 = {
            let nat_front = nat_front.clone();
            let nat_up_2 = nat_up_2.clone();
            let alice_front_peer = alice_front_peer.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                while let Ok((n, _)) = nat_up_2.recv_from(&mut buf).await {
                    let dst = *alice_front_peer.lock().unwrap();
                    if let Some(dst) = dst {
                        let _ = nat_front.send_to(&buf[..n], dst).await;
                    }
                }
            })
        };

        let alice_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            alice.clone(),
            domain_id,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();
        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain_id,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let now = unix_now_secs();
        let session_id = 0x5555_1234_ABCD_0001;
        let signed_ticket = SignedTicket::sign(
            &CapabilityTicket {
                tid: CapabilityTicket::new_tid(),
                domain_id: domain_id.into(),
                iss_ts: now,
                exp_ts: now + 300,
                src_node_id: alice.node_id(),
                src_pubkey: alice.ed25519_public(),
                actor_id: Some("acc_test".into()),
                key_id: Some("key_test".into()),
                dst_node_id: bob.node_id(),
                target_asset_id: None,
                caps: CapabilitySet::from_iter([Capability::Tun, Capability::Observe]),
                allowed_targets: vec![],
                allowed_actions: None,
                confirm_required: false,
                relay_max_bps: 0,
            },
            &server_kp,
        )
        .unwrap();
        let signed_relay_ticket = SignedRelayTicket::sign(
            &RelayTicket {
                tid: RelayTicket::new_tid(),
                domain_id: domain_id.into(),
                session_id,
                src_node_id: alice.node_id(),
                dst_node_id: bob.node_id(),
                iss_ts: now,
                exp_ts: now + 300,
                max_bps: 0,
            },
            &server_kp,
        )
        .unwrap();

        bob_ep
            .prepare_incoming(
                session_id,
                Some(real_relay_addr),
                Some(&signed_relay_ticket),
                vec![],
            )
            .await
            .unwrap();
        let alice_link = alice_ep
            .connect(ConnectConfig {
                session_id,
                local_keys: alice.clone(),
                remote_node_id: bob.node_id(),
                remote_ed25519_pub: bob.ed25519_public(),
                remote_x25519_pub: bob.x25519_public(),
                direct_candidates: vec![],
                relay_addr: Some(nat_front_addr),
                signed_ticket,
                signed_relay_ticket: Some(signed_relay_ticket),
                is_ai_automation: false,
                idle_timeout: Some(Duration::from_secs(30)),
            })
            .await
            .unwrap();
        let bob_accepted = tokio::time::timeout(Duration::from_secs(2), bob_ep.accept())
            .await
            .unwrap()
            .unwrap();

        alice_link.send_ext_datagram(b"before-roam").await.unwrap();
        let d1 = tokio::time::timeout(Duration::from_secs(2), bob_accepted.link.recv_ext_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(d1, b"before-roam");

        // Switch Alice's NAT mapping to nat_up_2 and notify network change.
        use_roamed.store(true, Ordering::Release);
        alice_link.on_network_changed();

        tokio::time::timeout(Duration::from_secs(2), async {
            while !rebind_seen_after_roam.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("on_network_changed must trigger immediate RelayBind");

        alice_link.send_ext_datagram(b"after-roam").await.unwrap();
        let d2 = tokio::time::timeout(Duration::from_secs(2), bob_accepted.link.recv_ext_datagram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(d2, b"after-roam");

        t_front.abort();
        t_up1.abort();
        t_up2.abort();
        alice_ep.shutdown();
        bob_ep.shutdown();
        relay.shutdown();
    }

    #[tokio::test]
    async fn peer_link_unresponsive_relay_closes_on_dead_timeout() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain_id = "test.relay.dead";

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain_id,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();
        let relay_addr = relay.local_addr();

        let alice_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            alice.clone(),
            domain_id,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();
        let bob_ep = PeerLinkEndpoint::bind(
            "127.0.0.1:0".parse().unwrap(),
            bob.clone(),
            domain_id,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let now = unix_now_secs();
        let session_id = 0x5555_DEAD_BEEF_0002;
        let signed_ticket = SignedTicket::sign(
            &CapabilityTicket {
                tid: CapabilityTicket::new_tid(),
                domain_id: domain_id.into(),
                iss_ts: now,
                exp_ts: now + 300,
                src_node_id: alice.node_id(),
                src_pubkey: alice.ed25519_public(),
                actor_id: Some("acc_test".into()),
                key_id: Some("key_test".into()),
                dst_node_id: bob.node_id(),
                target_asset_id: None,
                caps: CapabilitySet::from_iter([Capability::Tun]),
                allowed_targets: vec![],
                allowed_actions: None,
                confirm_required: false,
                relay_max_bps: 0,
            },
            &server_kp,
        )
        .unwrap();
        let signed_relay_ticket = SignedRelayTicket::sign(
            &RelayTicket {
                tid: RelayTicket::new_tid(),
                domain_id: domain_id.into(),
                session_id,
                src_node_id: alice.node_id(),
                dst_node_id: bob.node_id(),
                iss_ts: now,
                exp_ts: now + 300,
                max_bps: 0,
            },
            &server_kp,
        )
        .unwrap();

        bob_ep
            .prepare_incoming(
                session_id,
                Some(relay_addr),
                Some(&signed_relay_ticket),
                vec![],
            )
            .await
            .unwrap();
        let alice_link = alice_ep
            .connect(ConnectConfig {
                session_id,
                local_keys: alice.clone(),
                remote_node_id: bob.node_id(),
                remote_ed25519_pub: bob.ed25519_public(),
                remote_x25519_pub: bob.x25519_public(),
                direct_candidates: vec![],
                relay_addr: Some(relay_addr),
                signed_ticket,
                signed_relay_ticket: Some(signed_relay_ticket),
                is_ai_automation: false,
                idle_timeout: Some(Duration::from_secs(2)),
            })
            .await
            .unwrap();
        let _bob_accepted = tokio::time::timeout(Duration::from_secs(2), bob_ep.accept())
            .await
            .unwrap()
            .unwrap();

        // Blackhole Relay silently (without sending PktType::Close).
        relay.shutdown();

        tokio::time::timeout(Duration::from_secs(4), async {
            while !alice_link.is_closed() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("unresponsive Relay PeerLink must close promptly on dead_timeout");

        alice_ep.shutdown();
        bob_ep.shutdown();
    }

    #[test]
    fn extra_overlay_cidrs_and_benchmarking_range_are_excluded() {
        // Clash/Mihomo/sing-box TUN benchmarking range (198.18.0.0/15) is always excluded.
        assert!(is_overlay_virtual_addr("198.18.0.1:40000".parse().unwrap()));
        assert!(is_overlay_virtual_addr("198.19.255.254:40000".parse().unwrap()));
        // IPv4-mapped IPv6 of an overlay address is also excluded.
        assert!(is_overlay_virtual_ip("::ffff:198.18.0.1".parse().unwrap()));
        assert!(is_overlay_virtual_ip("::ffff:10.123.45.4".parse().unwrap()));

        // Dynamic co-resident overlay CIDRs (EasyTier, Docker, Hyper-V).
        let prev = extra_overlay_cidrs();
        set_extra_overlay_cidrs(vec![
            (Ipv4Addr::new(10, 126, 126, 110), 24),
            (Ipv4Addr::new(172, 17, 0, 1), 16),
            // Loopback and /0 must be safely ignored.
            (Ipv4Addr::new(127, 0, 0, 1), 8),
            (Ipv4Addr::new(0, 0, 0, 0), 0),
        ]);
        assert!(is_overlay_virtual_addr("10.126.126.42:50000".parse().unwrap()));
        assert!(is_overlay_virtual_addr("172.17.0.5:50000".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("192.168.31.110:45494".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("183.23.180.133:5654".parse().unwrap()));
        assert!(!is_overlay_virtual_addr("127.0.0.1:16881".parse().unwrap()));
        set_extra_overlay_cidrs(prev);
    }

    #[test]
    fn merge_synced_candidates_prioritizes_fresh_endpoints_and_clears_stale_cooldowns() {
        let t0 = Instant::now();
        let relay: SocketAddr = "203.0.113.10:16881".parse().unwrap();
        let mut st = make_test_path_state(relay, PeerPathKind::Relay, t0);
        // Fill direct_candidates to capacity (16) with stale dead ports from earlier hours.
        st.direct_candidates = (0..16)
            .map(|i| SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)), 40000 + i))
            .collect();
        let reused_addr = st.direct_candidates[0];
        let _ = st.record_direct_failure(reused_addr, t0);
        assert!(st.is_direct_in_cooldown(reused_addr, t0 + Duration::from_secs(6)));

        let brand_new_a: SocketAddr = "183.23.180.133:5654".parse().unwrap();
        let brand_new_b: SocketAddr = "183.23.228.107:5654".parse().unwrap();
        let overlay_bad: SocketAddr = "198.18.0.1:5654".parse().unwrap();
        let sdwan_excluded = [(Ipv4Addr::new(192, 168, 31, 0), 24)];
        let sdwan_lan: SocketAddr = "192.168.31.110:49351".parse().unwrap();
        let (had_new, ready) = st.merge_synced_candidates(
            &[overlay_bad, sdwan_lan, brand_new_a, brand_new_b, reused_addr, relay],
            &sdwan_excluded,
            t0 + Duration::from_secs(6),
        );

        assert!(had_new);
        assert_eq!(st.direct_candidates.len(), 16);
        // Fresh endpoints jump to the front and never get crowded out by 16 stale entries.
        assert_eq!(st.direct_candidates[0], brand_new_a);
        assert_eq!(st.direct_candidates[1], brand_new_b);
        assert!(!st.direct_candidates.contains(&overlay_bad));
        assert!(!st.direct_candidates.contains(&sdwan_lan));
        assert!(!st.direct_candidates.contains(&relay));
        // Brand-new endpoints and refreshed >5s-old failed endpoint are ready to probe immediately.
        assert!(ready.contains(&brand_new_a));
        assert!(ready.contains(&brand_new_b));
        assert!(ready.contains(&reused_addr));
    }

    #[tokio::test]
    async fn in_band_control_refreshes_candidates_and_upgrades_relay_to_direct() {
        let server_kp = NodeKeypair::generate();
        let alice = Arc::new(NodeKeypair::generate());
        let bob = Arc::new(NodeKeypair::generate());
        let domain_id = "test.inband.sync";

        // Discover a real non-loopback, non-overlay physical local IPv4 if present; otherwise skip gracefully.
        let non_loopback_ip = ["106.12.251.52:3478", "223.5.5.5:53", "192.168.1.1:80"]
            .into_iter()
            .find_map(|probe| {
                let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
                s.connect(probe).ok()?;
                match s.local_addr().ok()? {
                    SocketAddr::V4(v4)
                        if !v4.ip().is_loopback()
                            && !v4.ip().is_unspecified()
                            && !is_overlay_virtual_ip(IpAddr::V4(*v4.ip())) =>
                    {
                        Some(*v4.ip())
                    }
                    _ => None,
                }
            });
        let Some(local_ip) = non_loopback_ip else {
            return;
        };

        let relay = RelayServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            domain_id,
            server_kp.ed25519_public(),
        )
        .await
        .unwrap();
        let relay_addr = relay.local_addr();

        let alice_ep = PeerLinkEndpoint::bind(
            "0.0.0.0:0".parse().unwrap(),
            alice.clone(),
            domain_id,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();
        let bob_ep = PeerLinkEndpoint::bind(
            "0.0.0.0:0".parse().unwrap(),
            bob.clone(),
            domain_id,
            server_kp.ed25519_public(),
            LocalSovereigntyPolicy::unattended_server(),
        )
        .await
        .unwrap();

        let now = unix_now_secs();
        let session_id = 0x5555_CAFE_BABE_0009;
        let signed_ticket = SignedTicket::sign(
            &CapabilityTicket {
                tid: CapabilityTicket::new_tid(),
                domain_id: domain_id.into(),
                iss_ts: now,
                exp_ts: now + 300,
                src_node_id: alice.node_id(),
                src_pubkey: alice.ed25519_public(),
                actor_id: Some("acc_sync".into()),
                key_id: Some("key_sync".into()),
                dst_node_id: bob.node_id(),
                target_asset_id: None,
                caps: CapabilitySet::from_iter([Capability::Tun]),
                allowed_targets: vec![],
                allowed_actions: None,
                confirm_required: false,
                relay_max_bps: 0,
            },
            &server_kp,
        )
        .unwrap();
        let signed_relay_ticket = SignedRelayTicket::sign(
            &RelayTicket {
                tid: RelayTicket::new_tid(),
                domain_id: domain_id.into(),
                session_id,
                src_node_id: alice.node_id(),
                dst_node_id: bob.node_id(),
                iss_ts: now,
                exp_ts: now + 300,
                max_bps: 0,
            },
            &server_kp,
        )
        .unwrap();

        // Start BOTH peers on Relay with ZERO initial direct_candidates!
        bob_ep
            .prepare_incoming(session_id, Some(relay_addr), Some(&signed_relay_ticket), vec![])
            .await
            .unwrap();
        let alice_link = alice_ep
            .connect(ConnectConfig {
                session_id,
                local_keys: alice.clone(),
                remote_node_id: bob.node_id(),
                remote_ed25519_pub: bob.ed25519_public(),
                remote_x25519_pub: bob.x25519_public(),
                direct_candidates: vec![],
                relay_addr: Some(relay_addr),
                signed_ticket,
                signed_relay_ticket: Some(signed_relay_ticket),
                is_ai_automation: false,
                idle_timeout: Some(Duration::from_secs(30)),
            })
            .await
            .unwrap();
        let bob_accepted = tokio::time::timeout(Duration::from_secs(2), bob_ep.accept())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(alice_link.path_snapshot().kind, PeerPathKind::Relay);

        // Now dynamically discover fresh local endpoints on BOTH endpoints (simulating STUN refresh)
        // WITHOUT reconnecting the PeerLink -> Channel::Control sync must upgrade Relay -> Direct!
        let alice_direct = SocketAddr::new(IpAddr::V4(local_ip), alice_ep.local_addr().port());
        let bob_direct = SocketAddr::new(IpAddr::V4(local_ip), bob_ep.local_addr().port());
        alice_ep.set_local_candidates(vec![alice_direct]);
        bob_ep.set_local_candidates(vec![bob_direct]);

        let snap = alice_link.wait_for_direct(Duration::from_secs(3)).await;
        assert_eq!(
            snap.kind,
            PeerPathKind::Direct,
            "expected in-band Channel::Control candidate sync to upgrade Relay -> Direct, got {snap:?}"
        );

        let bob_snap = bob_accepted.link.wait_for_direct(Duration::from_secs(2)).await;
        assert_eq!(bob_snap.kind, PeerPathKind::Direct);

        alice_link.close().await;
        alice_ep.shutdown();
        bob_ep.shutdown();
        relay.shutdown();
    }
}

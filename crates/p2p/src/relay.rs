//! Zero-knowledge stateless UDP Relay server with built-in RFC 5389 STUN responder.
//!
//! Relays verify `SignedRelayTicket` offline using `server_root_pubkey` and forward opaque
//! `0xA2` ciphertext packets between the two peers bound to `session_id` without ever decrypting.

use crate::stun;
use crate::wire::{HEADER_LEN, OuterHeader, P2pError, PktType};
use astmora_identity::{Ed25519PublicKey, SignedRelayTicket};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, trace, warn};

const RELAY_BIND_ACK_COUNTER: u64 = 1;
const IDLE_SESSION_TIMEOUT: Duration = Duration::from_secs(180);

struct RelaySlot {
    peers: [Option<SocketAddr>; 2],
    peer_last_seen: [Instant; 2],
    exp_ts: i64,
    last_active: Instant,
    max_bps: u64,
    window_start: Instant,
    window_bytes: u64,
}

impl RelaySlot {
    fn register_peer(&mut self, addr: SocketAddr, now: Instant) {
        if self.peers[0] == Some(addr) {
            self.peer_last_seen[0] = now;
            return;
        }
        if self.peers[1] == Some(addr) {
            self.peer_last_seen[1] = now;
            return;
        }
        if self.peers[0].is_none() {
            self.peers[0] = Some(addr);
            self.peer_last_seen[0] = now;
        } else if self.peers[1].is_none() {
            self.peers[1] = Some(addr);
            self.peer_last_seen[1] = now;
        } else {
            // Peer roamed to a new NAT mapping; evict the older/staler slot rather than clobbering
            // whichever slot happened to be populated second.
            let victim = if self.peer_last_seen[0] <= self.peer_last_seen[1] {
                0
            } else {
                1
            };
            self.peers[victim] = Some(addr);
            self.peer_last_seen[victim] = now;
        }
    }

    fn other_peer(&mut self, from: SocketAddr, now: Instant) -> Option<SocketAddr> {
        if self.peers[0] == Some(from) {
            self.peer_last_seen[0] = now;
            self.peers[1]
        } else if self.peers[1] == Some(from) {
            self.peer_last_seen[1] = now;
            self.peers[0]
        } else {
            None
        }
    }

    fn allow_bytes(&mut self, len: usize, now: Instant) -> bool {
        if self.max_bps == 0 {
            return true;
        }
        if now.duration_since(self.window_start) >= Duration::from_secs(1) {
            self.window_start = now;
            self.window_bytes = 0;
        }
        let max_bytes_per_sec = (self.max_bps / 8).max(4096);
        if self.window_bytes + (len as u64) > max_bytes_per_sec {
            return false;
        }
        self.window_bytes += len as u64;
        true
    }
}

/// Builds a `RelayBind` UDP packet to register this socket on a stateless `RelayServer`.
pub fn encode_relay_bind(
    session_id: u64,
    ticket: &SignedRelayTicket,
) -> Result<Vec<u8>, P2pError> {
    let hdr = OuterHeader {
        pkt_type: PktType::RelayBind,
        session_id,
        counter: 0,
    };
    let mut cbor = Vec::new();
    ciborium::into_writer(ticket, &mut cbor).map_err(|e| P2pError::Codec(e.to_string()))?;
    let mut pkt = Vec::with_capacity(HEADER_LEN + cbor.len());
    pkt.extend_from_slice(&hdr.encode());
    pkt.extend_from_slice(&cbor);
    Ok(pkt)
}

pub fn is_relay_bind_ack(packet: &[u8], expected_session_id: u64) -> bool {
    matches!(
        OuterHeader::decode(packet),
        Ok(OuterHeader {
            pkt_type: PktType::RelayBind,
            session_id,
            counter,
        }) if session_id == expected_session_id && counter == RELAY_BIND_ACK_COUNTER
    )
}

pub struct RelayServer {
    local_addr: SocketAddr,
    task: JoinHandle<()>,
}

impl RelayServer {
    pub async fn bind(
        bind_addr: SocketAddr,
        domain_id: impl Into<String>,
        server_root_pubkey: Ed25519PublicKey,
    ) -> Result<Self, P2pError> {
        let socket = Arc::new(crate::link::bind_high_throughput_udp(bind_addr)?);
        let local_addr = socket.local_addr()?;
        let domain_id = domain_id.into();
        let slots: Arc<Mutex<HashMap<u64, RelaySlot>>> = Arc::new(Mutex::new(HashMap::new()));

        let task = tokio::spawn(run_relay_loop(
            socket,
            domain_id,
            server_root_pubkey,
            slots,
        ));

        Ok(Self { local_addr, task })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

async fn run_relay_loop(
    socket: Arc<UdpSocket>,
    domain_id: String,
    server_root_pubkey: Ed25519PublicKey,
    slots: Arc<Mutex<HashMap<u64, RelaySlot>>>,
) {
    let mut buf = vec![0u8; 65_535];
    let mut last_reap = Instant::now();

    loop {
        let Ok((n, from)) = socket.recv_from(&mut buf).await else {
            continue;
        };
        let pkt = &buf[..n];

        // 1. Built-in RFC 5389 STUN responder on the same UDP port.
        if stun::is_stun_message(pkt) {
            if let Some(tx_id) = stun::parse_binding_request(pkt) {
                let resp = stun::binding_success_response(tx_id, from);
                let _ = socket.send_to(&resp, from).await;
            }
            continue;
        }

        let Ok(hdr) = OuterHeader::decode(pkt) else {
            continue;
        };
        let now_instant = Instant::now();
        let now_ts = unix_now_secs();

        // Periodic idle & expired slot cleanup.
        if now_instant.duration_since(last_reap) >= Duration::from_secs(10) {
            last_reap = now_instant;
            let mut map = slots.lock().await;
            map.retain(|_, s| {
                s.exp_ts >= now_ts && now_instant.duration_since(s.last_active) <= IDLE_SESSION_TIMEOUT
            });
        }

        if hdr.pkt_type == PktType::RelayBind && hdr.counter == 0 {
            let payload = &pkt[HEADER_LEN..];
            let signed: SignedRelayTicket = match ciborium::from_reader(payload) {
                Ok(t) => t,
                Err(e) => {
                    debug!(%from, "malformed RelayBind ticket: {e}");
                    continue;
                }
            };
            match signed.verify_offline(&server_root_pubkey, &domain_id, hdr.session_id, now_ts) {
                Ok(rt) => {
                    let mut map = slots.lock().await;
                    let slot = map.entry(hdr.session_id).or_insert_with(|| RelaySlot {
                        peers: [None, None],
                        peer_last_seen: [now_instant, now_instant],
                        exp_ts: rt.exp_ts,
                        last_active: now_instant,
                        max_bps: rt.max_bps,
                        window_start: now_instant,
                        window_bytes: 0,
                    });
                    slot.exp_ts = slot.exp_ts.max(rt.exp_ts);
                    slot.last_active = now_instant;
                    slot.register_peer(from, now_instant);
                    drop(map);

                    let ack = OuterHeader {
                        pkt_type: PktType::RelayBind,
                        session_id: hdr.session_id,
                        counter: RELAY_BIND_ACK_COUNTER,
                    }
                    .encode();
                    let _ = socket.send_to(&ack, from).await;
                    trace!(session_id = hdr.session_id, %from, "relay bound peer");
                }
                Err(e) => {
                    warn!(%from, session_id = hdr.session_id, "rejected RelayBind: {e}");
                }
            }
            continue;
        }

        // Zero-knowledge opaque ciphertext forwarding.
        let forward_to = {
            let mut map = slots.lock().await;
            if let Some(slot) = map.get_mut(&hdr.session_id) {
                if slot.exp_ts < now_ts {
                    map.remove(&hdr.session_id);
                    None
                } else {
                    slot.last_active = now_instant;
                    if slot.allow_bytes(n, now_instant) {
                        slot.other_peer(from, now_instant)
                    } else {
                        None
                    }
                }
            } else {
                None
            }
        };

        if let Some(target) = forward_to {
            let _ = socket.send_to(pkt, target).await;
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

    #[test]
    fn relay_slot_roaming_evicts_staler_peer_without_dropping_active_peer() {
        let peer_a: SocketAddr = "1.1.1.1:1000".parse().unwrap();
        let peer_a_roamed: SocketAddr = "1.1.1.2:2000".parse().unwrap();
        let peer_b: SocketAddr = "2.2.2.2:1000".parse().unwrap();
        let peer_b_roamed: SocketAddr = "2.2.2.3:3000".parse().unwrap();

        let t0 = Instant::now();
        let mut slot = RelaySlot {
            peers: [None, None],
            peer_last_seen: [t0, t0],
            exp_ts: i64::MAX,
            last_active: t0,
            max_bps: 0,
            window_start: t0,
            window_bytes: 0,
        };
        slot.register_peer(peer_a, t0);
        slot.register_peer(peer_b, t0);

        // Scenario 1: peer_b remains active at t1 while peer_a goes quiet and roams.
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(slot.other_peer(peer_b, t1), Some(peer_a));
        let t2 = t0 + Duration::from_secs(6);
        slot.register_peer(peer_a_roamed, t2);
        assert_eq!(slot.peers[0], Some(peer_a_roamed));
        assert_eq!(slot.peers[1], Some(peer_b));
        assert_eq!(slot.other_peer(peer_a_roamed, t2), Some(peer_b));
        assert_eq!(slot.other_peer(peer_b, t2), Some(peer_a_roamed));

        // Scenario 2: peer_a_roamed remains active at t3 while peer_b goes quiet and roams.
        let t3 = t0 + Duration::from_secs(10);
        assert_eq!(slot.other_peer(peer_a_roamed, t3), Some(peer_b));
        let t4 = t0 + Duration::from_secs(11);
        slot.register_peer(peer_b_roamed, t4);
        assert_eq!(slot.peers[0], Some(peer_a_roamed));
        assert_eq!(slot.peers[1], Some(peer_b_roamed));
        assert_eq!(slot.other_peer(peer_b_roamed, t4), Some(peer_a_roamed));
    }
}

//! A send-only handle to the existing UDP socket. Receiving never holds its lock.

use crate::{LossInjector, TransportCounters};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone)]
pub struct UdpSender {
    sock: Arc<UdpSocket>,
    state: Arc<Mutex<State>>,
}

struct State {
    peer: Option<SocketAddr>,
    loss: LossInjector,
    counters: TransportCounters,
}

impl UdpSender {
    pub(crate) fn new(sock: Arc<UdpSocket>, peer: Option<SocketAddr>, seed: u64) -> Self {
        Self {
            sock,
            state: Arc::new(Mutex::new(State {
                peer,
                loss: LossInjector::new(0, seed),
                counters: TransportCounters::default(),
            })),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn send_packet(&self, packet: &[u8]) -> io::Result<()> {
        let mut state = self.state();
        state.counters.send_attempt_packets += 1;
        state.counters.send_attempt_bytes += packet.len() as u64;
        if state.loss.drop() {
            state.counters.send_injected_packets += 1;
            state.counters.send_injected_bytes += packet.len() as u64;
            return Ok(());
        }
        let Some(peer) = state.peer else {
            state.counters.send_error_packets += 1;
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "UDP peer missing",
            ));
        };
        self.submit(&mut state, packet, peer)
    }

    pub(crate) fn send_packet_to(&self, packet: &[u8], to: SocketAddr) -> io::Result<()> {
        let mut state = self.state();
        state.counters.send_attempt_packets += 1;
        state.counters.send_attempt_bytes += packet.len() as u64;
        self.submit(&mut state, packet, to)
    }

    fn submit(&self, state: &mut State, packet: &[u8], to: SocketAddr) -> io::Result<()> {
        match self.sock.send_to(packet, to) {
            Ok(n) if n == packet.len() => {
                state.counters.send_submitted_packets += 1;
                state.counters.send_submitted_bytes += n as u64;
                Ok(())
            }
            result => {
                state.counters.send_error_packets += 1;
                result.and_then(|_| Err(io::Error::new(io::ErrorKind::WriteZero, "short UDP send")))
            }
        }
    }

    pub(crate) fn configure_loss(&self, per_mille: u32) {
        self.state().loss.rate_per_mille = per_mille;
    }

    pub(crate) fn reset_counters(&self) {
        self.state().counters = TransportCounters::default();
    }

    pub(crate) fn counters(&self) -> TransportCounters {
        self.state().counters
    }

    pub(crate) fn learn_peer(&self, peer: SocketAddr) {
        self.state().peer = Some(peer);
    }

    pub(crate) fn peer(&self) -> Option<SocketAddr> {
        self.state().peer
    }
}

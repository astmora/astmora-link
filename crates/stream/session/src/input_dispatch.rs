//! Event-driven input dispatch independent of video receive/decode progress.

use crate::{Transport, UdpSender};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wire::input::{InputEvent, ReliableInput};
use wire::{input, Kind, Sealer};

/// All outgoing packet kinds share one sealer and socket. The send lock covers
/// sealing and UDP submission only; no receive/decode operation holds it.
#[derive(Clone)]
pub struct PacketSender(Arc<Mutex<PacketState>>);

struct PacketState {
    transport: UdpSender,
    sealer: Sealer,
    packet: Vec<u8>,
}

impl PacketSender {
    pub fn new(transport: UdpSender, sealer: Sealer) -> Self {
        Self(Arc::new(Mutex::new(PacketState {
            transport,
            sealer,
            packet: Vec::with_capacity(256),
        })))
    }

    pub fn send(&self, kind: Kind, body: &[u8]) -> io::Result<()> {
        self.submit(kind, body, None)
    }

    /// Discovery responses retain their destination without changing the peer.
    pub fn send_to(&self, kind: Kind, body: &[u8], to: std::net::SocketAddr) -> io::Result<()> {
        self.submit(kind, body, Some(to))
    }

    fn submit(&self, kind: Kind, body: &[u8], to: Option<std::net::SocketAddr>) -> io::Result<()> {
        let mut state = self
            .0
            .lock()
            .map_err(|_| io::Error::other("packet sender poisoned"))?;
        let PacketState {
            transport,
            sealer,
            packet,
        } = &mut *state;
        sealer.seal(kind, body, packet);
        match to {
            Some(to) => transport.send_packet_to(packet, to),
            None => transport.send_packet(packet),
        }
    }

    /// Recover the same nonce/sequence state after all session workers joined.
    pub fn into_sealer(self) -> io::Result<Sealer> {
        let state = Arc::try_unwrap(self.0)
            .map_err(|_| io::Error::other("packet sender still shared"))?
            .into_inner()
            .map_err(|_| io::Error::other("packet sender poisoned"))?;
        Ok(state.sealer)
    }
}

enum Command {
    Event(input::InputEvent),
    Ack(u64),
    Stop,
}

fn stopped() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "input dispatcher stopped")
}

/// Data slots are bounded independently from the coalesced control slots.
/// No queue lock is held during UDP submission or input application.
struct ReliableQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
    stats: Arc<Stats>,
}

#[derive(Default)]
struct QueueState {
    events: VecDeque<InputEvent>,
    reset: bool,
    stop: bool,
    stopping: bool,
    closed: bool,
    ack: Option<u64>,
    ack_through: u64,
}

impl ReliableQueue {
    fn new(stats: Arc<Stats>) -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            ready: Condvar::new(),
            stats,
        }
    }

    fn cancel_events(&self, state: &mut QueueState) {
        self.stats
            .queue_canceled
            .fetch_add(state.events.len() as u64, Ordering::Relaxed);
        self.stats.reset_canceled.fetch_add(
            state
                .events
                .iter()
                .filter(|event| event.is_transition())
                .count() as u64,
            Ordering::Relaxed,
        );
        state.events.clear();
    }

    fn send(&self, command: Command) -> io::Result<()> {
        let mut state = self.state.lock().map_err(|_| stopped())?;
        if state.closed {
            return Err(stopped());
        }
        match command {
            Command::Event(_) if state.stopping => return Err(stopped()),
            Command::Event(InputEvent::Reset) => {
                self.cancel_events(&mut state);
                state.reset = true;
            }
            Command::Event(event) => {
                if state.events.len() == INPUT_QUEUE_CAPACITY {
                    self.stats.queue_overflows.fetch_add(1, Ordering::Relaxed);
                    // Reject explicitly, but reserve a release even if the UI
                    // never submits another event. New input follows this Reset.
                    self.cancel_events(&mut state);
                    state.reset = true;
                    self.ready.notify_one();
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "input queue full; remote reset scheduled",
                    ));
                }
                state.events.push_back(event);
                self.stats
                    .queue_high_water
                    .fetch_max(state.events.len() as u64, Ordering::Relaxed);
            }
            Command::Ack(through) => {
                // Validate BEFORE coalescing so an invalid future ACK cannot
                // hide an earlier valid watermark. Published before UDP send.
                if through > self.stats.highest_sent.load(Ordering::Acquire) {
                    self.stats.invalid_acks.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                if through <= state.ack_through {
                    return Ok(());
                }
                state.ack_through = through;
                state.ack = Some(through);
            }
            Command::Stop => {
                if state.stopping {
                    return Ok(());
                }
                self.cancel_events(&mut state);
                state.stopping = true;
                state.stop = true;
                state.reset = false;
            }
        }
        self.ready.notify_one();
        Ok(())
    }
}

/// Dropping the worker receiver closes admission, including on worker panic.
struct ReliableReceiver(Arc<ReliableQueue>);

impl ReliableReceiver {
    fn recv(
        &self,
        edge_room: bool,
        timeout: Option<Duration>,
    ) -> Result<Command, mpsc::RecvTimeoutError> {
        let queue = &self.0;
        let mut state = queue
            .state
            .lock()
            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?;
        let deadline = timeout.map(|wait| Instant::now() + wait);
        loop {
            if std::mem::take(&mut state.stop) {
                return Ok(Command::Stop);
            }
            if std::mem::take(&mut state.reset) {
                return Ok(Command::Event(InputEvent::Reset));
            }
            if let Some(through) = state.ack.take() {
                return Ok(Command::Ack(through));
            }
            // A full pending queue stalls only edges. Realtime events retain
            // their mutual FIFO order while bypassing unacknowledged edges.
            let next = if edge_room {
                (!state.events.is_empty()).then_some(0)
            } else {
                state.events.iter().position(|event| !event.is_transition())
            };
            if let Some(index) = next {
                return Ok(Command::Event(state.events.remove(index).unwrap()));
            }
            if state.closed {
                return Err(mpsc::RecvTimeoutError::Disconnected);
            }
            state = if let Some(deadline) = deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(mpsc::RecvTimeoutError::Timeout);
                }
                queue
                    .ready
                    .wait_timeout(state, remaining)
                    .map(|(guard, _)| guard)
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?
            } else {
                queue
                    .ready
                    .wait(state)
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?
            };
        }
    }
}

impl Drop for ReliableReceiver {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        self.0.cancel_events(&mut state);
        self.0.ready.notify_all();
    }
}

#[derive(Clone)]
pub struct InputSender {
    queue: Arc<ReliableQueue>,
    closing: Arc<AtomicBool>,
    stats: Arc<Stats>,
}

#[derive(Default)]
struct Stats {
    retries: AtomicU64,
    acknowledged: AtomicU64,
    invalid_acks: AtomicU64,
    reset_canceled: AtomicU64,
    send_errors: AtomicU64,
    pending_high_water: AtomicU64,
    highest_sent: AtomicU64,
    queue_high_water: AtomicU64,
    queue_overflows: AtomicU64,
    queue_canceled: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct InputCounters {
    pub retries: u64,
    pub acknowledged: u64,
    pub invalid_acks: u64,
    pub reset_canceled: u64,
    pub send_errors: u64,
    pub pending_high_water: u64,
    pub queue_high_water: u64,
    pub queue_overflows: u64,
    pub queue_canceled: u64,
}

#[derive(serde::Serialize)]
pub struct InputTransportCounters {
    #[serde(flatten)]
    pub transport: crate::TransportCounters,
    pub input_dispatch: InputCounters,
}

pub const INPUT_RETRY_INTERVAL: Duration = Duration::from_millis(12);
pub const INPUT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);
pub const INPUT_QUEUE_CAPACITY: usize = 256;
pub const INPUT_PENDING_CAPACITY: usize = 256;

impl InputSender {
    /// Success means queued, not delivered. Reliable mode bounds queued data;
    /// overload returns WouldBlock and schedules Reset to release remote state.
    pub fn send(&self, event: input::InputEvent) -> io::Result<()> {
        if self.closing.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "input dispatcher closing",
            ));
        }
        if input::decode(&input::encode(event)).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid input event",
            ));
        }
        self.queue.send(Command::Event(event))
    }

    /// Called only by the session's existing UDP receiver, including shutdown.
    pub fn acknowledge(&self, through: u64) -> io::Result<()> {
        self.queue.send(Command::Ack(through))
    }

    pub fn counters(&self) -> InputCounters {
        InputCounters {
            retries: self.stats.retries.load(Ordering::Relaxed),
            acknowledged: self.stats.acknowledged.load(Ordering::Relaxed),
            invalid_acks: self.stats.invalid_acks.load(Ordering::Relaxed),
            reset_canceled: self.stats.reset_canceled.load(Ordering::Relaxed),
            send_errors: self.stats.send_errors.load(Ordering::Relaxed),
            pending_high_water: self.stats.pending_high_water.load(Ordering::Relaxed),
            queue_high_water: self.stats.queue_high_water.load(Ordering::Relaxed),
            queue_overflows: self.stats.queue_overflows.load(Ordering::Relaxed),
            queue_canceled: self.stats.queue_canceled.load(Ordering::Relaxed),
        }
    }
}

pub struct InputDispatcher {
    sender: InputSender,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl InputDispatcher {
    /// Ordered, retried edges; realtime motion never waits for an edge ACK.
    /// Bounded local admission and pending transitions; only 64 edges in flight.
    /// ACK/Reset/Stop have reserved coalesced slots independent of data capacity.
    pub fn spawn(packets: PacketSender) -> io::Result<Self> {
        let stats = Arc::new(Stats::default());
        let queue = Arc::new(ReliableQueue::new(stats.clone()));
        let rx = ReliableReceiver(queue.clone());
        let worker_stats = stats.clone();
        let worker = thread::Builder::new()
            .name("input-send".into())
            .spawn(move || run_reliable(packets, rx, worker_stats))?;
        Ok(Self {
            sender: InputSender {
                queue,
                closing: Arc::new(AtomicBool::new(false)),
                stats,
            },
            worker: Some(worker),
        })
    }

    /// Start release without joining: the owning receiver must keep pumping ACKs.
    pub fn begin_shutdown(&self) {
        if !self.sender.closing.swap(true, Ordering::AcqRel) {
            let _ = self.sender.queue.send(Command::Stop);
        }
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn sender(&self) -> InputSender {
        self.sender.clone()
    }

    pub fn shutdown(mut self) -> io::Result<()> {
        self.stop()
    }

    /// Terminal receive phase on the original socket/opener; discard media and
    /// keep ACKs flowing until final Reset succeeds or its retry deadline ends.
    pub fn shutdown_receiving(
        self,
        transport: &mut crate::UdpTransport,
        opener: &mut wire::Opener,
    ) -> io::Result<()> {
        self.begin_shutdown();
        transport.set_read_timeout(INPUT_RETRY_INTERVAL)?;
        let sender = self.sender();
        let mut buf = [0; 2048];
        while !self.is_finished() {
            match transport.recv_packet_from(&mut buf) {
                Ok((n, from)) if Some(from) == transport.peer() => {
                    if let Ok((Kind::Input, body)) = opener.open(&buf[..n]) {
                        if let Some(ReliableInput::Ack { through }) = ReliableInput::decode(&body) {
                            let _ = sender.acknowledge(through);
                        }
                    }
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => break,
            }
        }
        self.shutdown()
    }

    fn stop(&mut self) -> io::Result<()> {
        self.begin_shutdown();
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        worker
            .join()
            .map_err(|_| io::Error::other("input dispatcher panicked"))?
    }
}

struct Pending {
    seq: u64,
    event: InputEvent,
    last_sent: Option<Instant>,
}

fn run_reliable(packets: PacketSender, rx: ReliableReceiver, stats: Arc<Stats>) -> io::Result<()> {
    let mut pending: VecDeque<Pending> = VecDeque::new();
    let mut next = 1u64;
    let mut highest_sent = 0;
    let mut shutdown_at = None;
    loop {
        let now = Instant::now();
        if shutdown_at.is_some_and(|deadline| now >= deadline) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "final input reset was not acknowledged",
            ));
        }
        for edge in pending
            .iter_mut()
            .take(crate::input_reliability::INPUT_WINDOW)
        {
            if edge
                .last_sent
                .is_none_or(|last| now.duration_since(last) >= INPUT_RETRY_INTERVAL)
            {
                if edge.last_sent.is_some() {
                    stats.retries.fetch_add(1, Ordering::Relaxed);
                }
                let body = ReliableInput::Transition {
                    seq: edge.seq,
                    event: edge.event,
                }
                .encode()
                .expect("validated transition");
                // Always seal again: never reuse an AES nonce or replay packet.
                highest_sent = highest_sent.max(edge.seq);
                stats.highest_sent.store(highest_sent, Ordering::Release);
                if packets.send(Kind::Input, &body).is_err() {
                    stats.send_errors.fetch_add(1, Ordering::Relaxed);
                }
                edge.last_sent = Some(now);
            }
        }
        if shutdown_at.is_some() && pending.is_empty() {
            return Ok(());
        }
        let mut wait = pending
            .front()
            .and_then(|edge| edge.last_sent)
            .map_or(INPUT_RETRY_INTERVAL, |last| {
                INPUT_RETRY_INTERVAL.saturating_sub(last.elapsed())
            });
        if let Some(deadline) = shutdown_at {
            wait = wait.min(deadline.saturating_duration_since(Instant::now()));
        }
        let timeout = (!pending.is_empty() || shutdown_at.is_some()).then_some(wait);
        let command = rx.recv(pending.len() < INPUT_PENDING_CAPACITY, timeout);
        let event = match command {
            Ok(Command::Event(event)) if shutdown_at.is_none() => event,
            Ok(Command::Event(_)) => continue,
            Ok(Command::Ack(through)) => {
                if through > highest_sent {
                    stats.invalid_acks.fetch_add(1, Ordering::Relaxed);
                } else {
                    while pending.front().is_some_and(|edge| edge.seq <= through) {
                        pending.pop_front();
                        stats.acknowledged.fetch_add(1, Ordering::Relaxed);
                    }
                }
                continue;
            }
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if shutdown_at.is_some() {
                    continue;
                }
                shutdown_at = Some(Instant::now() + INPUT_SHUTDOWN_TIMEOUT);
                InputEvent::Reset
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
        };
        if !event.is_transition() {
            if packets.send(Kind::Input, &input::encode(event)).is_err() {
                stats.send_errors.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        if event == InputEvent::Reset {
            stats
                .reset_canceled
                .fetch_add(pending.len() as u64, Ordering::Relaxed);
            pending.clear();
        }
        if next == u64::MAX {
            return Err(io::Error::other("input sequence exhausted"));
        }
        pending.push_back(Pending {
            seq: next,
            event,
            last_sent: None,
        });
        next += 1;
        stats
            .pending_high_water
            .fetch_max(pending.len() as u64, Ordering::Relaxed);
    }
}

impl Drop for InputDispatcher {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("input dispatcher shutdown failed: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOWN: InputEvent = InputEvent::Key {
        scan_code: 0x1e,
        pressed: true,
    };
    const MOTION: InputEvent = InputEvent::RelativePointer { dx: 3, dy: -2 };

    fn paused_worker() -> (InputSender, ReliableReceiver) {
        let stats = Arc::new(Stats::default());
        let queue = Arc::new(ReliableQueue::new(stats.clone()));
        let sender = InputSender {
            queue: queue.clone(),
            closing: Arc::new(AtomicBool::new(false)),
            stats,
        };
        (sender, ReliableReceiver(queue))
    }

    #[test]
    fn overload_reserves_reset_and_orders_new_input_after_it() {
        let (sender, worker) = paused_worker();
        for _ in 0..INPUT_QUEUE_CAPACITY {
            sender.send(DOWN).unwrap();
        }
        assert_eq!(
            sender.send(DOWN).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        sender.send(MOTION).unwrap();
        assert!(matches!(
            worker.recv(false, Some(Duration::ZERO)),
            Ok(Command::Event(InputEvent::Reset))
        ));
        assert!(matches!(
            worker.recv(false, Some(Duration::ZERO)),
            Ok(Command::Event(event)) if event == MOTION
        ));
        let stats = sender.counters();
        assert_eq!(stats.queue_overflows, 1);
        assert_eq!(stats.queue_high_water, INPUT_QUEUE_CAPACITY as u64);
        assert_eq!(stats.queue_canceled, INPUT_QUEUE_CAPACITY as u64);
        assert_eq!(stats.reset_canceled, INPUT_QUEUE_CAPACITY as u64);
    }

    #[test]
    fn ack_flood_uses_one_control_slot_and_future_ack_does_not_mask_progress() {
        let (sender, worker) = paused_worker();
        for _ in 0..INPUT_QUEUE_CAPACITY {
            sender.send(DOWN).unwrap();
        }
        // Model 64 published wire sequences while the worker is stalled.
        sender.stats.highest_sent.store(64, Ordering::Release);
        for through in 1..=64 {
            for _ in 0..128 {
                sender.acknowledge(through).unwrap();
            }
            sender.acknowledge(u64::MAX).unwrap();
        }
        assert!(matches!(
            worker.recv(false, Some(Duration::ZERO)),
            Ok(Command::Ack(64))
        ));
        assert!(matches!(
            worker.recv(false, Some(Duration::ZERO)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert_eq!(sender.counters().invalid_acks, 64);
        assert_eq!(sender.counters().queue_overflows, 0);
    }

    #[test]
    fn realtime_keeps_its_order_when_pending_edges_are_full() {
        let (sender, worker) = paused_worker();
        let wheel = InputEvent::Wheel { delta: 120 };
        for event in [DOWN, MOTION, DOWN, wheel] {
            sender.send(event).unwrap();
        }
        for expected in [MOTION, wheel] {
            assert!(matches!(
                worker.recv(false, Some(Duration::ZERO)),
                Ok(Command::Event(event)) if event == expected
            ));
        }
        assert!(matches!(
            worker.recv(false, Some(Duration::ZERO)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        sender.send(InputEvent::Reset).unwrap();
        assert!(matches!(
            worker.recv(false, Some(Duration::ZERO)),
            Ok(Command::Event(InputEvent::Reset))
        ));
        assert_eq!(sender.counters().reset_canceled, 2);
    }

    #[test]
    fn stop_preempts_full_data_queue_and_dropped_worker_closes_admission() {
        let (sender, worker) = paused_worker();
        for _ in 0..INPUT_QUEUE_CAPACITY {
            sender.send(DOWN).unwrap();
        }
        sender.queue.send(Command::Stop).unwrap();
        assert!(matches!(worker.recv(false, None), Ok(Command::Stop)));
        assert_eq!(
            sender.send(MOTION).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        drop(worker);
        assert_eq!(
            sender.acknowledge(0).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert_eq!(
            sender.counters().queue_canceled,
            INPUT_QUEUE_CAPACITY as u64
        );
    }

    #[test]
    fn stop_wakes_idle_worker_with_sender_clones_alive() {
        let (sender, worker) = paused_worker();
        let thread = thread::spawn(move || matches!(worker.recv(true, None), Ok(Command::Stop)));
        sender.queue.send(Command::Stop).unwrap();
        assert!(thread.join().unwrap());
        assert_eq!(
            sender.send(MOTION).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}

//! Actual UDP workers plus a deterministic relay. No desktop or media fixture.
use session::host_ingress::{HostIngress, IngressCounters, InputDisposition};
use session::input_dispatch::{InputCounters, InputDispatcher, InputSender, PacketSender};
use session::{control, UdpTransport};
use std::collections::BTreeMap;
use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wire::input::{InputEvent, MouseButton, ReliableInput};
use wire::{Kind, Opener, Sealer};

const DOWN: InputEvent = InputEvent::Key {
    scan_code: 0x1e,
    pressed: true,
};
const UP: InputEvent = InputEvent::Key {
    scan_code: 0x1e,
    pressed: false,
};
const BUTTON_DOWN: InputEvent = InputEvent::Button {
    button: MouseButton::Left,
    pressed: true,
};
const BUTTON_UP: InputEvent = InputEvent::Button {
    button: MouseButton::Left,
    pressed: false,
};
const MOTION: InputEvent = InputEvent::RelativePointer { dx: -7, dy: 3 };

#[derive(Clone, Copy)]
enum Action {
    Forward,
    Drop,
    Duplicate,
    Hold,
    ReleaseHeld,
}

#[derive(Default)]
struct RelayCounts {
    dropped: u64,
    duplicates: u64,
    retries: u64,
    open_errors: u64,
    held: u64,
    released: u64,
    max_edge_seq_before_reset: u64,
    first_reset_seq: u64,
}

struct Fixture {
    client: UdpTransport,
    opener: Opener,
    packets: PacketSender,
    worker: Option<InputDispatcher>,
    ingress: Option<HostIngress>,
    sender: InputSender,
    rx: mpsc::Receiver<InputEvent>,
    held: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    relay: Option<JoinHandle<RelayCounts>>,
}

fn crypto(aes: bool) -> (Sealer, Opener, Opener) {
    if aes {
        let sealer = Sealer::aes([0x31; 32]);
        let prefix = sealer.crypto_prefix().unwrap();
        (
            sealer,
            Opener::aes([0x31; 32], prefix),
            Opener::aes([0x31; 32], prefix),
        )
    } else {
        (Sealer::plain(), Opener::plain(), Opener::plain())
    }
}

impl Fixture {
    fn new(
        aes: bool,
        fail_once: Option<InputEvent>,
        mut rule: impl FnMut(bool, &[u8]) -> Action + Send + 'static,
    ) -> Self {
        let mut host = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
        let host_addr = host.local_addr().unwrap();
        let relay = UdpSocket::bind("127.0.0.1:0").unwrap();
        relay
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        host.learn_peer(relay.local_addr().unwrap());
        let client = UdpTransport::connect(relay.local_addr().unwrap(), 2).unwrap();
        client.set_read_timeout(Duration::from_millis(5)).unwrap();
        let client_addr = client.local_addr().unwrap();
        let (client_sealer, host_opener, mut relay_client_opener) = crypto(aes);
        let (host_sealer, opener, mut relay_host_opener) = crypto(aes);
        let (tx, rx) = mpsc::channel();
        let held = Arc::new(AtomicU64::new(0));
        let held_sink = held.clone();
        let mut failed = false;
        let host_packets = PacketSender::new(host.sender(), host_sealer);
        let ingress = HostIngress::spawn(
            host,
            host_opener,
            host_packets,
            control::Msg::Config {
                v: 1,
                w: 640,
                h: 360,
                fps: 120,
                bitrate: 1_000_000,
                parity: 0,
                platform: None,
                codec: None,
            },
            Arc::new(AtomicBool::new(false)),
            || 0,
            move |event| {
                if !failed && fail_once == Some(event) {
                    failed = true;
                    return Err(io::Error::other("injected adapter failure"));
                }
                match event {
                    InputEvent::Key { pressed: true, .. } => {
                        held_sink.fetch_or(1, Ordering::Relaxed);
                    }
                    InputEvent::Key { pressed: false, .. } => {
                        held_sink.fetch_and(!1, Ordering::Relaxed);
                    }
                    InputEvent::Button { pressed: true, .. } => {
                        held_sink.fetch_or(2, Ordering::Relaxed);
                    }
                    InputEvent::Button { pressed: false, .. } => {
                        held_sink.fetch_and(!2, Ordering::Relaxed);
                    }
                    InputEvent::Reset => held_sink.store(0, Ordering::Relaxed),
                    _ => {}
                }
                let _ = tx.send(event);
                Ok(InputDisposition::Applied)
            },
        )
        .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let proxy = std::thread::spawn(move || {
            let mut counts = RelayCounts::default();
            let mut held_packet = None;
            let mut outer_sequences = BTreeMap::new();
            let mut buffer = [0; 2048];
            while !stopped.load(Ordering::Relaxed) {
                let (n, from) = match relay.recv_from(&mut buffer) {
                    Ok(packet) => packet,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue
                    }
                    Err(e) => panic!("relay socket: {e}"),
                };
                let outbound = from == client_addr;
                let opener = if outbound {
                    &mut relay_client_opener
                } else {
                    &mut relay_host_opener
                };
                let (kind, body) = match opener.open(&buffer[..n]) {
                    Ok(message) => message,
                    Err(_) => {
                        counts.open_errors += 1;
                        continue;
                    }
                };
                if outbound {
                    if let Some(ReliableInput::Transition { seq, event }) =
                        ReliableInput::decode(&body)
                    {
                        if counts.first_reset_seq == 0 {
                            if event == InputEvent::Reset {
                                counts.first_reset_seq = seq;
                            } else {
                                counts.max_edge_seq_before_reset =
                                    counts.max_edge_seq_before_reset.max(seq);
                            }
                        }
                        let outer = u64::from_be_bytes(buffer[4..12].try_into().unwrap());
                        if let Some(previous) = outer_sequences.insert(seq, outer) {
                            assert!(outer > previous, "retry reused an outer nonce/sequence");
                            counts.retries += 1;
                        }
                    }
                }
                let target = if outbound { host_addr } else { client_addr };
                let action = if kind == Kind::Input {
                    rule(outbound, &body)
                } else {
                    Action::Forward
                };
                match action {
                    Action::Drop => {
                        counts.dropped += 1;
                    }
                    Action::Hold => {
                        if held_packet.is_none() {
                            held_packet = Some(buffer[..n].to_vec());
                            counts.held += 1;
                        }
                    }
                    Action::Forward => {
                        relay.send_to(&buffer[..n], target).unwrap();
                    }
                    Action::Duplicate => {
                        relay.send_to(&buffer[..n], target).unwrap();
                        relay.send_to(&buffer[..n], target).unwrap();
                        counts.duplicates += 1;
                    }
                    Action::ReleaseHeld => {
                        relay.send_to(&buffer[..n], target).unwrap();
                        if let Some(packet) = held_packet.take() {
                            relay.send_to(&packet, target).unwrap();
                            counts.released += 1;
                        }
                    }
                }
            }
            counts
        });
        let packets = PacketSender::new(client.sender(), client_sealer);
        let worker = InputDispatcher::spawn(packets.clone()).unwrap();
        let sender = worker.sender();
        Self {
            client,
            opener,
            packets,
            worker: Some(worker),
            ingress: Some(ingress),
            sender,
            rx,
            held,
            stop,
            relay: Some(proxy),
        }
    }

    fn pump(&mut self) {
        let mut buf = [0; 2048];
        match self.client.recv_packet_from(&mut buf) {
            Ok((n, _)) => {
                if let Ok((Kind::Input, body)) = self.opener.open(&buf[..n]) {
                    if let Some(ReliableInput::Ack { through }) = ReliableInput::decode(&body) {
                        let _ = self.sender.acknowledge(through);
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => panic!("client socket: {e}"),
        }
    }

    fn expect(&mut self, events: &[InputEvent]) {
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut count = 0;
        while count < events.len() && Instant::now() < deadline {
            while let Ok(event) = self.rx.try_recv() {
                assert_eq!(
                    Some(&event),
                    events.get(count),
                    "unexpected/reinjected event"
                );
                count += 1;
            }
            self.pump();
        }
        assert_eq!(count, events.len(), "input did not recover before deadline");
    }

    fn wait_for_acks(&mut self, count: u64) {
        let deadline = Instant::now() + Duration::from_millis(500);
        while self.sender.counters().acknowledged < count && Instant::now() < deadline {
            self.pump();
        }
        assert_eq!(self.sender.counters().acknowledged, count);
    }

    fn finish(mut self) -> (InputCounters, IngressCounters, RelayCounts) {
        self.worker
            .take()
            .unwrap()
            .shutdown_receiving(&mut self.client, &mut self.opener)
            .unwrap();
        let input = self.sender.counters();
        let ingress = self.ingress.take().unwrap().shutdown().unwrap().counters;
        self.stop.store(true, Ordering::Relaxed);
        let relay = self.relay.take().unwrap().join().unwrap();
        assert_eq!(relay.open_errors, 0);
        (input, ingress, relay)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.shutdown_receiving(&mut self.client, &mut self.opener);
        }
        if let Some(ingress) = self.ingress.take() {
            let _ = ingress.shutdown();
        }
        self.stop.store(true, Ordering::Relaxed);
        if let Some(relay) = self.relay.take() {
            let _ = relay.join();
        }
    }
}

#[test]
fn a_dropped_key_release_recovers_without_focus_reset_or_session_timeout() {
    for aes in [false, true] {
        for _round in 0..3 {
            let mut dropped_key = false;
            let mut dropped_button = false;
            let mut f = Fixture::new(aes, None, move |outbound, body| {
                if outbound {
                    if let Some(ReliableInput::Transition { event, .. }) =
                        ReliableInput::decode(body)
                    {
                        let dropped = match event {
                            UP => &mut dropped_key,
                            BUTTON_UP => &mut dropped_button,
                            _ => return Action::Forward,
                        };
                        if !*dropped {
                            *dropped = true;
                            return Action::Drop;
                        }
                    }
                }
                Action::Forward
            });
            f.sender.send(DOWN).unwrap();
            f.sender.send(BUTTON_DOWN).unwrap();
            f.expect(&[DOWN, BUTTON_DOWN]);
            assert_eq!(f.held.load(Ordering::Relaxed), 3);
            f.sender.send(UP).unwrap();
            f.sender.send(BUTTON_UP).unwrap();
            f.expect(&[UP, BUTTON_UP]);
            assert_eq!(f.held.load(Ordering::Relaxed), 0);
            let (input, host, relay) = f.finish();
            assert_eq!(relay.dropped, 2);
            assert!(input.retries >= 2 && relay.retries >= 2);
            assert_eq!(host.sink_errors, 0);
        }
    }
}

#[test]
fn lost_ack_retries_with_fresh_outer_sequence_without_reinjection() {
    for aes in [false, true] {
        let mut dropped = false;
        let mut f = Fixture::new(aes, None, move |outbound, body| {
            if !outbound
                && !dropped
                && matches!(
                    ReliableInput::decode(body),
                    Some(ReliableInput::Ack { through: 1 })
                )
            {
                dropped = true;
                return Action::Drop;
            }
            Action::Forward
        });
        f.sender.send(DOWN).unwrap();
        f.expect(&[DOWN]);
        f.wait_for_acks(1);
        assert!(f.rx.try_recv().is_err());
        let (input, host, relay) = f.finish();
        assert_eq!(relay.dropped, 1);
        assert!(input.retries >= 1 && host.reliable.duplicates >= 1 && relay.retries >= 1);
    }
}

#[test]
fn reordered_and_duplicated_taps_still_apply_once_in_order() {
    for aes in [false, true] {
        let mut released = false;
        let mut f = Fixture::new(aes, None, move |outbound, body| {
            if outbound {
                match ReliableInput::decode(body) {
                    Some(ReliableInput::Transition { seq: 1, .. }) if !released => {
                        return Action::Hold
                    }
                    Some(ReliableInput::Transition { seq: 2, .. }) if !released => {
                        released = true;
                        return Action::ReleaseHeld;
                    }
                    Some(ReliableInput::Transition { .. }) => return Action::Duplicate,
                    _ => {}
                }
            }
            Action::Forward
        });
        let events = [DOWN, UP, DOWN, UP, BUTTON_DOWN, BUTTON_UP];
        for event in events {
            f.sender.send(event).unwrap();
        }
        f.expect(&events);
        f.wait_for_acks(events.len() as u64);
        assert!(f.rx.try_recv().is_err());
        let (_, host, relay) = f.finish();
        assert!(host.reliable.pending_high_water >= 2);
        assert_eq!((relay.held, relay.released), (1, 1));
        assert!(relay.duplicates >= 4);
    }
}

#[test]
fn reset_barrier_blocks_late_keydown_and_legacy_edges_but_motion_passes() {
    for aes in [false, true] {
        let mut reset_seen = false;
        let mut f = Fixture::new(aes, None, move |outbound, body| {
            if outbound {
                match ReliableInput::decode(body) {
                    Some(ReliableInput::Transition { seq: 1, .. }) if !reset_seen => {
                        return Action::Hold
                    }
                    Some(ReliableInput::Transition {
                        event: InputEvent::Reset,
                        ..
                    }) if !reset_seen => {
                        reset_seen = true;
                        return Action::ReleaseHeld;
                    }
                    _ => {}
                }
            }
            Action::Forward
        });
        f.sender.send(DOWN).unwrap();
        f.sender.send(MOTION).unwrap();
        f.expect(&[MOTION]);
        f.sender.send(InputEvent::Reset).unwrap();
        f.expect(&[InputEvent::Reset]);
        f.packets
            .send(Kind::Input, &wire::input::encode(DOWN))
            .unwrap();
        f.sender.send(MOTION).unwrap();
        f.expect(&[MOTION]);
        assert_eq!(f.held.load(Ordering::Relaxed), 0);
        let (input, host, relay) = f.finish();
        assert!(input.reset_canceled >= 1);
        assert!(host.reliable.reset_barriers >= 1 && host.reliable.duplicates >= 1);
        assert_eq!(host.reliable.legacy_edges_ignored, 1);
        assert_eq!(relay.released, 1);
    }
}

#[test]
fn adapter_failure_is_retried_instead_of_acknowledged_as_applied() {
    for aes in [false, true] {
        let mut f = Fixture::new(aes, Some(UP), |_, _| Action::Forward);
        f.sender.send(DOWN).unwrap();
        f.expect(&[DOWN]);
        f.sender.send(UP).unwrap();
        f.expect(&[UP]);
        assert_eq!(f.held.load(Ordering::Relaxed), 0);
        let (input, host, _) = f.finish();
        assert_eq!(host.sink_errors, 1);
        assert!(input.retries >= 1);
    }
}

#[test]
fn shutdown_pumps_original_receiver_and_recovers_a_dropped_final_reset() {
    for aes in [false, true] {
        let mut dropped = false;
        let mut f = Fixture::new(aes, None, move |outbound, body| {
            if outbound
                && !dropped
                && matches!(
                    ReliableInput::decode(body),
                    Some(ReliableInput::Transition {
                        event: InputEvent::Reset,
                        ..
                    })
                )
            {
                dropped = true;
                return Action::Drop;
            }
            Action::Forward
        });
        f.sender.send(DOWN).unwrap();
        f.expect(&[DOWN]);
        let held = f.held.clone();
        let (input, _, relay) = f.finish();
        assert_eq!(held.load(Ordering::Relaxed), 0);
        assert_eq!(relay.dropped, 1);
        assert!(input.retries >= 1 && input.acknowledged >= 1);
    }
}

#[test]
fn total_loss_has_a_finite_shutdown_and_does_not_report_delivery() {
    let mut f = Fixture::new(false, None, |outbound, _| {
        if outbound {
            Action::Drop
        } else {
            Action::Forward
        }
    });
    f.sender.send(DOWN).unwrap();
    let worker = f.worker.take().unwrap();
    worker.begin_shutdown();
    assert_eq!(
        f.sender.send(UP).unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    let start = Instant::now();
    let error = worker
        .shutdown_receiving(&mut f.client, &mut f.opener)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(f.sender.counters().acknowledged, 0);
}

#[test]
fn full_edge_window_does_not_block_realtime_motion_or_accept_future_ack() {
    let mut f = Fixture::new(false, None, |outbound, body| {
        if outbound
            && matches!(
                ReliableInput::decode(body),
                Some(ReliableInput::Transition {
                    event: InputEvent::Key { .. },
                    ..
                })
            )
        {
            Action::Drop
        } else {
            Action::Forward
        }
    });
    f.sender.acknowledge(u64::MAX).unwrap();
    for _ in 0..130 {
        f.sender.send(DOWN).unwrap();
    }
    f.sender.send(MOTION).unwrap();
    f.expect(&[MOTION]);
    assert_eq!(f.held.load(Ordering::Relaxed), 0);
    let (input, _, relay) = f.finish();
    assert_eq!(input.invalid_acks, 1);
    assert!(input.pending_high_water >= 130 && input.reset_canceled >= 130);
    assert_eq!(relay.max_edge_seq_before_reset, 64);
    assert_eq!(relay.first_reset_seq, 131);
}

#[test]
fn sustained_missing_acks_has_bounded_admission_and_recovers_after_overload() {
    for aes in [false, true] {
        for round in 1..=3 {
            let withhold = Arc::new(AtomicBool::new(false));
            let relay_withhold = withhold.clone();
            let mut f = Fixture::new(aes, None, move |outbound, _| {
                if !outbound && relay_withhold.load(Ordering::Acquire) {
                    Action::Drop
                } else {
                    Action::Forward
                }
            });
            f.sender.send(DOWN).unwrap();
            f.expect(&[DOWN]);
            f.wait_for_acks(1);
            withhold.store(true, Ordering::Release);

            // Contract: at most 256 local events plus 256 pending transitions.
            let overload = (0..=512).find_map(|_| f.sender.send(DOWN).err());
            assert!(
                overload.is_some(),
                "unacknowledged input admission is unbounded"
            );
            assert_eq!(overload.unwrap().kind(), io::ErrorKind::WouldBlock);
            withhold.store(false, Ordering::Release);

            // An overload must release remote state without another UI event.
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut reset = false;
            while !reset && Instant::now() < deadline {
                while let Ok(event) = f.rx.try_recv() {
                    reset |= event == InputEvent::Reset;
                }
                f.pump();
            }
            assert!(reset, "overload did not schedule a release barrier");
            assert_eq!(f.held.load(Ordering::Relaxed), 0);
            f.sender.send(DOWN).unwrap();
            f.sender.send(UP).unwrap();
            f.sender.send(MOTION).unwrap();
            f.expect(&[DOWN, UP, MOTION]);
            assert_eq!(f.held.load(Ordering::Relaxed), 0);
            let (input, host, _) = f.finish();
            assert!(input.reset_canceled > 0);
            assert_eq!(input.queue_high_water, 256);
            assert_eq!(input.queue_overflows, 1);
            assert!(input.pending_high_water <= 256);
            assert_eq!(host.sink_errors, 0);
            eprintln!(
                "input_backpressure_round {}",
                serde_json::json!({
                    "case": "overload_recovery", "round": round,
                    "mode": if aes { "aes" } else { "plain" },
                    "input_dispatch": input, "held_after_recovery": 0,
                    "host_sink_errors": host.sink_errors,
                })
            );
        }
    }
}

#[test]
fn full_pending_and_local_queues_preserve_motion_and_shutdown_release() {
    for aes in [false, true] {
        for round in 1..=3 {
            let withhold = Arc::new(AtomicBool::new(true));
            let relay_withhold = withhold.clone();
            let mut f = Fixture::new(aes, None, move |outbound, _| {
                if !outbound && relay_withhold.load(Ordering::Acquire) {
                    Action::Drop
                } else {
                    Action::Forward
                }
            });
            for _ in 0..256 {
                f.sender.send(DOWN).unwrap();
            }
            let deadline = Instant::now() + Duration::from_millis(500);
            while f.sender.counters().pending_high_water < 256 && Instant::now() < deadline {
                f.pump();
            }
            assert_eq!(f.sender.counters().pending_high_water, 256);
            for _ in 0..255 {
                f.sender.send(DOWN).unwrap();
            }
            f.sender.send(MOTION).unwrap();
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut moved = false;
            while !moved && Instant::now() < deadline {
                while let Ok(event) = f.rx.try_recv() {
                    moved |= event == MOTION;
                }
                f.pump();
            }
            assert!(moved, "full pending queue blocked realtime motion");
            // Refill the last data slot, then close without any spare data slot.
            f.sender.send(DOWN).unwrap();
            f.worker.as_ref().unwrap().begin_shutdown();
            withhold.store(false, Ordering::Release);
            let held = f.held.clone();
            let (input, host, relay) = f.finish();
            assert_eq!(held.load(Ordering::Relaxed), 0);
            assert_eq!(input.pending_high_water, 256);
            assert_eq!(input.queue_high_water, 256);
            assert_eq!(input.queue_overflows, 0);
            assert_eq!(input.queue_canceled, 256);
            assert!(input.reset_canceled >= 256);
            assert!(input.acknowledged >= 1);
            assert_eq!(host.sink_errors, 0);
            assert_eq!(relay.first_reset_seq, 257);
            eprintln!(
                "input_backpressure_round {}",
                serde_json::json!({
                    "case": "full_queues_motion_shutdown", "round": round,
                    "mode": if aes { "aes" } else { "plain" },
                    "input_dispatch": input, "held_after_shutdown": 0,
                    "first_reset_seq": relay.first_reset_seq,
                    "host_sink_errors": host.sink_errors,
                })
            );
        }
    }
}

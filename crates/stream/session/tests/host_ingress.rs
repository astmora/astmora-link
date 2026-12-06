use session::host_ingress::{EndReason, HostIngress, InputDisposition, MAX_PENDING_REPORTS};
use session::input_dispatch::{InputDispatcher, PacketSender};
use session::{control, LossInjector, Transport, UdpTransport};
use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use wire::{input::InputEvent, Kind, Opener, Sealer};

fn socket() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
}
fn config() -> control::Msg {
    control::Msg::Config {
        v: 1,
        w: 1920,
        h: 1080,
        fps: 120,
        bitrate: 32_000_000,
        parity: 8,
        platform: None,
        codec: None,
    }
}
fn send(
    socket: &UdpSocket,
    target: std::net::SocketAddr,
    sealer: &mut Sealer,
    kind: Kind,
    body: &[u8],
) {
    let mut packet = Vec::new();
    sealer.seal(kind, body, &mut packet);
    socket.send_to(&packet, target).unwrap();
}
fn event(socket: &UdpSocket, target: std::net::SocketAddr, sealer: &mut Sealer, event: InputEvent) {
    send(
        socket,
        target,
        sealer,
        Kind::Input,
        &wire::input::encode(event),
    );
}
fn control(
    socket: &UdpSocket,
    target: std::net::SocketAddr,
    sealer: &mut Sealer,
    message: control::Msg,
) {
    send(
        socket,
        target,
        sealer,
        Kind::Control,
        &control::encode(&message),
    );
}
fn host(client: &UdpSocket) -> UdpTransport {
    let mut host = UdpTransport::bind_local("127.0.0.1:0", 17).unwrap();
    host.learn_peer(client.local_addr().unwrap());
    host
}

#[test]
fn input_is_injected_and_close_releases_without_any_media_poll() {
    let client = socket();
    let host = host(&client);
    let target = host.local_addr().unwrap();
    let packets = PacketSender::new(host.sender(), Sealer::plain());
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        Opener::plain(),
        packets.clone(),
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    let mut sealer = Sealer::plain();
    for pressed in [true, false] {
        let input = InputEvent::Key {
            scan_code: 0x1e,
            pressed,
        };
        event(&client, target, &mut sealer, input);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), input);
    }
    control(
        &client,
        target,
        &mut sealer,
        control::Msg::Close {
            reason: "fixture".into(),
        },
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        InputEvent::Reset
    );
    event(
        &client,
        target,
        &mut sealer,
        InputEvent::Wheel { delta: 120 },
    );
    let outcome = ingress.shutdown().unwrap();
    assert!(matches!(outcome.end, EndReason::Close));
    assert_eq!(outcome.counters.input_received, 2);
    assert_eq!(outcome.counters.sink_applied, 2);
    assert_eq!(outcome.counters.final_reset_attempts, 1);
    assert_eq!(outcome.transport.local_addr().unwrap(), target);
    assert!(rx.try_recv().is_err());
    packets.into_sealer().unwrap();
}

#[test]
fn relative_deltas_and_button_edges_preserve_fifo_through_both_input_workers() {
    for encrypted in [false, true] {
        let mut host = UdpTransport::bind_local("127.0.0.1:0", 17).unwrap();
        let mut client = UdpTransport::connect(host.local_addr().unwrap(), 19).unwrap();
        host.learn_peer(client.local_addr().unwrap());
        let client_sealer = if encrypted {
            Sealer::aes([9; 32])
        } else {
            Sealer::plain()
        };
        let host_opener = if encrypted {
            Opener::aes([9; 32], client_sealer.crypto_prefix().unwrap())
        } else {
            Opener::plain()
        };
        let host_packets = PacketSender::new(host.sender(), Sealer::plain());
        let (tx, rx) = mpsc::channel();
        let ingress = HostIngress::spawn(
            host,
            host_opener,
            host_packets.clone(),
            config(),
            Arc::new(AtomicBool::new(false)),
            || 0,
            move |event| {
                tx.send(event).unwrap();
                Ok(InputDisposition::Applied)
            },
        )
        .unwrap();
        let client_packets = PacketSender::new(client.sender(), client_sealer);
        let dispatcher = InputDispatcher::spawn(client_packets).unwrap();
        let sender = dispatcher.sender();
        let mut expected = Vec::new();
        for pressed in [true, false] {
            expected.push(InputEvent::Button {
                button: wire::input::MouseButton::Left,
                pressed,
            });
            for index in 1..=48 {
                expected.push(InputEvent::RelativePointer {
                    dx: index,
                    dy: -index,
                });
            }
        }
        for &event in &expected {
            sender.send(event).unwrap();
        }
        for event in &expected {
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), *event);
        }
        dispatcher
            .shutdown_receiving(&mut client, &mut Opener::plain())
            .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            InputEvent::Reset
        );
        expected.push(InputEvent::Reset);
        let outcome = ingress.shutdown().unwrap();
        assert_eq!(outcome.counters.input_received, expected.len() as u64);
        assert_eq!(outcome.counters.sink_applied, expected.len() as u64);
        assert_eq!(outcome.counters.input_malformed, 0);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            InputEvent::Reset
        );
        assert!(rx.try_recv().is_err());
        host_packets.into_sealer().unwrap();
    }
}

#[test]
fn foreign_ping_uses_original_port_without_switching_peer_or_injecting_foreign_input() {
    let client = socket();
    let probe = socket();
    let mut host = host(&client);
    // Directed discovery replies preserve the prior injection-free behavior.
    host.configure_loss(1000, 0);
    let target = host.local_addr().unwrap();
    let packets = PacketSender::new(host.sender(), Sealer::plain());
    let idr = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        Opener::plain(),
        packets,
        config(),
        idr.clone(),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    let mut sealer = Sealer::plain();
    event(
        &probe,
        target,
        &mut sealer,
        InputEvent::Wheel { delta: 120 },
    );
    control(&probe, target, &mut sealer, control::Msg::Refresh { v: 1 });
    control(
        &probe,
        target,
        &mut sealer,
        control::Msg::Close {
            reason: "fixture".into(),
        },
    );
    control(&probe, target, &mut sealer, control::Msg::Ping { v: 1 });
    let mut buf = [0; 2048];
    let (n, from) = probe.recv_from(&mut buf).unwrap();
    assert_eq!(from, target);
    let (kind, body) = Opener::plain().open(&buf[..n]).unwrap();
    assert_eq!(kind, Kind::Control);
    assert!(matches!(
        control::decode(&body),
        Some(control::Msg::Pong { fps: 120, .. })
    ));
    assert!(!idr.load(Ordering::Relaxed));
    assert!(rx.try_recv().is_err());
    control(&client, target, &mut sealer, control::Msg::Refresh { v: 1 });
    event(
        &client,
        target,
        &mut sealer,
        InputEvent::Pointer { x: 1, y: 2 },
    );
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(idr.load(Ordering::Relaxed));
    let outcome = ingress.shutdown().unwrap();
    assert_eq!(outcome.transport.peer(), Some(client.local_addr().unwrap()));
    assert_eq!(outcome.counters.foreign_input_ignored, 1);
    assert_eq!(outcome.counters.refresh_received, 1);
    assert_eq!(outcome.counters.pong_attempts, 1);
    assert_eq!(outcome.transport.counters().send_submitted_packets, 1);
    assert_eq!(outcome.transport.counters().send_injected_packets, 0);
}

#[test]
fn preemption_releases_and_reuses_original_transport_and_sealer_for_next_session() {
    let first = socket();
    let second = socket();
    let host = host(&first);
    let target = host.local_addr().unwrap();
    let packets = PacketSender::new(host.sender(), Sealer::plain());
    packets.send(Kind::Control, b"prior handshake").unwrap();
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        Opener::plain(),
        packets.clone(),
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    let mut client_sealer = Sealer::plain();
    control(
        &second,
        target,
        &mut client_sealer,
        control::Msg::Hello {
            v: 1,
            fps: 120,
            bitrate: 32_000_000,
            parity: 8,
            display: None,
            width: None,
            height: None,
            audio_mode: None,
            virtual_display_mode: None,
            virtual_displays: None,
            codecs: None,
            input_only: None,
        },
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        InputEvent::Reset
    );
    let outcome = ingress.shutdown().unwrap();
    assert!(
        matches!(outcome.end, EndReason::Preempted { from,.. } if from==second.local_addr().unwrap())
    );
    assert_eq!(outcome.transport.peer(), Some(first.local_addr().unwrap()));
    let mut transport = outcome.transport;
    transport.learn_peer(second.local_addr().unwrap());
    let packets = PacketSender::new(transport.sender(), packets.into_sealer().unwrap());
    packets
        .send(Kind::Control, &control::encode(&config()))
        .unwrap();
    let mut buf = [0; 2048];
    let (n, from) = second.recv_from(&mut buf).unwrap();
    assert_eq!(from, target);
    assert_eq!(
        {
            assert!(n >= wire::HEADER_LEN);
            u64::from_be_bytes(buf[4..12].try_into().unwrap())
        },
        1
    );
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        transport,
        outcome.opener,
        packets,
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    event(
        &first,
        target,
        &mut client_sealer,
        InputEvent::Wheel { delta: 120 },
    );
    event(
        &second,
        target,
        &mut client_sealer,
        InputEvent::Pointer { x: 3, y: 4 },
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        InputEvent::Pointer { x: 3, y: 4 }
    );
    let outcome = ingress.shutdown().unwrap();
    assert_eq!(outcome.counters.foreign_input_ignored, 1);
    assert_eq!(outcome.counters.final_reset_attempts, 1);
}

#[test]
fn concurrent_video_and_pongs_continue_one_aes_sequence_and_opener_survives_join() {
    let client = socket();
    let host = host(&client);
    let target = host.local_addr().unwrap();
    let host_sealer = Sealer::aes([7; 32]);
    let mut client_opener = Opener::aes([7; 32], host_sealer.crypto_prefix().unwrap());
    let mut client_sealer = Sealer::aes([9; 32]);
    let host_opener = Opener::aes([9; 32], client_sealer.crypto_prefix().unwrap());
    let packets = PacketSender::new(host.sender(), host_sealer);
    packets.send(Kind::Control, b"handshake").unwrap();
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        host_opener,
        packets.clone(),
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    let video = packets.clone();
    let sending = std::thread::spawn(move || {
        for _ in 0..128 {
            video.send(Kind::Video, b"fixture").unwrap();
        }
    });
    for _ in 0..64 {
        control(
            &client,
            target,
            &mut client_sealer,
            control::Msg::Ping { v: 1 },
        );
    }
    let mut buf = [0; 2048];
    let mut pongs = 0;
    for expected_seq in 0..193 {
        let (n, from) = client.recv_from(&mut buf).unwrap();
        assert_eq!(from, target);
        assert_eq!(
            {
                assert!(n >= wire::HEADER_LEN);
                u64::from_be_bytes(buf[4..12].try_into().unwrap())
            },
            expected_seq
        );
        let (kind, body) = client_opener.open(&buf[..n]).unwrap();
        if matches!(control::decode(&body), Some(control::Msg::Pong { .. })) {
            assert_eq!(kind, Kind::Control);
            pongs += 1;
        }
    }
    sending.join().unwrap();
    event(&client, target, &mut client_sealer, InputEvent::Reset);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let mut duplicate = Vec::new();
    client_sealer.seal(
        Kind::Input,
        &wire::input::encode(InputEvent::Reset),
        &mut duplicate,
    );
    client.send_to(&duplicate, target).unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let mut outcome = ingress.shutdown().unwrap();
    assert!(
        outcome.opener.open(&duplicate).is_err(),
        "replay state was reset on join"
    );
    let packets = PacketSender::new(outcome.transport.sender(), packets.into_sealer().unwrap());
    packets.send(Kind::Control, b"next handshake").unwrap();
    let n = client.recv(&mut buf).unwrap();
    assert_eq!(
        {
            assert!(n >= wire::HEADER_LEN);
            u64::from_be_bytes(buf[4..12].try_into().unwrap())
        },
        193
    );
    client_opener.open(&buf[..n]).unwrap();
    assert_eq!(pongs, 64);
}

#[test]
fn feedback_handoff_is_bounded_and_preserves_receipt_time_when_media_is_stalled() {
    let client = socket();
    let host = host(&client);
    let target = host.local_addr().unwrap();
    let packets = PacketSender::new(host.sender(), Sealer::plain());
    let now = Arc::new(AtomicU64::new(42));
    let receipt_clock = now.clone();
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        Opener::plain(),
        packets,
        config(),
        Arc::new(AtomicBool::new(false)),
        move || receipt_clock.load(Ordering::Relaxed),
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    let mut sealer = Sealer::plain();
    let mut body = Vec::new();
    for sequence in 1..=20 {
        wire::feedback::Message::Report(wire::feedback::Report {
            probe: wire::feedback::Probe { epoch: 7, sequence },
            window_us: 500_000,
            sample: wire::feedback::Sample::default(),
        })
        .encode(&mut body);
        send(&client, target, &mut sealer, Kind::Feedback, &body);
    }
    event(&client, target, &mut sealer, InputEvent::Reset);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    now.store(999, Ordering::Relaxed);
    let mut reports = Vec::new();
    assert!(ingress.poll(&mut reports).is_none());
    assert_eq!(reports.len(), MAX_PENDING_REPORTS);
    assert_eq!(
        reports
            .iter()
            .map(|r| r.report.probe.sequence)
            .collect::<Vec<_>>(),
        (13..=20).collect::<Vec<_>>()
    );
    assert!(reports.iter().all(|r| r.received_us == 42));
    let outcome = ingress.shutdown().unwrap();
    assert_eq!(outcome.counters.feedback_enqueued, 20);
    assert_eq!(outcome.counters.feedback_overflow_dropped, 12);
    assert_eq!(
        outcome.counters.feedback_pending_high_water,
        MAX_PENDING_REPORTS
    );
}

#[test]
fn adapter_errors_and_unsupported_input_are_counted_and_shutdown_still_resets() {
    for unsupported in [false, true] {
        let client = socket();
        let host = host(&client);
        let target = host.local_addr().unwrap();
        let packets = PacketSender::new(host.sender(), Sealer::plain());
        let (tx, rx) = mpsc::channel();
        let ingress = HostIngress::spawn(
            host,
            Opener::plain(),
            packets,
            config(),
            Arc::new(AtomicBool::new(false)),
            || 0,
            move |event| {
                tx.send(event).unwrap();
                if unsupported {
                    Ok(InputDisposition::Unsupported)
                } else {
                    Err(io::Error::other("fixture sink"))
                }
            },
        )
        .unwrap();
        event(
            &client,
            target,
            &mut Sealer::plain(),
            InputEvent::Pointer { x: 1, y: 2 },
        );
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let outcome = ingress.shutdown().unwrap();
        assert!(matches!(outcome.end, EndReason::Stopped));
        assert_eq!(outcome.counters.input_received, 1);
        assert_eq!(outcome.counters.sink_applied, 0);
        assert_eq!(outcome.counters.sink_unsupported, u64::from(unsupported));
        assert_eq!(outcome.counters.sink_errors, u64::from(!unsupported));
        assert_eq!(outcome.counters.final_reset_attempts, 1);
        assert_eq!(outcome.counters.final_reset_errors, u64::from(!unsupported));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            InputEvent::Reset
        );
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }
}

#[test]
fn drop_joins_the_worker_and_attempts_a_final_reset_after_adapter_error() {
    let client = socket();
    let host = host(&client);
    let target = host.local_addr().unwrap();
    let packets = PacketSender::new(host.sender(), Sealer::plain());
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        Opener::plain(),
        packets,
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Err(io::Error::other("fixture sink"))
        },
    )
    .unwrap();
    event(
        &client,
        target,
        &mut Sealer::plain(),
        InputEvent::Pointer { x: 1, y: 2 },
    );
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        InputEvent::Pointer { .. }
    ));
    drop(ingress);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        InputEvent::Reset
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap_err(),
        mpsc::RecvTimeoutError::Disconnected
    );
}

#[test]
fn same_peer_hello_requests_idr_without_ending_the_session() {
    let client = socket();
    let host = host(&client);
    let target = host.local_addr().unwrap();
    let packets = PacketSender::new(host.sender(), Sealer::plain());
    let idr = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        Opener::plain(),
        packets,
        config(),
        idr.clone(),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    let mut sealer = Sealer::plain();
    control(
        &client,
        target,
        &mut sealer,
        control::Msg::Hello {
            v: 1,
            fps: 60,
            bitrate: 6_000_000,
            parity: 8,
            display: None,
            width: None,
            height: None,
            audio_mode: None,
            virtual_display_mode: None,
            virtual_displays: None,
            codecs: None,
            input_only: None,
        },
    );
    let input = InputEvent::Pointer { x: 3, y: 4 };
    event(&client, target, &mut sealer, input);
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), input);
    assert!(idr.load(Ordering::Relaxed));
    let outcome = ingress.shutdown().unwrap();
    assert!(matches!(outcome.end, EndReason::Stopped));
    assert_eq!(outcome.transport.peer(), Some(client.local_addr().unwrap()));
}

#[test]
fn moved_receive_loss_state_preserves_exact_injected_packet_accounting() {
    let client = socket();
    let mut host = host(&client);
    host.configure_loss(0, 250);
    let target = host.local_addr().unwrap();
    let packets = PacketSender::new(host.sender(), Sealer::plain());
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host,
        Opener::plain(),
        packets,
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        move |event| {
            tx.send(event).unwrap();
            Ok(InputDisposition::Applied)
        },
    )
    .unwrap();
    let mut loss = LossInjector::new(250, 17);
    let mut injected = 0;
    let mut sealer = Sealer::plain();
    for _ in 0..80 {
        event(
            &client,
            target,
            &mut sealer,
            InputEvent::Pointer { x: 1, y: 2 },
        );
        if loss.drop() {
            injected += 1;
        } else {
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    }
    let outcome = ingress.shutdown().unwrap();
    let counters = outcome.transport.counters();
    assert_eq!(counters.recv_socket_packets, 80);
    assert_eq!(counters.recv_injected_packets, injected);
    assert_eq!(outcome.counters.input_received, 80 - injected);
    assert_eq!(outcome.counters.final_reset_attempts, 1);
}

#[test]
fn control_events_deliver_from_peer_only_and_ignore_foreign_senders() {
    use session::host_ingress::HostControlEvent;
    let client = socket();
    let foreign = socket();
    let host_tp = host(&client);
    let target = host_tp.local_addr().unwrap();
    let packets = PacketSender::new(host_tp.sender(), Sealer::plain());
    let ingress = HostIngress::spawn(
        host_tp,
        Opener::plain(),
        packets,
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        |_| Ok(InputDisposition::Applied),
    )
    .unwrap();
    let mut foreign_sealer = Sealer::plain();
    for msg in [
        control::Msg::SelectDisplay {
            v: 1,
            name: "FOREIGN".into(),
        },
        control::Msg::SetResolution {
            v: 1,
            w: 800,
            h: 600,
            scale: None,
        },
        control::Msg::ClipboardChunk {
            v: 1,
            id: 9,
            idx: 0,
            total: 1,
            data: "bad".into(),
        },
    ] {
        control(&foreign, target, &mut foreign_sealer, msg);
    }

    let mut client_sealer = Sealer::plain();
    let expected = [
        control::Msg::SelectDisplay {
            v: 1,
            name: "DP-3".into(),
        },
        control::Msg::SetResolution {
            v: 1,
            w: 1920,
            h: 1080,
            scale: Some(175),
        },
        control::Msg::ClipboardChunk {
            v: 1,
            id: 1,
            idx: 0,
            total: 1,
            data: "ok".into(),
        },
        control::Msg::ClipboardAck { v: 1, id: 2 },
        control::Msg::SetCaptureCursor {
            v: 1,
            enabled: true,
        },
        control::Msg::SetCaptureCursor {
            v: 1,
            enabled: false,
        },
    ];
    for msg in expected {
        control(&client, target, &mut client_sealer, msg);
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut got = Vec::new();
    while got.len() < 6 && std::time::Instant::now() < deadline {
        ingress.drain_control(&mut got);
        if got.len() < 6 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_eq!(
        got,
        vec![
            HostControlEvent::SelectDisplay {
                name: "DP-3".into(),
            },
            HostControlEvent::SetResolution {
                w: 1920,
                h: 1080,
                scale: Some(175),
            },
            HostControlEvent::ClipboardChunk {
                id: 1,
                idx: 0,
                total: 1,
                data: "ok".into(),
            },
            HostControlEvent::ClipboardAck { id: 2 },
            HostControlEvent::SetCaptureCursor { enabled: true },
            HostControlEvent::SetCaptureCursor { enabled: false },
        ]
    );
    let _ = ingress.shutdown().unwrap();
}

#[test]
fn blocked_os_injection_acknowledges_without_wedging_subsequent_clicks() {
    use wire::input::{MouseButton, ReliableInput};

    let client = socket();
    let host_tp = host(&client);
    let target = host_tp.local_addr().unwrap();
    let packets = PacketSender::new(host_tp.sender(), Sealer::plain());
    let blocked = Arc::new(AtomicBool::new(true));
    let blocked_sink = blocked.clone();
    let (tx, rx) = mpsc::channel();
    let ingress = HostIngress::spawn(
        host_tp,
        Opener::plain(),
        packets,
        config(),
        Arc::new(AtomicBool::new(false)),
        || 0,
        move |event| {
            if event != InputEvent::Reset && blocked_sink.load(Ordering::Acquire) {
                Ok(InputDisposition::Blocked)
            } else {
                tx.send(event).unwrap();
                Ok(InputDisposition::Applied)
            }
        },
    )
    .unwrap();

    let mut sealer = Sealer::plain();
    let mut opener = Opener::plain();
    let down = InputEvent::Button {
        button: MouseButton::Left,
        pressed: true,
    };
    let up = InputEvent::Button {
        button: MouseButton::Left,
        pressed: false,
    };
    let send_transition = |seq: u64, ev: InputEvent, sealer: &mut Sealer| {
        let body = ReliableInput::Transition { seq, event: ev }
            .encode()
            .unwrap();
        send(&client, target, sealer, Kind::Input, &body);
    };
    let mut recv_ack = || -> u64 {
        let mut buf = [0u8; 256];
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if let Ok((n, _)) = client.recv_from(&mut buf) {
                if let Ok((Kind::Input, body)) = opener.open(&buf[..n]) {
                    if let Some(ReliableInput::Ack { through }) = ReliableInput::decode(&body) {
                        return through;
                    }
                }
            }
        }
        panic!("timed out waiting for reliable input ack");
    };

    send_transition(1, down, &mut sealer);
    assert_eq!(recv_ack(), 1);
    send_transition(2, up, &mut sealer);
    assert_eq!(recv_ack(), 2);
    assert!(rx.try_recv().is_err());

    blocked.store(false, Ordering::Release);
    send_transition(3, down, &mut sealer);
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), down);
    assert_eq!(recv_ack(), 3);
    send_transition(4, up, &mut sealer);
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), up);
    assert_eq!(recv_ack(), 4);

    control(
        &client,
        target,
        &mut sealer,
        control::Msg::Close {
            reason: "done".into(),
        },
    );
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        InputEvent::Reset
    );
    let outcome = ingress.shutdown().unwrap();
    assert_eq!(outcome.counters.sink_blocked, 2);
    assert_eq!(outcome.counters.sink_applied, 2);
    assert_eq!(outcome.counters.sink_errors, 0);
}

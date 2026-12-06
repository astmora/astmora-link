//! host_handshake 的 Ping 探测分支回环验证。

use session::control;
use session::{host_handshake, Transport, UdpTransport};
use std::time::Duration;
use wire::{Kind, Opener, Sealer};

#[test]
fn handshake_reports_host_120fps_without_silently_using_client_default() {
    let mut host = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
    let mut client = UdpTransport::connect(host.local_addr().unwrap(), 2).unwrap();
    let handle = std::thread::spawn(move || {
        host_handshake(
            &mut host,
            &mut Opener::plain(),
            &mut Sealer::plain(),
            120,
            50_000_000,
            8,
            (1920, 1080),
            Duration::from_secs(3),
        )
        .unwrap()
    });
    let config = session::client_handshake(
        &mut client,
        &mut Sealer::plain(),
        &mut Opener::plain(),
        &control::Msg::Hello {
            v: 1,
            fps: 60,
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
        Duration::from_secs(3),
    )
    .unwrap();
    assert!(matches!(
        config,
        control::Msg::Config {
            fps: 120,
            w: 1920,
            h: 1080,
            ..
        }
    ));
    handle.join().unwrap();
}

#[test]
fn handshake_answers_ping_without_session() {
    let mut host_tp = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
    let port = host_tp.local_addr().unwrap().port();
    let mut client =
        UdpTransport::connect(format!("127.0.0.1:{port}").parse().unwrap(), 2).unwrap();

    // host 握手等待在独立线程（30s 超时）
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut sealer = Sealer::plain();
        let mut opener = Opener::plain();
        let r = host_handshake(
            &mut host_tp,
            &mut opener,
            &mut sealer,
            60,
            1_000_000,
            8,
            (1920, 1080),
            Duration::from_secs(3),
        );
        let _ = tx.send(());
        r
    });

    // client 发 Ping
    let mut sealer = Sealer::plain();
    let mut pkt = Vec::new();
    sealer.seal(
        Kind::Control,
        &control::encode(&control::Msg::Ping { v: 1 }),
        &mut pkt,
    );
    client.send_packet(&pkt).unwrap();

    // 应收到 Pong（而非 CONFIG/无响应）
    let mut rbuf = vec![0u8; 1024];
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut got_pong = false;
    while std::time::Instant::now() < deadline {
        if let Ok(n) = client.recv_packet(&mut rbuf) {
            let mut opener = Opener::plain();
            if let Ok((kind, body)) = opener.open(&rbuf[..n]) {
                if kind == Kind::Control
                    && matches!(control::decode(&body), Some(control::Msg::Pong { .. }))
                {
                    got_pong = true;
                    break;
                }
            }
        }
    }
    assert!(got_pong, "握手期应对 Ping 回 Pong");
    // 握手线程仍在等待（未建会话）
    assert!(rx.try_recv().is_err(), "Ping 不应触发会话建立");
    drop(rx);
    let _ = handle.join();
}

#[test]
fn audio_mode_round_trips_and_cycles() {
    use control::AudioMode;

    assert_eq!(AudioMode::default(), AudioMode::Viewer);
    assert_eq!(AudioMode::parse_cli("viewer").unwrap(), AudioMode::Viewer);
    assert_eq!(AudioMode::parse_cli("HOST").unwrap(), AudioMode::Host);
    assert_eq!(AudioMode::parse_cli("both").unwrap(), AudioMode::Both);
    assert!(AudioMode::parse_cli("invalid").is_err());

    assert_eq!(AudioMode::Viewer.next(), AudioMode::Host);
    assert_eq!(AudioMode::Host.next(), AudioMode::Both);
    assert_eq!(AudioMode::Both.next(), AudioMode::Viewer);
    assert!(AudioMode::Viewer.streams_to_viewer());
    assert!(!AudioMode::Host.streams_to_viewer());
    assert!(AudioMode::Both.streams_to_viewer());

    for mode in [AudioMode::Viewer, AudioMode::Host, AudioMode::Both] {
        let msg = control::Msg::SetAudioMode { v: 1, mode };
        let decoded = control::decode(&control::encode(&msg)).unwrap();
        assert_eq!(decoded, msg);
    }

    let legacy_hello = br#"{"t":"hello","v":1,"fps":60,"bitrate":32000000,"parity":8}"#;
    assert_eq!(
        control::decode(legacy_hello).unwrap(),
        control::Msg::Hello {
            v: 1,
            fps: 60,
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
        }
    );
}

#[test]
fn virtual_display_mode_parses_and_hello_round_trips() {
    use control::VirtualDisplayMode;

    assert_eq!(VirtualDisplayMode::default(), VirtualDisplayMode::Off);
    assert!(!VirtualDisplayMode::Off.is_enabled());
    assert!(VirtualDisplayMode::Extend.is_enabled());
    assert!(VirtualDisplayMode::Exclusive.is_enabled());

    assert_eq!(
        VirtualDisplayMode::parse_cli("off").unwrap(),
        VirtualDisplayMode::Off
    );
    assert_eq!(
        VirtualDisplayMode::parse_cli("keep").unwrap(),
        VirtualDisplayMode::Off
    );
    assert_eq!(
        VirtualDisplayMode::parse_cli("extend").unwrap(),
        VirtualDisplayMode::Extend
    );
    assert_eq!(
        VirtualDisplayMode::parse_cli("extend_virtual").unwrap(),
        VirtualDisplayMode::Extend
    );
    assert_eq!(
        VirtualDisplayMode::parse_cli("EXCLUSIVE").unwrap(),
        VirtualDisplayMode::Exclusive
    );
    assert_eq!(
        VirtualDisplayMode::parse_cli("exclusive_virtual").unwrap(),
        VirtualDisplayMode::Exclusive
    );
    assert_eq!(
        VirtualDisplayMode::parse_cli("privacy").unwrap(),
        VirtualDisplayMode::Exclusive
    );
    assert!(VirtualDisplayMode::parse_cli("bogus").is_err());

    let msg = control::Msg::Hello {
        v: 1,
        fps: 60,
        bitrate: 32_000_000,
        parity: 8,
        display: Some("@1".into()),
        width: Some(1920),
        height: Some(1080),
        audio_mode: Some(control::AudioMode::Viewer),
        virtual_display_mode: Some(VirtualDisplayMode::Exclusive),
        virtual_displays: Some(2),
        codecs: None,
        input_only: None,
    };
    let encoded = control::encode(&msg);
    assert_eq!(control::decode(&encoded).unwrap(), msg);

    let input_only_msg = control::Msg::Hello {
        v: 1,
        fps: 60,
        bitrate: 500_000,
        parity: 0,
        display: None,
        width: None,
        height: None,
        audio_mode: Some(control::AudioMode::Host),
        virtual_display_mode: None,
        virtual_displays: None,
        codecs: None,
        input_only: Some(true),
    };
    let encoded_io = control::encode(&input_only_msg);
    assert!(std::str::from_utf8(&encoded_io)
        .unwrap()
        .contains("\"input_only\":true"));
    assert_eq!(control::decode(&encoded_io).unwrap(), input_only_msg);
}

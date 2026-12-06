//! Actual UDP/crypto, explicit simulated monotonic clocks for deterministic windows.
use session::{
    feedback::{HostFeedback, ReceiverFeedback},
    Transport, UdpTransport,
};
use std::time::Duration;
use wire::{
    feedback::{Message, Sample},
    video::Assembler,
    Kind, Opener, Sealer,
};

fn exchange(
    sender: &mut UdpTransport,
    receiver: &mut UdpTransport,
    sealer: &mut Sealer,
    opener: &mut Opener,
    message: Message,
) -> Message {
    let mut body = Vec::new();
    let mut packet = Vec::new();
    message.encode(&mut body);
    sealer.seal(Kind::Feedback, &body, &mut packet);
    sender.send_packet(&packet).unwrap();
    let mut buf = [0u8; 2048];
    let n = receiver.recv_packet(&mut buf).unwrap();
    let (kind, body) = opener.open(&buf[..n]).unwrap();
    assert_eq!(kind, Kind::Feedback);
    Message::decode(&body).unwrap()
}

#[test]
fn adaptive_bitrate_accepts_udp_queue_delay_above_500ms_in_plaintext_and_aes() {
    use session::adaptive_bitrate::{AdaptiveBitrate, Reason};
    for encrypted in [false, true] {
        let mut host = UdpTransport::bind_local("127.0.0.1:0", 8).unwrap();
        let mut viewer = UdpTransport::connect(host.local_addr().unwrap(), 9).unwrap();
        host.learn_peer(([127, 0, 0, 1], viewer.local_addr().unwrap().port()).into());
        host.set_read_timeout(Duration::from_millis(100)).unwrap();
        viewer.set_read_timeout(Duration::from_millis(100)).unwrap();
        let host_addr = host.local_addr().unwrap();
        let viewer_addr = viewer.local_addr().unwrap();
        let mut hs = if encrypted {
            Sealer::aes([7; 32])
        } else {
            Sealer::plain()
        };
        let mut vs = if encrypted {
            Sealer::aes([7; 32])
        } else {
            Sealer::plain()
        };
        let mut ho = hs
            .crypto_prefix()
            .map_or_else(Opener::plain, |p| Opener::aes([7; 32], p));
        let mut vo = vs
            .crypto_prefix()
            .map_or_else(Opener::plain, |p| Opener::aes([7; 32], p));
        let mut feedback = HostFeedback::new(81);
        let mut receiver = ReceiverFeedback::default();
        let mut abr = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        let mut sample = Sample::default();
        let probe = feedback.probe_due(1_500_000).unwrap();
        assert!(receiver.observe(probe, 9_000_000, sample).is_none());
        for (i, rtt) in [10_000, 700_000, 1_300_000].into_iter().enumerate() {
            let sent_us = 2_000_000 + i as u64 * 500_000;
            let probe = feedback.probe_due(sent_us).unwrap();
            let Message::Probe(probe) = exchange(
                &mut host,
                &mut viewer,
                &mut hs,
                &mut ho,
                Message::Probe(probe),
            ) else {
                panic!("probe")
            };
            sample.assembled_aus += 16;
            sample.decoded_frames += 16;
            let report = receiver
                .observe(probe, 9_500_000 + i as u64 * 500_000, sample)
                .unwrap();
            let Message::Report(report) = exchange(
                &mut viewer,
                &mut host,
                &mut vs,
                &mut vo,
                Message::Report(report),
            ) else {
                panic!("report")
            };
            let accepted = feedback.accept(report, sent_us + rtt).unwrap();
            assert_eq!(accepted.probe_round_trip_us, rtt);
            assert!(feedback.accept(report, sent_us + rtt).is_none());
            let decision = abr.observe(accepted, sent_us + rtt);
            if i < 2 {
                assert!(decision.is_none());
            } else {
                let decision = decision.expect("sustained RTT inflation survives late UDP reports");
                assert_eq!(decision.reason, Reason::QueueDelay);
                assert_eq!(decision.target_bps, 6_000_000);
                assert_eq!(abr.current_bps, 8_000_000);
                abr.finish(decision, sent_us + rtt, Some(false));
                assert_eq!(abr.current_bps, 6_000_000);
            }
        }
        drop(host);
        drop(viewer);
        drop(std::net::UdpSocket::bind(host_addr).unwrap());
        drop(std::net::UdpSocket::bind(viewer_addr).unwrap());
    }
}

#[test]
fn adaptive_bitrate_uses_real_udp_au_holes_and_ignores_lost_feedback() {
    use session::adaptive_bitrate::AdaptiveBitrate;
    for round in 1..=3 {
        let mut host = UdpTransport::bind_local("127.0.0.1:0", round).unwrap();
        let mut viewer = UdpTransport::connect(host.local_addr().unwrap(), round + 3).unwrap();
        host.learn_peer(([127, 0, 0, 1], viewer.local_addr().unwrap().port()).into());
        host.set_read_timeout(Duration::from_millis(20)).unwrap();
        let host_addr = host.local_addr().unwrap();
        let viewer_addr = viewer.local_addr().unwrap();
        let mut hs = if round == 2 {
            Sealer::aes([7; 32])
        } else {
            Sealer::plain()
        };
        let mut vs = if round == 2 {
            Sealer::aes([7; 32])
        } else {
            Sealer::plain()
        };
        let mut ho = hs
            .crypto_prefix()
            .map_or_else(Opener::plain, |p| Opener::aes([7; 32], p));
        let mut vo = vs
            .crypto_prefix()
            .map_or_else(Opener::plain, |p| Opener::aes([7; 32], p));
        let mut feedback = HostFeedback::new(80 + round);
        let mut receiver = ReceiverFeedback::default();
        let mut abr = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        let mut assembler = Assembler::new();
        let mut fec = wire::fec::FecCodec::new();
        let mut sample = Sample::default();
        let mut id = 0u64;
        let mut buffer = [0u8; 2048];
        let mut packet = Vec::new();
        let mut parts = Vec::new();
        let first = feedback.probe_due(0).unwrap();
        let Message::Probe(first) = exchange(
            &mut host,
            &mut viewer,
            &mut hs,
            &mut ho,
            Message::Probe(first),
        ) else {
            panic!("probe");
        };
        assert!(receiver.observe(first, 9_000_000, sample).is_none());
        for window in 1..=11u64 {
            for frame in 0..30 {
                let drop_au = (window == 3 || window == 4) && frame % 10 == 5;
                host.configure_loss(if drop_au { 1000 } else { 0 }, 0);
                wire::video::packetize(
                    &vec![9; 3000],
                    id.try_into().unwrap(),
                    id,
                    id == 0,
                    0,
                    0,
                    &mut fec,
                    &mut parts,
                )
                .unwrap();
                for part in &parts {
                    hs.seal(Kind::Video, part, &mut packet);
                    host.send_packet(&packet).unwrap();
                    if drop_au {
                        continue;
                    }
                    let n = viewer.recv_packet(&mut buffer).unwrap();
                    let (kind, body) = ho.open(&buffer[..n]).unwrap();
                    assert_eq!(kind, Kind::Video);
                    sample.video_packets += 1;
                    sample.video_bytes += n as u64;
                    assembler.push(&body).unwrap();
                }
                id += 1;
            }
            host.configure_loss(0, 0);
            let counters = assembler.counters();
            sample.assembled_aus = counters.assembled_aus;
            sample.abandoned_aus = counters.abandoned_aus;
            sample.unseen_aus = counters.unseen_aus;
            // This fixture has no codec; model successful decode of complete AUs only.
            sample.decoded_frames = sample.assembled_aus;
            let now = window * 500_000;
            let probe = feedback.probe_due(now).unwrap();
            let Message::Probe(probe) = exchange(
                &mut host,
                &mut viewer,
                &mut hs,
                &mut ho,
                Message::Probe(probe),
            ) else {
                panic!("probe");
            };
            let report = receiver.observe(probe, 9_000_000 + now, sample).unwrap();
            if window == 5 {
                viewer.configure_loss(1000, 0);
                let mut body = Vec::new();
                Message::Report(report).encode(&mut body);
                vs.seal(Kind::Feedback, &body, &mut packet);
                viewer.send_packet(&packet).unwrap();
                assert!(host.recv_packet(&mut buffer).is_err());
                viewer.configure_loss(0, 0);
                continue;
            }
            let Message::Report(report) = exchange(
                &mut viewer,
                &mut host,
                &mut vs,
                &mut vo,
                Message::Report(report),
            ) else {
                panic!("report");
            };
            let accepted = feedback.accept(report, now + 1_000).unwrap();
            assert!(feedback.accept(report, now + 1_001).is_none());
            if let Some(decision) = abr.observe(accepted, now + 1_000) {
                assert!(
                    window == 4 || window == 11,
                    "unexpected decision at window {window}"
                );
                assert_eq!(
                    decision.target_bps,
                    if window == 4 { 6_000_000 } else { 6_300_000 }
                );
                // Deterministic actuator acknowledgement; hardware is probed separately.
                abr.finish(decision, now + 1_000, Some(window == 4));
            }
        }
        assert_eq!(assembler.counters().unseen_aus, 6);
        let expected_shards_per_au = 3000usize.div_ceil(wire::video::DEFAULT_SHARD_PAYLOAD) as u64;
        assert_eq!(
            host.counters().send_injected_packets,
            6 * expected_shards_per_au
        );
        assert_eq!(viewer.counters().send_injected_packets, 1);
        assert_eq!(abr.applied_updates, 2);
        assert_eq!(abr.current_bps, 6_300_000);
        assert_eq!(abr.observations, 10);
        let trace = metrics::TraceLog::new(1);
        trace
            .set_network_with_feedback_and_bitrate(
                host.counters(),
                metrics::MediaCounters::default(),
                Some(assembler.counters()),
                None::<()>,
                Some(&abr),
            )
            .unwrap();
        drop(host);
        drop(viewer);
        let release_host = std::net::UdpSocket::bind(host_addr).unwrap();
        let release_viewer = std::net::UdpSocket::bind(viewer_addr).unwrap();
        drop(release_host);
        drop(release_viewer);
    }
}

#[test]
fn three_round_feedback_udp_loss_replay_and_session_isolation() {
    for round in 1..=3 {
        let encrypted = round == 2;
        let mut host = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
        let mut viewer = UdpTransport::connect(host.local_addr().unwrap(), 2).unwrap();
        host.learn_peer(([127, 0, 0, 1], viewer.local_addr().unwrap().port()).into());
        host.set_read_timeout(Duration::from_millis(20)).unwrap();
        let mut hs = if encrypted {
            Sealer::aes([7; 32])
        } else {
            Sealer::plain()
        };
        let mut vs = if encrypted {
            Sealer::aes([7; 32])
        } else {
            Sealer::plain()
        };
        let mut ho = hs
            .crypto_prefix()
            .map_or_else(Opener::plain, |p| Opener::aes([7; 32], p));
        let mut vo = vs
            .crypto_prefix()
            .map_or_else(Opener::plain, |p| Opener::aes([7; 32], p));
        // ho opens host-sent packets, vo opens viewer-sent packets.
        let mut h = HostFeedback::new(round);
        let mut v = ReceiverFeedback::default();
        let first = h.probe_due(0).unwrap();
        let Message::Probe(p) = exchange(
            &mut host,
            &mut viewer,
            &mut hs,
            &mut ho,
            Message::Probe(first),
        ) else {
            panic!("probe")
        };
        assert!(v.observe(p, 9_000_000, Sample::default()).is_none());

        // Exercise receiver cumulative sampling from a real delivered MDS2 AU.
        let mut asm = Assembler::new();
        let mut fec = wire::fec::FecCodec::new();
        let mut sample = Sample::default();
        let mut parts = Vec::new();
        wire::video::packetize(&vec![9; 3000], 0, 0, true, 2, 0, &mut fec, &mut parts).unwrap();
        for (idx, body) in parts.iter().enumerate() {
            if idx == 0 {
                continue;
            } // deterministic shard omission within FEC budget
            let mut packet = Vec::new();
            hs.seal(Kind::Video, body, &mut packet);
            host.send_packet(&packet).unwrap();
            let mut buf = [0; 2048];
            let n = viewer.recv_packet(&mut buf).unwrap();
            let (kind, body) = ho.open(&buf[..n]).unwrap();
            assert_eq!(kind, Kind::Video);
            sample.video_packets += 1;
            sample.video_bytes += n as u64;
            asm.push(&body).unwrap();
        }
        let c = asm.counters();
        sample.assembled_aus = c.assembled_aus;
        sample.fec_recovered_aus = c.fec_recovered_aus;
        assert_eq!(sample.fec_recovered_aus, 1);
        let second = h.probe_due(500_000).unwrap();
        let Message::Probe(p) = exchange(
            &mut host,
            &mut viewer,
            &mut hs,
            &mut ho,
            Message::Probe(second),
        ) else {
            panic!("probe")
        };
        let lost = v.observe(p, 9_500_000, sample).unwrap();
        // Injection returns API success, but host never sees or accepts the report.
        viewer.configure_loss(1000, 0);
        let mut body = Vec::new();
        let mut packet = Vec::new();
        Message::Report(lost).encode(&mut body);
        vs.seal(Kind::Feedback, &body, &mut packet);
        viewer.send_packet(&packet).unwrap();
        let error = host.recv_packet(&mut [0; 2048]).unwrap_err();
        assert!(matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ));
        assert_eq!(viewer.counters().send_injected_packets, 1);
        viewer.configure_loss(0, 0);
        wire::video::packetize(&vec![8; 3000], 1, 1, false, 2, 0, &mut fec, &mut parts).unwrap();
        for body in parts.iter().skip(1) {
            hs.seal(Kind::Video, body, &mut packet);
            host.send_packet(&packet).unwrap();
            let mut buf = [0; 2048];
            let n = viewer.recv_packet(&mut buf).unwrap();
            let (kind, body) = ho.open(&buf[..n]).unwrap();
            assert_eq!(kind, Kind::Video);
            sample.video_packets += 1;
            sample.video_bytes += n as u64;
            asm.push(&body).unwrap();
        }
        let c = asm.counters();
        sample.assembled_aus = c.assembled_aus;
        sample.fec_recovered_aus = c.fec_recovered_aus;
        let third = h.probe_due(1_000_000).unwrap();
        let Message::Probe(p) = exchange(
            &mut host,
            &mut viewer,
            &mut hs,
            &mut ho,
            Message::Probe(third),
        ) else {
            panic!("probe")
        };
        let report = v.observe(p, 10_000_000, sample).unwrap();
        // Only the second AU appears, not a double-sized window after lost feedback.
        let expected_delivered =
            (3000usize.div_ceil(wire::video::DEFAULT_SHARD_PAYLOAD) + 2 - 1) as u64;
        let wire_packet_len =
            (12 + wire::video::VIDEO_HEADER_LEN + wire::video::DEFAULT_SHARD_PAYLOAD) as u64;
        assert_eq!(report.sample.video_packets, expected_delivered);
        assert_eq!(
            report.sample.video_bytes,
            expected_delivered * (wire_packet_len + if encrypted { 16 } else { 0 })
        );
        assert_eq!(report.sample.assembled_aus, 1);
        assert_eq!(report.sample.fec_recovered_aus, 1);
        let Message::Report(received) = exchange(
            &mut viewer,
            &mut host,
            &mut vs,
            &mut vo,
            Message::Report(report),
        ) else {
            panic!("report")
        };
        let accepted = h.accept(received, 1_010_000).unwrap();
        let Message::Report(duplicate) = exchange(
            &mut viewer,
            &mut host,
            &mut vs,
            &mut vo,
            Message::Report(report),
        ) else {
            panic!("report")
        };
        assert!(h.accept(duplicate, 1_020_000).is_none());
        // Late report from an older issued probe is rejected after newer acceptance.
        assert!(h.accept(lost, 1_030_000).is_none());
        assert!(HostFeedback::new(round + 10)
            .accept(report, 1_040_000)
            .is_none());
        let trace = metrics::TraceLog::new(4);
        trace
            .set_network_with_feedback(
                host.counters(),
                metrics::MediaCounters::default(),
                Some(c),
                Some([accepted]),
            )
            .unwrap();
        let host_addr = host.local_addr().unwrap();
        let viewer_addr = viewer.local_addr().unwrap();
        drop(host);
        drop(viewer);
        drop(std::net::UdpSocket::bind(host_addr).unwrap());
        drop(std::net::UdpSocket::bind(viewer_addr).unwrap());
    }
}

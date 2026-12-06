//! Deterministic shard omissions over real UDP, no codec or display required.
use metrics::{MediaCounters, TraceLog};
use session::{Transport, UdpTransport};
use std::time::Duration;
use wire::{
    fec::FecCodec,
    video::{self, Assembler},
    Kind, Opener, Sealer,
};

#[test]
fn video_accounting_over_udp_three_rounds() {
    for _round in 1..=3 {
        let mut receiver = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
        receiver
            .set_read_timeout(Duration::from_millis(100))
            .unwrap();
        let mut sender = UdpTransport::connect(receiver.local_addr().unwrap(), 2).unwrap();
        sender.reset_counters();
        receiver.reset_counters();
        let mut host_media = MediaCounters::default();
        let mut viewer_media = MediaCounters::default();
        let mut fec = FecCodec::new();
        let mut sealer = Sealer::plain();
        let mut opener = Opener::plain();
        let mut asm = Assembler::new();
        let mut packet = Vec::new();
        let mut rbuf = [0u8; 2048];
        for id in 0..6 {
            let mut shards = Vec::new();
            video::packetize(
                &vec![7; 3000],
                id,
                id as u64,
                id == 0 || id == 4,
                2,
                1200,
                &mut fec,
                &mut shards,
            )
            .unwrap();
            host_media.encoded_aus += 1;
            host_media.encoded_bytes += 3000;
            for (idx, shard) in shards.iter().enumerate() {
                if idx < 3 {
                    host_media.packetized_data_bytes += shard.len() as u64;
                } else {
                    host_media.packetized_parity_bytes += shard.len() as u64;
                }
                let omit = match id {
                    1 => true,         // whole AU missing
                    2 => idx == 0,     // within FEC budget, but previous reference missing
                    3 | 5 => idx != 0, // one abandoned AU and one unfinished tail
                    _ => false,
                };
                if omit {
                    continue;
                }
                sealer.seal(Kind::Video, shard, &mut packet);
                sender.send_packet(&packet).unwrap();
                let n = receiver.recv_packet(&mut rbuf).unwrap();
                viewer_media.video_received_packets += 1;
                viewer_media.video_received_bytes += n as u64;
                let (kind, body) = opener.open(&rbuf[..n]).unwrap();
                assert_eq!(kind, Kind::Video);
                if asm.push(&body).unwrap().is_some() && asm.needs_idr() {
                    viewer_media.skipped_waiting_idr_aus += 1;
                }
            }
        }
        let c = asm.counters();
        assert_eq!(c.started_aus, 5);
        assert_eq!(c.assembled_aus, 3);
        assert_eq!(c.assembled_bytes, 9000);
        assert_eq!(c.fec_recovered_aus, 1);
        assert_eq!(c.fec_recovered_data_shards, 1);
        assert_eq!(c.unseen_aus, 1);
        assert_eq!(c.abandoned_aus, 1);
        assert_eq!(c.abandoned_missing_data_shards, 2);
        assert_eq!(c.pending_aus, 1);
        assert_eq!(c.pending_missing_data_shards, 2);
        assert_eq!(c.after_completion_or_late_shards, 5);
        assert_eq!(viewer_media.skipped_waiting_idr_aus, 1);
        assert_eq!(sender.counters().send_submitted_packets, 16);
        assert_eq!(receiver.counters().recv_delivered_packets, 16);
        assert_eq!(sender.counters().send_submitted_bytes, 16 * 1236);
        let host = TraceLog::new(32);
        host.set_network(sender.counters(), host_media, None::<()>)
            .unwrap();
        let viewer = TraceLog::new(32);
        viewer
            .set_network(receiver.counters(), viewer_media, Some(c))
            .unwrap();
        drop(sender);
        let released = receiver.local_addr().unwrap();
        drop(receiver);
        // Validate the temporary receiver port is released after every round.
        drop(std::net::UdpSocket::bind(released).unwrap());
    }
}

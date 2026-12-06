use wire::{
    fec::FecCodec,
    video::{self, Assembler},
};

#[test]
fn changing_shapes_and_cache_eviction_preserve_reordered_loss_recovery() {
    let mut fec = FecCodec::new();
    let mut assembler = Assembler::new();
    let mut packets = Vec::new();
    // More than 16 encoder shapes, followed by revisits after LRU eviction.
    let shapes = (1..=21)
        .chain(1..=21)
        .map(|k| (k, [0, 1, 2, 8, 32][k % 5]))
        .chain([(223, 32), (1, 8), (223, 32)]);
    let mut recovered_aus = 0;
    for (frame, (k, m)) in shapes.enumerate() {
        let au: Vec<_> = (0..k * 64 - 17)
            .map(|i| ((i * 31 + frame * 17) % 251) as u8)
            .collect();
        let pts = frame as u64 * 8333;
        video::packetize(
            &au,
            frame as u32,
            pts,
            frame == 0,
            m as u8,
            64,
            &mut fec,
            &mut packets,
        )
        .unwrap();
        assert_eq!(packets.len(), k + m);
        let losses = m.min(k);
        let mut assembled = None;
        // Deterministic scattered data loss within budget, parity first.
        for idx in (0..packets.len()).rev() {
            if idx < k && idx * losses % k < losses {
                continue;
            }
            if let Some(output) = assembler.push(&packets[idx]).unwrap() {
                assert!(assembled.is_none(), "duplicate delivery");
                assembled = Some(output);
            }
        }
        let assembled = assembled.expect("FEC must recover within budget");
        assert_eq!(assembled.data, au);
        assert_eq!(assembled.frame_id, frame as u32);
        assert_eq!(assembled.pts_us, pts);
        assert_eq!(assembled.recovered, m > 0);
        assert!(!assembler.needs_idr());
        recovered_aus += u64::from(m > 0);
    }
    let counters = assembler.counters();
    assert_eq!(counters.assembled_aus, 45);
    assert_eq!(counters.fec_recovered_aus, recovered_aus);
    assert_eq!(counters.abandoned_aus, 0);
    assert_eq!(counters.pending_aus, 0);
}

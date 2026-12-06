//! Versioned bounded QoS feedback. Epochs isolate host sessions, not authentication.
pub const PROBE_LEN: usize = 20;
pub const REPORT_LEN: usize = 100;
pub const MIN_WINDOW_US: u64 = 100_000;
pub const MAX_WINDOW_US: u64 = 2_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Probe {
    pub epoch: u64,
    pub sequence: u64,
}

/// Receiver-local deltas. No cross-machine timestamps or desktop/input content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Sample {
    pub video_packets: u64,
    pub video_bytes: u64,
    pub assembled_aus: u64,
    pub abandoned_aus: u64,
    pub unseen_aus: u64,
    pub fec_recovered_aus: u64,
    pub skipped_waiting_idr_aus: u64,
    pub decoded_frames: u64,
    /// CPU wall time spent in decoder push/take calls, not GPU execution latency.
    pub decoder_call_us: u64,
}

impl Sample {
    pub fn checked_delta(self, previous: Self) -> Option<Self> {
        Some(Self {
            video_packets: self.video_packets.checked_sub(previous.video_packets)?,
            video_bytes: self.video_bytes.checked_sub(previous.video_bytes)?,
            assembled_aus: self.assembled_aus.checked_sub(previous.assembled_aus)?,
            abandoned_aus: self.abandoned_aus.checked_sub(previous.abandoned_aus)?,
            unseen_aus: self.unseen_aus.checked_sub(previous.unseen_aus)?,
            fec_recovered_aus: self
                .fec_recovered_aus
                .checked_sub(previous.fec_recovered_aus)?,
            skipped_waiting_idr_aus: self
                .skipped_waiting_idr_aus
                .checked_sub(previous.skipped_waiting_idr_aus)?,
            decoded_frames: self.decoded_frames.checked_sub(previous.decoded_frames)?,
            decoder_call_us: self.decoder_call_us.checked_sub(previous.decoder_call_us)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Report {
    pub probe: Probe,
    pub window_us: u64,
    pub sample: Sample,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Message {
    Probe(Probe),
    Report(Report),
}

pub fn new_epoch() -> u64 {
    // A fresh random nonce per host stream, independent of frame IDs and clocks.
    loop {
        let epoch = rand::random();
        if epoch != 0 {
            return epoch;
        }
    }
}

impl Message {
    /// Caller-owned buffer; host/viewer reuse its allocation between intervals.
    pub fn encode(self, out: &mut Vec<u8>) {
        out.clear();
        let (kind, p) = match self {
            Self::Probe(p) => (1, p),
            Self::Report(r) => (2, r.probe),
        };
        out.extend_from_slice(&[1, kind, 0, 0]);
        out.extend_from_slice(&p.epoch.to_le_bytes());
        out.extend_from_slice(&p.sequence.to_le_bytes());
        if let Self::Report(r) = self {
            let s = r.sample;
            for value in [
                r.window_us,
                s.video_packets,
                s.video_bytes,
                s.assembled_aus,
                s.abandoned_aus,
                s.unseen_aus,
                s.fec_recovered_aus,
                s.skipped_waiting_idr_aus,
                s.decoded_frames,
                s.decoder_call_us,
            ] {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
    }

    pub fn decode(body: &[u8]) -> Option<Self> {
        if body.len() < PROBE_LEN || body[0] != 1 || body[2..4] != [0, 0] {
            return None;
        }
        let at = |offset| u64::from_le_bytes(body[offset..offset + 8].try_into().unwrap());
        let p = Probe {
            epoch: at(4),
            sequence: at(12),
        };
        if p.epoch == 0 || p.sequence == 0 {
            return None;
        }
        match body[1] {
            1 if body.len() == PROBE_LEN => Some(Self::Probe(p)),
            2 if body.len() == REPORT_LEN => {
                let r = Report {
                    probe: p,
                    window_us: at(20),
                    sample: Sample {
                        video_packets: at(28),
                        video_bytes: at(36),
                        assembled_aus: at(44),
                        abandoned_aus: at(52),
                        unseen_aus: at(60),
                        fec_recovered_aus: at(68),
                        skipped_waiting_idr_aus: at(76),
                        decoded_frames: at(84),
                        decoder_call_us: at(92),
                    },
                };
                let s = r.sample;
                ((MIN_WINDOW_US..=MAX_WINDOW_US).contains(&r.window_us)
                    && s.fec_recovered_aus <= s.assembled_aus
                    && s.skipped_waiting_idr_aus <= s.assembled_aus
                    && s.video_bytes >= s.video_packets)
                    .then_some(Self::Report(r))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_binary_layout_and_roundtrip() {
        let p = Probe {
            epoch: 7,
            sequence: 9,
        };
        let mut bytes = Vec::new();
        Message::Probe(p).encode(&mut bytes);
        assert_eq!(bytes.len(), PROBE_LEN);
        assert_eq!(&bytes[..4], &[1, 1, 0, 0]);
        assert_eq!(&bytes[4..12], &7u64.to_le_bytes());
        assert_eq!(Message::decode(&bytes), Some(Message::Probe(p)));
        let r = Report {
            probe: p,
            window_us: 500_000,
            sample: Sample {
                video_packets: 100,
                video_bytes: 123600,
                assembled_aus: 30,
                fec_recovered_aus: 2,
                ..Default::default()
            },
        };
        Message::Report(r).encode(&mut bytes);
        assert_eq!(bytes.len(), REPORT_LEN);
        assert_eq!(&bytes[20..28], &500_000u64.to_le_bytes());
        assert_eq!(Message::decode(&bytes), Some(Message::Report(r)));
    }
    #[test]
    fn rejects_malformed_truncated_extended_and_out_of_range_reports() {
        let mut bytes = Vec::new();
        Message::Report(Report {
            probe: Probe {
                epoch: 1,
                sequence: 1,
            },
            window_us: 500_000,
            sample: Sample::default(),
        })
        .encode(&mut bytes);
        for n in 0..REPORT_LEN {
            assert!(Message::decode(&bytes[..n]).is_none());
        }
        let mut extended = bytes.clone();
        extended.push(0);
        assert!(Message::decode(&extended).is_none());
        for (offset, value) in [(0, 2), (1, 3), (2, 1), (3, 1)] {
            let mut invalid = bytes.clone();
            invalid[offset] = value;
            assert!(Message::decode(&invalid).is_none());
        }
        for (offset, value) in [
            (4, 0),
            (12, 0),
            (20, MIN_WINDOW_US - 1),
            (20, MAX_WINDOW_US + 1),
            (68, 1),
            (76, 1),
            (28, 1),
        ] {
            let mut invalid = bytes.clone();
            invalid[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
            assert!(Message::decode(&invalid).is_none());
        }
    }
    #[test]
    fn cumulative_reset_is_not_a_huge_loss_delta() {
        assert!(Sample::default()
            .checked_delta(Sample {
                video_packets: 1,
                ..Default::default()
            })
            .is_none());
        assert_eq!(
            Sample::default().checked_delta(Sample::default()),
            Some(Sample::default())
        );
        assert_ne!(new_epoch(), 0);
    }
}

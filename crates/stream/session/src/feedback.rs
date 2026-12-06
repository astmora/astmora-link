//! Synchronous, bounded feedback windows. Times are host-local or receiver-local
//! monotonic microseconds; never subtract clocks from different machines.
use std::collections::VecDeque;
use wire::feedback::{Probe, Report, Sample, MAX_WINDOW_US, MIN_WINDOW_US};

pub const PROBE_INTERVAL_US: u64 = 500_000;
const MAX_INFLIGHT: usize = 4;

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct Accepted {
    /// Local send-to-report round trip, including receiver scheduling.
    pub probe_round_trip_us: u64,
    pub report: Report,
}

pub struct HostFeedback {
    epoch: u64,
    sequence: u64,
    last_issued_us: Option<u64>,
    last_accepted_sequence: u64,
    pending: VecDeque<(u64, u64)>,
}

impl HostFeedback {
    pub fn new(epoch: u64) -> Self {
        assert_ne!(epoch, 0);
        Self {
            epoch,
            sequence: 0,
            last_issued_us: None,
            last_accepted_sequence: 0,
            pending: VecDeque::with_capacity(MAX_INFLIGHT),
        }
    }

    pub fn probe_due(&mut self, now_us: u64) -> Option<Probe> {
        if self
            .last_issued_us
            .is_some_and(|last| now_us.saturating_sub(last) < PROBE_INTERVAL_US)
        {
            return None;
        }
        self.sequence = self.sequence.checked_add(1)?;
        self.last_issued_us = Some(now_us);
        while self
            .pending
            .front()
            .is_some_and(|(_, ts)| now_us.saturating_sub(*ts) > MAX_WINDOW_US)
            || self.pending.len() >= MAX_INFLIGHT
        {
            self.pending.pop_front();
        }
        self.pending.push_back((self.sequence, now_us));
        Some(Probe {
            epoch: self.epoch,
            sequence: self.sequence,
        })
    }

    /// Caller must additionally check source address and parse the bounded body.
    pub fn accept(&mut self, report: Report, now_us: u64) -> Option<Accepted> {
        if report.probe.epoch != self.epoch
            || report.probe.sequence <= self.last_accepted_sequence
            || !(MIN_WINDOW_US..=MAX_WINDOW_US).contains(&report.window_us)
        {
            return None;
        }
        let (_, sent_us) = self
            .pending
            .iter()
            .find(|(seq, _)| *seq == report.probe.sequence)?;
        let rtt = now_us.checked_sub(*sent_us)?;
        if rtt > MAX_WINDOW_US {
            return None;
        }
        self.last_accepted_sequence = report.probe.sequence;
        while self
            .pending
            .front()
            .is_some_and(|(seq, _)| *seq <= report.probe.sequence)
        {
            self.pending.pop_front();
        }
        Some(Accepted {
            probe_round_trip_us: rtt,
            report,
        })
    }
}

#[derive(Default)]
pub struct ReceiverFeedback {
    epoch: Option<u64>,
    last_sequence: u64,
    baseline: Option<(u64, Sample)>,
}

impl ReceiverFeedback {
    /// New epochs and counter resets establish a baseline, never a mixed delta.
    /// A delayed probe from another epoch can temporarily reset the baseline,
    /// but the host only accepts its own issued epoch and sequence.
    pub fn observe(&mut self, p: Probe, now_us: u64, cumulative: Sample) -> Option<Report> {
        if p.epoch == 0 || p.sequence == 0 {
            return None;
        }
        if self.epoch != Some(p.epoch) {
            self.epoch = Some(p.epoch);
            self.last_sequence = p.sequence;
            self.baseline = Some((now_us, cumulative));
            return None;
        }
        if p.sequence <= self.last_sequence {
            return None;
        }
        self.last_sequence = p.sequence;
        let (previous_us, previous) = self.baseline?;
        let Some(window_us) = now_us.checked_sub(previous_us) else {
            self.baseline = Some((now_us, cumulative));
            return None;
        };
        if window_us < MIN_WINDOW_US {
            return None;
        }
        self.baseline = Some((now_us, cumulative));
        if window_us > MAX_WINDOW_US {
            return None;
        }
        let sample = cumulative.checked_delta(previous)?;
        Some(Report {
            probe: p,
            window_us,
            sample,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn report(p: Probe) -> Report {
        Report {
            probe: p,
            window_us: 500_000,
            sample: Sample::default(),
        }
    }
    #[test]
    fn rejects_other_epochs_unknown_duplicate_stale_and_reordered_probes() {
        let mut h = HostFeedback::new(7);
        let first = h.probe_due(0).unwrap();
        assert!(h.probe_due(499_999).is_none());
        let second = h.probe_due(500_000).unwrap();
        assert!(h
            .accept(report(Probe { epoch: 8, ..second }), 600_000)
            .is_none());
        assert!(h
            .accept(
                report(Probe {
                    sequence: 99,
                    ..second
                }),
                600_000
            )
            .is_none());
        assert!(h.accept(report(second), 499_999).is_none());
        assert_eq!(
            h.accept(report(second), 600_000)
                .unwrap()
                .probe_round_trip_us,
            100_000
        );
        assert!(h.accept(report(second), 600_001).is_none());
        assert!(h.accept(report(first), 600_001).is_none());
        let third = h.probe_due(1_000_000).unwrap();
        assert!(h.accept(report(third), 3_000_001).is_none());
        assert!(HostFeedback::new(9)
            .accept(report(third), 1_000_100)
            .is_none());
    }
    #[test]
    fn outstanding_probes_stay_bounded_during_loss_and_idle() {
        let mut h = HostFeedback::new(1);
        for i in 0..1000 {
            h.probe_due(i * PROBE_INTERVAL_US);
            assert!(h.pending.len() <= MAX_INFLIGHT);
        }
        let p = h.probe_due(1_000_000_000).unwrap();
        assert_eq!(h.pending.len(), 1);
        assert!(h.accept(report(p), 1_000_000_001).is_some());
    }
    #[test]
    fn receiver_uses_local_window_and_never_replays_or_mixes_epochs() {
        let mut r = ReceiverFeedback::default();
        let p = Probe {
            epoch: 1,
            sequence: 1,
        };
        let baseline = Sample {
            video_packets: 100,
            ..Default::default()
        };
        assert!(r.observe(p, 5_000_000, baseline).is_none());
        assert!(r.observe(p, 5_100_000, Sample::default()).is_none());
        let next = Probe { sequence: 2, ..p };
        let out = r
            .observe(
                next,
                5_500_000,
                Sample {
                    video_packets: 130,
                    ..baseline
                },
            )
            .unwrap();
        assert_eq!(out.window_us, 500_000);
        assert_eq!(out.sample.video_packets, 30);
        assert!(r.observe(p, 5_600_000, baseline).is_none());
        assert!(r
            .observe(
                Probe {
                    epoch: 2,
                    sequence: 1
                },
                5_700_000,
                baseline
            )
            .is_none());
    }
    #[test]
    fn receiver_resets_after_long_idle_counter_reset_or_clock_rollback() {
        let mut r = ReceiverFeedback::default();
        let mut p = Probe {
            epoch: 1,
            sequence: 1,
        };
        let s = Sample {
            video_packets: 9,
            ..Default::default()
        };
        assert!(r.observe(p, 0, s).is_none());
        p.sequence += 1;
        assert!(r.observe(p, 50_000, s).is_none());
        p.sequence += 1;
        assert_eq!(r.observe(p, 100_000, s).unwrap().window_us, 100_000);
        p.sequence += 1;
        assert!(r.observe(p, 3_000_000, s).is_none());
        p.sequence += 1;
        assert!(r.observe(p, 3_500_000, Sample::default()).is_none());
        p.sequence += 1;
        assert!(r.observe(p, 3_400_000, s).is_none());
        p.sequence += 1;
        assert_eq!(r.observe(p, 3_900_000, s).unwrap().sample.video_packets, 0);
    }
}

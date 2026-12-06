//! Conservative opt-in controller using validated AU windows and host-local
//! probe RTT. Backend acknowledgements are committed separately.
use crate::feedback::Accepted;
use wire::feedback::Probe;

const COOLDOWN_US: u64 = 2_000_000;
/// First interactive rate. Above the pacer's 2 ms gap, below the ceiling.
pub const INTERACTIVE_START_BPS: u32 = 32_000_000;
const QUEUE_DELAY_US: u64 = 50_000;
const RECOVERY_DELAY_US: u64 = 20_000;
const SILENCE_US: u64 = 2_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Reason {
    AuLoss,
    FecPressure,
    QueueDelay,
    /// Video is going out and no receiver report has arrived. A one-way
    /// tunnel never produces an AU-loss sample, so silence is the signal.
    NoFeedback,
    CleanRecovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Decision {
    pub from_bps: u32,
    pub target_bps: u32,
    pub reason: Reason,
}

#[derive(Debug, serde::Serialize)]
pub struct Event {
    pub at_us: u64,
    pub decision: Decision,
    pub applied: bool,
    pub encoder_restarted: bool,
}

#[derive(serde::Serialize)]
pub struct AdaptiveBitrate {
    pub initial_bps: u32,
    pub current_bps: u32,
    pub min_bps: u32,
    pub max_bps: u32,
    pub disabled_after_backend_error: bool,
    pub observations: u64,
    pub applied_updates: u64,
    pub encoder_restarts: u64,
    pub events: std::collections::VecDeque<Event>,
    #[serde(skip)]
    bad: u8,
    #[serde(skip)]
    clean: u8,
    #[serde(skip)]
    delayed: u8,
    #[serde(skip)]
    base_rtt_us: Option<u64>,
    #[serde(skip)]
    last: Option<(Probe, u64)>,
    #[serde(skip)]
    not_before_us: u64,
    #[serde(skip)]
    pending: Option<Decision>,
}

impl AdaptiveBitrate {
    pub fn new(initial_bps: u32, now_us: u64) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (100_000..=200_000_000).contains(&initial_bps),
            "invalid ABR initial bitrate"
        );
        Ok(Self {
            initial_bps,
            current_bps: initial_bps,
            min_bps: initial_bps.min(2_000_000),
            max_bps: initial_bps,
            disabled_after_backend_error: false,
            observations: 0,
            applied_updates: 0,
            encoder_restarts: 0,
            events: std::collections::VecDeque::with_capacity(120),
            bad: 0,
            clean: 0,
            delayed: 0,
            base_rtt_us: None,
            last: None,
            not_before_us: now_us.saturating_add(COOLDOWN_US),
            pending: None,
        })
    }

    /// Send at the floor first. `max_bps` remains the configured ceiling.
    /// A path that never returns reports stays here instead of opening at
    /// the ceiling and discarding the stream.
    pub fn start_at_floor(&mut self) {
        self.current_bps = self.min_bps;
    }

    /// Desktop updates start here. 32 Mb/s is high enough that a 4K frame is
    /// a short burst on the fast path, and low enough that the slow tunnel is
    /// not opened at the 80 Mb/s ceiling. The 2 Mb/s floor is unchanged, so a
    /// path that loses reports can still fall back.
    pub fn start_interactive(&mut self) {
        self.current_bps = INTERACTIVE_START_BPS.clamp(self.min_bps, self.max_bps);
    }

    /// Updates the user-requested bitrate ceiling live (e.g. from controller `SetStreamParams`),
    /// resetting congestion streaks and applying the new target immediately.
    pub fn reconfigure_ceiling(&mut self, target_bps: u32, now_us: u64) -> u32 {
        let clamped = target_bps.clamp(500_000, 200_000_000);
        self.initial_bps = clamped;
        self.max_bps = clamped;
        self.min_bps = clamped.min(2_000_000);
        self.current_bps = clamped;
        self.bad = 0;
        self.clean = 0;
        self.delayed = 0;
        self.pending = None;
        self.not_before_us = now_us.saturating_add(COOLDOWN_US);
        clamped
    }

    /// Only call after HostFeedback::accept (source, epoch, order and age checked).
    pub fn observe(&mut self, accepted: Accepted, now_us: u64) -> Option<Decision> {
        if self.disabled_after_backend_error || self.pending.is_some() {
            return None;
        }
        let report = accepted.report;
        if let Some((last, at)) = self.last {
            if last.epoch != report.probe.epoch || report.probe.sequence <= last.sequence {
                return None;
            }
            if report.probe.sequence != last.sequence.saturating_add(1) {
                self.bad = 0;
                self.clean = 0;
                self.delayed = 0;
                self.base_rtt_us = None;
            } else if now_us.checked_sub(at).is_none_or(|gap| gap > 1_000_000) {
                // Late arrivals can be caused by rising RTT. Keep the queue
                // baseline/streak, but do not blend separated AU windows.
                self.bad = 0;
                self.clean = 0;
            }
        }
        self.last = Some((report.probe, now_us));
        self.observations += 1;
        let s = report.sample;
        let lost = s.abandoned_aus as u128 + s.unseen_aus as u128;
        let total = s.assembled_aus as u128 + lost;
        let rtt = accepted.probe_round_trip_us;
        let base = self.base_rtt_us.map_or(rtt, |base| base.min(rtt));
        self.base_rtt_us = Some(base);
        let queue_delay = rtt.saturating_sub(base);
        // RTT pressure is independent of AU counts: a congested receiver can
        // report fewer than ten AUs, or zero, while feedback is still valid.
        self.delayed = if queue_delay >= QUEUE_DELAY_US {
            self.delayed.saturating_add(1)
        } else {
            0
        };
        // Sparse AU windows reset AU pressure streaks. Queue delay blocks
        // recovery, but must not erase an independently valid AU-loss streak.
        // Five AUs is the smallest sample that is still a percentage: a 2 Mb/s
        // picture only delivers about that many per 500 ms probe, and requiring
        // ten kept a clean path at the floor forever.
        let usable_au_window = total >= 5 && rtt <= 500_000;
        if !usable_au_window {
            self.bad = 0;
            self.clean = 0;
        } else if queue_delay >= RECOVERY_DELAY_US {
            self.clean = 0;
        }
        let reason = if usable_au_window && lost * 100 >= total * 2 {
            Some(Reason::AuLoss)
        } else if usable_au_window
            && s.assembled_aus > 0
            && s.fec_recovered_aus as u128 * 100 >= s.assembled_aus as u128 * 20
        {
            Some(Reason::FecPressure)
        } else {
            None
        };
        if reason.is_some() {
            self.bad = self.bad.saturating_add(1);
            self.clean = 0;
        } else if usable_au_window
            && queue_delay < RECOVERY_DELAY_US
            && lost == 0
            && s.fec_recovered_aus == 0
            && s.skipped_waiting_idr_aus == 0
            && s.decoded_frames > 0
        {
            self.clean = self.clean.saturating_add(1);
            self.bad = 0;
        } else {
            self.bad = 0;
            self.clean = 0;
        }
        if now_us < self.not_before_us {
            return None;
        }
        let (target, reason) = if self.delayed >= 2 {
            ((self.current_bps as u64 * 3 / 4) as u32, Reason::QueueDelay)
        } else if self.bad >= 2 {
            ((self.current_bps as u64 * 3 / 4) as u32, reason?)
        } else if self.clean >= 6 {
            // Far below the ceiling, a clean path can take a larger step.
            // Near the ceiling the step stays 5% so a good LAN does not
            // overshoot. A tunnel that cannot return clean reports never
            // takes either step.
            let target = if self.current_bps.saturating_mul(2) < self.max_bps {
                (self.current_bps as u64 * 3 / 2) as u32
            } else {
                (self.current_bps as u64 * 105 / 100) as u32
            };
            (target, Reason::CleanRecovery)
        } else {
            return None;
        };
        let target = target.clamp(self.min_bps, self.max_bps);
        if target == self.current_bps {
            return None;
        }
        let decision = Decision {
            from_bps: self.current_bps,
            target_bps: target,
            reason,
        };
        self.pending = Some(decision);
        Some(decision)
    }

    /// Halve the target when video has been sent and reports have stopped.
    /// Measured loss still uses `observe`. A fresh report suppresses this.
    pub fn observe_no_feedback(&mut self, now_us: u64, video_sent: bool) -> Option<Decision> {
        if !video_sent || self.disabled_after_backend_error || self.pending.is_some() {
            return None;
        }
        if now_us < self.not_before_us {
            return None;
        }
        if self
            .last
            .is_some_and(|(_, at)| now_us.saturating_sub(at) < SILENCE_US)
        {
            return None;
        }
        let target = (self.current_bps / 2).clamp(self.min_bps, self.max_bps);
        if target == self.current_bps {
            return None;
        }
        let decision = Decision {
            from_bps: self.current_bps,
            target_bps: target,
            reason: Reason::NoFeedback,
        };
        self.pending = Some(decision);
        Some(decision)
    }

    /// Some(restarted) = checked success; None = fail closed for adaptation.
    /// Failure keeps the last acknowledged target and disables further requests.
    pub fn finish(&mut self, decision: Decision, now_us: u64, applied: Option<bool>) {
        if self.pending != Some(decision) {
            return;
        }
        self.pending = None;
        if let Some(restarted) = applied {
            self.current_bps = decision.target_bps;
            self.applied_updates += 1;
            self.encoder_restarts += u64::from(restarted);
        } else {
            self.disabled_after_backend_error = true;
        }
        self.bad = 0;
        self.clean = 0;
        self.delayed = 0;
        if decision.reason != Reason::QueueDelay {
            self.base_rtt_us = None;
        }
        self.not_before_us = now_us.saturating_add(COOLDOWN_US);
        if self.events.len() == 120 {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            at_us: now_us,
            decision,
            applied: applied.is_some(),
            encoder_restarted: applied == Some(true),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::feedback::{Report, Sample};
    fn window(seq: u64, loss: u64, fec: u64) -> Accepted {
        Accepted {
            probe_round_trip_us: 1_000,
            report: Report {
                probe: Probe {
                    epoch: 7,
                    sequence: seq,
                },
                window_us: 500_000,
                sample: Sample {
                    assembled_aus: 30 - loss,
                    abandoned_aus: loss,
                    fec_recovered_aus: fec,
                    decoded_frames: 30 - loss,
                    ..Default::default()
                },
            },
        }
    }

    fn latency_window(seq: u64, rtt_us: u64) -> Accepted {
        Accepted {
            probe_round_trip_us: rtt_us,
            ..window(seq, 0, 0)
        }
    }

    #[test]
    fn interactive_start_is_between_the_floor_and_the_ceiling() {
        let mut c = AdaptiveBitrate::new(80_000_000, 0).unwrap();
        c.start_interactive();
        assert_eq!(c.current_bps, INTERACTIVE_START_BPS);
        assert_eq!(c.min_bps, 2_000_000);
        assert_eq!(c.max_bps, 80_000_000);
        let mut capped = AdaptiveBitrate::new(16_000_000, 0).unwrap();
        capped.start_interactive();
        assert_eq!(capped.current_bps, 16_000_000);
    }

    #[test]
    fn floor_start_takes_a_larger_step_while_far_below_the_ceiling() {
        let mut c = AdaptiveBitrate::new(80_000_000, 0).unwrap();
        c.start_at_floor();
        assert_eq!(c.current_bps, 2_000_000);
        assert_eq!(c.max_bps, 80_000_000);
        let mut decision = None;
        for seq in 1..8 {
            if let Some(up) = c.observe(window(seq, 0, 0), seq * 500_000) {
                decision = Some(up);
                break;
            }
        }
        let up = decision.expect("clean reports below half the ceiling");
        assert_eq!(up.from_bps, 2_000_000);
        assert_eq!(up.target_bps, 3_000_000);
        assert_eq!(up.reason, Reason::CleanRecovery);
    }

    #[test]
    fn five_au_windows_can_leave_the_floor_and_four_cannot() {
        let mut stalled = AdaptiveBitrate::new(80_000_000, 0).unwrap();
        stalled.start_at_floor();
        for seq in 1..12 {
            let mut sample = window(seq, 0, 0);
            sample.report.sample.assembled_aus = 4;
            sample.report.sample.decoded_frames = 4;
            assert!(stalled.observe(sample, seq * 500_000).is_none());
        }
        assert_eq!(stalled.current_bps, 2_000_000);

        let mut c = AdaptiveBitrate::new(80_000_000, 0).unwrap();
        c.start_at_floor();
        let mut decision = None;
        for seq in 1..10 {
            let mut sample = window(seq, 0, 0);
            sample.report.sample.assembled_aus = 5;
            sample.report.sample.decoded_frames = 5;
            if let Some(up) = c.observe(sample, seq * 500_000) {
                decision = Some(up);
                break;
            }
        }
        let up = decision.expect("five-AU clean windows leave the floor");
        assert_eq!(up.from_bps, 2_000_000);
        assert_eq!(up.target_bps, 3_000_000);
        assert_eq!(up.reason, Reason::CleanRecovery);
    }

    #[test]
    fn silence_while_sending_halves_until_feedback_returns() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        assert!(c.observe_no_feedback(1_000_000, false).is_none());
        assert!(c.observe_no_feedback(1_000_000, true).is_none());
        let down = c.observe_no_feedback(2_000_000, true).unwrap();
        assert_eq!(down.from_bps, 8_000_000);
        assert_eq!(down.target_bps, 4_000_000);
        assert_eq!(down.reason, Reason::NoFeedback);
        c.finish(down, 2_000_000, Some(true));
        assert_eq!(c.current_bps, 4_000_000);
        assert!(c.observe_no_feedback(3_000_000, true).is_none());
        let down = c.observe_no_feedback(4_000_000, true).unwrap();
        assert_eq!(down.target_bps, 2_000_000);
        c.finish(down, 4_000_000, Some(true));
        assert_eq!(c.current_bps, 2_000_000);
        assert!(c.observe_no_feedback(6_000_000, true).is_none());

        let mut live = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        assert!(live.observe(window(1, 0, 0), 2_000_000).is_none());
        assert!(live.observe_no_feedback(3_000_000, true).is_none());
    }

    #[test]
    fn sustained_rtt_inflation_reduces_bitrate_without_au_loss() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        assert!(c.observe(latency_window(1, 10_000), 2_000_000).is_none());
        assert!(c.observe(latency_window(2, 700_000), 2_500_000).is_none());
        let down = c
            .observe(latency_window(3, 1_300_000), 3_000_000)
            .expect("sustained queue delay must remain actionable above 500ms");
        assert_eq!(down.target_bps, 6_000_000);
        assert_eq!(serde_json::to_value(down.reason).unwrap(), "QueueDelay");
        assert_eq!(c.current_bps, 8_000_000);
        c.finish(down, 3_000_000, Some(false));
        for seq in 4..7 {
            assert!(c
                .observe(latency_window(seq, 1_300_000), (seq + 3) * 500_000)
                .is_none());
        }
        assert_eq!(
            c.observe(latency_window(7, 1_300_000), 5_000_000)
                .unwrap()
                .target_bps,
            4_500_000
        );
    }

    #[test]
    fn a_latency_spike_does_not_blend_with_loss_or_survive_a_gap() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        c.observe(latency_window(1, 10_000), 2_000_000);
        assert!(c.observe(latency_window(2, 700_000), 2_500_000).is_none());
        assert!(c.observe(window(3, 1, 0), 3_000_000).is_none());
        assert!(c.observe(latency_window(4, 700_000), 3_500_000).is_none());
        assert!(c.observe(latency_window(6, 700_000), 4_000_000).is_none());
        assert!(c.observe(latency_window(7, 700_000), 5_500_000).is_none());
        assert!(c.observe(latency_window(8, 10_000), 6_000_000).is_none());
    }

    #[test]
    fn stable_high_rtt_is_not_queue_growth_and_cannot_justify_recovery() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        c.observe(window(1, 1, 0), 2_000_000);
        let down = c.observe(window(2, 1, 0), 2_500_000).unwrap();
        c.finish(down, 2_500_000, Some(false));
        // A new observation interval re-establishes the path's RTT baseline.
        for seq in 3..20 {
            assert!(c
                .observe(latency_window(seq, 800_000), 5_000_000 + seq * 500_000)
                .is_none());
        }
        assert_eq!(c.current_bps, 6_000_000);
    }

    #[test]
    fn sustained_small_rtt_increase_blocks_premature_recovery() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        c.observe(window(1, 1, 0), 2_000_000);
        let down = c.observe(window(2, 1, 0), 2_500_000).unwrap();
        c.finish(down, 2_500_000, Some(false));
        // +40ms blocks recovery; it is below the +50ms reduction threshold.
        assert!(c.observe(latency_window(3, 1_000), 3_000_000).is_none());
        for seq in 4..21 {
            assert!(c
                .observe(latency_window(seq, 41_000), seq * 500_000 + 1_500_000)
                .is_none());
        }
        assert_eq!(c.current_bps, 6_000_000);
    }

    #[test]
    fn modest_queue_delay_does_not_mask_consecutive_au_pressure() {
        for (loss, fec, expected) in [(1, 0, Reason::AuLoss), (0, 6, Reason::FecPressure)] {
            let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
            assert!(c.observe(latency_window(1, 1_000), 2_000_000).is_none());
            let pressure = |seq| Accepted {
                probe_round_trip_us: 41_000,
                ..window(seq, loss, fec)
            };
            assert!(c.observe(pressure(2), 2_500_000).is_none());
            let down = c
                .observe(pressure(3), 3_000_000)
                .expect("modest RTT inflation must not erase AU pressure streaks");
            assert_eq!(down.reason, expected);
            assert_eq!(down.target_bps, 6_000_000);
        }
    }

    #[test]
    fn rtt_growth_is_not_a_gap_in_probe_observations() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        c.observe(latency_window(1, 10_000), 2_000_000);
        // Probes were issued 500ms apart. Arrival gaps exceed 1s solely
        // because the RTT is growing, not because observations stopped.
        assert!(c.observe(latency_window(2, 700_000), 3_190_000).is_none());
        let down = c
            .observe(latency_window(3, 1_300_000), 4_290_000)
            .expect("RTT growth must not reset the queue-delay baseline");
        assert_eq!(down.reason, Reason::QueueDelay);
    }

    #[test]
    fn sparse_or_empty_au_reports_still_expose_sustained_queue_delay() {
        for assembled in [0, 4] {
            let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
            c.observe(latency_window(1, 10_000), 2_000_000);
            let sparse = |seq, rtt| {
                let mut accepted = latency_window(seq, rtt);
                accepted.report.sample = Sample {
                    assembled_aus: assembled,
                    decoded_frames: assembled,
                    ..Default::default()
                };
                accepted
            };
            assert!(c.observe(sparse(2, 700_000), 2_500_000).is_none());
            let down = c.observe(sparse(3, 1_300_000), 3_000_000).unwrap();
            assert_eq!(down.reason, Reason::QueueDelay);
            c.finish(down, 3_000_000, Some(false));
            // Back at baseline, sparse windows still cannot justify recovery.
            for seq in 4..12 {
                assert!(c
                    .observe(sparse(seq, 10_000), (seq + 3) * 500_000)
                    .is_none());
            }
            assert_eq!(c.current_bps, 6_000_000);
        }
    }

    #[test]
    fn queue_recovery_requires_six_new_clean_windows_after_pressure_clears() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        c.observe(latency_window(1, 10_000), 2_000_000);
        assert!(c.observe(latency_window(2, 60_000), 2_500_000).is_none());
        let down = c.observe(latency_window(3, 60_000), 3_000_000).unwrap();
        assert_eq!(down.reason, Reason::QueueDelay);
        c.finish(down, 3_000_000, Some(false));
        // Exactly +20ms is not clean; the reduction threshold is +50ms.
        for seq in 4..10 {
            assert!(c
                .observe(latency_window(seq, 30_000), (seq + 3) * 500_000)
                .is_none());
        }
        for seq in 10..15 {
            assert!(c
                .observe(latency_window(seq, 29_999), (seq + 3) * 500_000)
                .is_none());
        }
        let up = c.observe(latency_window(15, 29_999), 9_000_000).unwrap();
        assert_eq!(up.reason, Reason::CleanRecovery);
        assert_eq!(up.target_bps, 6_300_000);
    }

    #[test]
    fn loss_requires_two_windows_then_checked_commit_and_cooldown() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        assert!(c.observe(window(1, 1, 0), 2_000_000).is_none());
        let d = c.observe(window(2, 1, 0), 2_500_000).unwrap();
        assert_eq!(d.target_bps, 6_000_000);
        assert_eq!(c.current_bps, 8_000_000);
        assert!(c.observe(window(3, 1, 0), 3_000_000).is_none());
        c.finish(d, 2_500_000, Some(true));
        assert_eq!(c.current_bps, 6_000_000);
        assert_eq!(c.encoder_restarts, 1);
        assert!(c.observe(window(3, 1, 0), 3_000_000).is_none());
        assert!(c.observe(window(4, 1, 0), 3_500_000).is_none());
        assert!(c.observe(window(5, 1, 0), 4_000_000).is_none());
        assert_eq!(
            c.observe(window(6, 1, 0), 4_500_000).unwrap().target_bps,
            4_500_000
        );
    }
    #[test]
    fn recovery_is_slow_and_bounded_and_failures_disable_requests() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        c.observe(window(1, 1, 0), 2_000_000);
        let down = c.observe(window(2, 1, 0), 2_500_000).unwrap();
        c.finish(down, 2_500_000, Some(false));
        for seq in 3..8 {
            assert!(c
                .observe(window(seq, 0, 0), seq * 500_000 + 1_500_000)
                .is_none());
        }
        let up = c.observe(window(8, 0, 0), 5_500_000).unwrap();
        assert_eq!(up.target_bps, 6_300_000);
        c.finish(up, 5_500_000, None);
        assert_eq!(c.current_bps, 6_000_000);
        assert!(c.disabled_after_backend_error);
        assert!(c.observe(window(9, 1, 0), 6_000_000).is_none());
    }
    #[test]
    fn lost_report_empty_late_and_reordered_windows_do_not_create_pressure() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        c.observe(window(1, 1, 0), 2_000_000);
        assert!(c.observe(window(3, 1, 0), 2_500_000).is_none());
        assert!(c.observe(window(2, 1, 0), 2_600_000).is_none());
        let mut empty = window(4, 0, 0);
        empty.report.sample = Sample::default();
        assert!(c.observe(empty, 3_000_000).is_none());
        let mut late = window(5, 1, 0);
        late.probe_round_trip_us = 500_001;
        assert!(c.observe(late, 3_500_000).is_none());
        assert!(c.observe(window(6, 1, 0), 4_000_000).is_none());
        assert!(c.observe(window(7, 1, 0), 6_000_000).is_none());
    }
    #[test]
    fn fec_is_au_pressure_not_unrecoverable_packet_loss_and_floor_is_honoured() {
        let mut c = AdaptiveBitrate::new(2_100_000, 0).unwrap();
        c.observe(window(1, 0, 6), 2_000_000);
        let d = c.observe(window(2, 0, 6), 2_500_000).unwrap();
        assert_eq!(d.reason, Reason::FecPressure);
        assert_eq!(d.target_bps, 2_000_000);
        c.finish(d, 2_500_000, Some(true));
        for seq in 3..20 {
            assert!(c
                .observe(window(seq, 1, 0), seq * 500_000 + 1_500_000)
                .is_none());
        }
        let mut low = AdaptiveBitrate::new(100_000, 0).unwrap();
        for seq in 1..20 {
            assert!(low
                .observe(window(seq, 1, 0), seq * 500_000 + 1_500_000)
                .is_none());
        }
        assert!(AdaptiveBitrate::new(0, 0).is_err());
        assert!(AdaptiveBitrate::new(u32::MAX, 0).is_err());
    }

    #[test]
    fn recovery_never_exceeds_negotiated_ceiling_or_commits_wrong_decision() {
        let mut c = AdaptiveBitrate::new(8_000_000, 0).unwrap();
        for seq in 1..10 {
            assert!(c.observe(window(seq, 0, 0), seq * 500_000).is_none());
        }
        c.observe(window(10, 1, 0), 5_000_000);
        let down = c.observe(window(11, 1, 0), 5_500_000).unwrap();
        let wrong = Decision {
            target_bps: 2_000_000,
            ..down
        };
        c.finish(wrong, 5_500_000, Some(true));
        assert_eq!(c.current_bps, 8_000_000);
        c.finish(down, 5_500_000, Some(true));
        for seq in 12..80 {
            if let Some(up) = c.observe(window(seq, 0, 0), seq * 500_000) {
                assert!(up.target_bps <= 8_000_000);
                c.finish(up, seq * 500_000, Some(true));
            }
        }
        assert_eq!(c.current_bps, 8_000_000);
    }

    #[test]
    fn reconfigure_ceiling_updates_limits_and_resets_streaks() {
        let mut c = AdaptiveBitrate::new(10_000_000, 0).unwrap();
        let applied = c.reconfigure_ceiling(24_000_000, 1_000_000);
        assert_eq!(applied, 24_000_000);
        assert_eq!(c.current_bps, 24_000_000);
        assert_eq!(c.max_bps, 24_000_000);
        let lower = c.reconfigure_ceiling(4_000_000, 2_000_000);
        assert_eq!(lower, 4_000_000);
        assert_eq!(c.current_bps, 4_000_000);
        assert_eq!(c.max_bps, 4_000_000);
    }
}

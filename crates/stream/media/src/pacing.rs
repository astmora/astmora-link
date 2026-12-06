//! Shared capture deadline policy; independent of the platform wait primitive.

use std::time::{Duration, Instant};

/// Keep the target cadence while ahead; on overrun discard old ticks and allow
/// the next capture immediately, without adding a full period after slow work.
pub fn advance_deadline(previous: Instant, period: Duration, now: Instant) -> Instant {
    (previous + period).max(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn period(fps: u32) -> Duration {
        Duration::from_secs_f64(1.0 / f64::from(fps))
    }

    #[test]
    fn under_budget_work_preserves_the_original_cadence() {
        let start = Instant::now();
        for fps in [60, 120, 240] {
            let period = period(fps);
            let mut deadline = start;
            for frame in 1..=1000 {
                let now = deadline + period / 4;
                deadline = advance_deadline(deadline, period, now);
                assert_eq!(deadline, start + period * frame, "fps={fps}");
            }
        }
    }

    #[test]
    fn exactly_due_frame_does_not_wait_an_extra_period() {
        let previous = Instant::now();
        for fps in [60, 120, 240] {
            let period = period(fps);
            let now = previous + period;
            assert_eq!(advance_deadline(previous, period, now), now, "fps={fps}");
        }
    }

    #[test]
    fn one_nanosecond_overrun_is_immediately_eligible() {
        let previous = Instant::now();
        for fps in [60, 120, 240] {
            let period = period(fps);
            let now = previous + period + Duration::from_nanos(1);
            assert_eq!(advance_deadline(previous, period, now), now, "fps={fps}");
        }
    }

    #[test]
    fn repeated_slow_frames_do_not_accumulate_extra_sleep() {
        let start = Instant::now();
        for fps in [60, 120, 240] {
            let period = period(fps);
            let work = period + Duration::from_millis(1);
            let mut now = start;
            let mut deadline = start;
            for _ in 0..1000 {
                now = now.max(deadline) + work;
                deadline = advance_deadline(deadline, period, now);
            }
            assert_eq!(now - start, work * 1000, "fps={fps}");
            assert_eq!(deadline, now, "fps={fps}");
        }
    }

    #[test]
    fn idle_recovery_discards_missed_ticks_without_a_catch_up_burst() {
        let start = Instant::now();
        for fps in [60, 120, 240] {
            let period = period(fps);
            let resumed = start + Duration::from_secs(5);
            let next = advance_deadline(start, period, resumed);
            assert_eq!(next, resumed, "fps={fps}");
            assert_eq!(
                advance_deadline(next, period, resumed + period / 4),
                resumed + period,
                "fps={fps}"
            );
        }
    }
}

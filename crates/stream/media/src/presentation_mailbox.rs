//! Bounded handoff of decoded frames to the presentation thread.
//!
//! Keep two slots to absorb short producer bursts, but always select the newest
//! frame at consumption. Compressed access units must not use this mailbox:
//! dropping those can break the decoder's reference chain.

use metrics::PresentationCounters;
use std::collections::VecDeque;
use std::sync::Mutex;

pub struct PresentationMailbox<T> {
    inner: Mutex<State<T>>,
}

struct State<T> {
    frames: VecDeque<T>,
    counters: PresentationCounters,
}

impl<T> Default for PresentationMailbox<T> {
    fn default() -> Self {
        Self {
            inner: Mutex::new(State {
                frames: VecDeque::with_capacity(2),
                counters: PresentationCounters::default(),
            }),
        }
    }
}

impl<T> PresentationMailbox<T> {
    /// Wait for a presentation target before selecting the newest decoded frame.
    /// `prepare` runs without the mailbox lock, so decoding can replace stale
    /// frames during a blocking surface acquisition. An idle mailbox does not
    /// acquire a target, and an acquisition error leaves its frames queued.
    /// As with `take_latest`, callers must use a single presentation consumer.
    pub fn take_latest_after<R, E>(
        &self,
        prepare: impl FnOnce() -> Result<R, E>,
    ) -> Result<Option<(R, T)>, E> {
        if self.inner.lock().unwrap().frames.is_empty() {
            return Ok(None);
        }
        let target = prepare()?;
        Ok(self.take_latest().map(|frame| (target, frame)))
    }

    /// Returns true only on empty→nonempty. The producer must then wake the
    /// consumer; later arrivals share that wakeup until the mailbox is drained.
    pub fn push(&self, frame: T) -> bool {
        let (wake, evicted) = {
            let mut state = self.inner.lock().unwrap();
            let wake = state.frames.is_empty();
            let evicted = if state.frames.len() == 2 {
                state.counters.overflow_dropped_frames += 1;
                state.frames.pop_front()
            } else {
                None
            };
            state.frames.push_back(frame);
            state.counters.enqueued_frames += 1;
            state.counters.wakeup_requests += u64::from(wake);
            state.counters.high_water_frames = state
                .counters
                .high_water_frames
                .max(state.frames.len() as u64);
            (wake, evicted)
        };
        // A GPU surface lease may run backend cleanup on drop. Release it
        // outside the mailbox lock, so producers/consumers are not blocked.
        drop(evicted);
        wake
    }

    /// Atomically select the newest frame and retire older decoded frames.
    pub fn take_latest(&self) -> Option<T> {
        let (latest, superseded) = {
            let mut state = self.inner.lock().unwrap();
            let latest = state.frames.pop_back();
            let superseded = state.frames.pop_front();
            state.counters.dequeued_frames += u64::from(latest.is_some());
            state.counters.superseded_frames += u64::from(superseded.is_some());
            (latest, superseded)
        };
        drop(superseded);
        latest
    }

    /// Full interval, including warmup; independent of the bounded trace log.
    pub fn counters(&self) -> PresentationCounters {
        let state = self.inner.lock().unwrap();
        PresentationCounters {
            pending_frames: state.frames.len() as u64,
            ..state.counters
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PresentationMailbox;

    fn assert_accounted(mailbox: &PresentationMailbox<u64>) {
        let c = mailbox.counters();
        assert_eq!(
            c.enqueued_frames,
            c.dequeued_frames + c.overflow_dropped_frames + c.superseded_frames + c.pending_frames
        );
        assert!(c.high_water_frames <= 2);
    }

    #[test]
    fn slow_display_gets_newest_decoded_frame_without_replaying_stale_frame() {
        let mailbox = PresentationMailbox::default();
        assert!(mailbox.push(1));
        assert!(!mailbox.push(2));
        assert_eq!(mailbox.take_latest(), Some(2));
        assert_eq!(mailbox.take_latest(), None);
        assert_eq!(mailbox.counters().superseded_frames, 1);
        assert_accounted(&mailbox);
    }

    #[test]
    fn burst_is_bounded_and_separates_overflow_from_supersession() {
        let mailbox = PresentationMailbox::default();
        for id in 0..1_000 {
            mailbox.push(id);
        }
        assert_accounted(&mailbox);
        assert_eq!(mailbox.take_latest(), Some(999));
        let c = mailbox.counters();
        assert_eq!(c.overflow_dropped_frames, 998);
        assert_eq!(c.superseded_frames, 1);
        assert_eq!(c.dequeued_frames, 1);
        assert_eq!(c.wakeup_requests, 1);
        assert_accounted(&mailbox);
    }

    #[test]
    fn every_refill_after_a_drain_has_a_wakeup() {
        // Exercise both sides through the same interface as the event loop.
        let mailbox = std::sync::Arc::new(PresentationMailbox::default());
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();
        let producer = mailbox.clone();
        let thread = std::thread::spawn(move || {
            for id in 0..100 {
                if producer.push(id) {
                    wake_tx.send(()).unwrap();
                }
                ack_rx
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
            }
        });
        for id in 0..100 {
            wake_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            assert_eq!(mailbox.take_latest(), Some(id));
            ack_tx.send(()).unwrap();
        }
        thread.join().unwrap();
        assert_eq!(mailbox.counters().wakeup_requests, 100);
        assert_accounted(&mailbox);
    }

    #[test]
    fn concurrent_bursts_deliver_monotonic_frames_and_the_final_frame() {
        let mailbox = std::sync::Arc::new(PresentationMailbox::default());
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let producer = mailbox.clone();
        let thread = std::thread::spawn(move || {
            for id in 0..10_000 {
                if producer.push(id) {
                    wake_tx.send(()).unwrap();
                }
            }
        });
        let mut last = None;
        let mut wakes = 0;
        for () in wake_rx {
            wakes += 1;
            if let Some(id) = mailbox.take_latest() {
                assert!(last.is_none_or(|previous| id > previous));
                last = Some(id);
            }
        }
        thread.join().unwrap();
        assert_eq!(last, Some(9_999));
        assert_eq!(mailbox.counters().pending_frames, 0);
        assert_eq!(mailbox.counters().wakeup_requests, wakes);
        assert_accounted(&mailbox);
    }

    #[test]
    fn surface_wait_selects_new_arrivals_without_blocking_the_decoder() {
        let mailbox = std::sync::Arc::new(PresentationMailbox::default());
        assert!(mailbox.push(1));
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let producer = mailbox.clone();
        let thread = std::thread::spawn(move || {
            waiting_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
            // These arrivals must complete while prepare is still waiting.
            assert!(!producer.push(2));
            assert!(!producer.push(3));
            ready_tx.send(()).unwrap();
        });
        let selected = mailbox
            .take_latest_after(|| {
                waiting_tx.send(()).unwrap();
                ready_rx.recv_timeout(std::time::Duration::from_secs(2))?;
                Ok::<_, std::sync::mpsc::RecvTimeoutError>("surface")
            })
            .unwrap();
        thread.join().unwrap();
        assert_eq!(selected, Some(("surface", 3)));
        let c = mailbox.counters();
        assert_eq!(c.overflow_dropped_frames, 1);
        assert_eq!(c.superseded_frames, 1);
        assert_eq!(c.wakeup_requests, 1);
        assert_eq!(c.pending_frames, 0);
        assert!(mailbox.push(4));
        assert_eq!(mailbox.take_latest(), Some(4));
        assert_accounted(&mailbox);
    }

    #[test]
    fn surface_failure_keeps_the_newest_frame_for_retry() {
        let mailbox = PresentationMailbox::default();
        mailbox.push(1);
        let result = mailbox.take_latest_after(|| {
            mailbox.push(2);
            Err::<(), _>("surface lost")
        });
        assert_eq!(result, Err("surface lost"));
        assert_eq!(mailbox.counters().dequeued_frames, 0);
        assert_eq!(
            mailbox.take_latest_after(|| Ok::<_, ()>(5)),
            Ok(Some((5, 2)))
        );
        assert_accounted(&mailbox);
    }

    #[test]
    fn idle_mailbox_does_not_acquire_a_surface() {
        let mailbox = PresentationMailbox::<u64>::default();
        assert_eq!(
            mailbox.take_latest_after(|| -> Result<(), ()> {
                panic!("idle presentation must not acquire a surface")
            }),
            Ok(None)
        );
        assert!(mailbox.push(1));
        assert_eq!(
            mailbox.take_latest_after(|| Ok::<_, ()>(2)),
            Ok(Some((2, 1)))
        );
        assert_accounted(&mailbox);
    }
}

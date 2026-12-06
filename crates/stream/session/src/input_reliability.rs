//! Ordered input edges. Reset advances a barrier even across missing packets.
use std::collections::BTreeMap;
use wire::input::InputEvent;

pub const INPUT_WINDOW: usize = 64;

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct ReceiveCounters {
    pub duplicates: u64,
    pub outside_window: u64,
    pub reset_barriers: u64,
    pub pending_high_water: usize,
    pub legacy_edges_ignored: u64,
}

pub(crate) struct Receiver {
    next: u64,
    pending: BTreeMap<u64, InputEvent>,
    pub active: bool,
    pub counters: ReceiveCounters,
}

impl Default for Receiver {
    fn default() -> Self {
        Self {
            next: 1,
            pending: BTreeMap::new(),
            active: false,
            counters: ReceiveCounters::default(),
        }
    }
}

impl Receiver {
    /// A false sink result stays pending and is never acknowledged as applied.
    /// Successful Unsupported handling is a terminal disposition at the caller.
    pub fn receive(
        &mut self,
        seq: u64,
        event: InputEvent,
        mut apply: impl FnMut(InputEvent) -> bool,
    ) -> u64 {
        self.active = true;
        if seq < self.next {
            self.counters.duplicates += 1;
            return self.next - 1;
        }
        if event == InputEvent::Reset {
            if seq > self.next {
                self.counters.reset_barriers += 1;
            }
            // Cancel missing old edges BEFORE applying Reset. If the adapter
            // fails, next remains at the Reset and later events stay blocked.
            self.next = seq;
            self.pending.retain(|&number, _| number > seq);
        } else if seq - self.next >= INPUT_WINDOW as u64 {
            self.counters.outside_window += 1;
            return self.next - 1;
        }
        self.pending.entry(seq).or_insert(event);
        self.counters.pending_high_water = self.counters.pending_high_water.max(self.pending.len());
        while let Some(&event) = self.pending.get(&self.next) {
            if !apply(event) {
                break;
            }
            self.pending.remove(&self.next);
            self.next += 1;
        }
        self.next - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const DOWN: InputEvent = InputEvent::Key {
        scan_code: 0x1e,
        pressed: true,
    };
    const UP: InputEvent = InputEvent::Key {
        scan_code: 0x1e,
        pressed: false,
    };

    #[test]
    fn reorders_taps_and_deduplicates() {
        let mut r = Receiver::default();
        let mut events = Vec::new();
        assert_eq!(
            r.receive(2, UP, |e| {
                events.push(e);
                true
            }),
            0
        );
        assert_eq!(
            r.receive(1, DOWN, |e| {
                events.push(e);
                true
            }),
            2
        );
        assert_eq!(r.receive(1, DOWN, |_| panic!("duplicate applied")), 2);
        assert_eq!(events, [DOWN, UP]);
    }

    #[test]
    fn failed_reset_cancels_old_edges_and_blocks_new_ones_until_retry() {
        let mut r = Receiver::default();
        assert_eq!(r.receive(2, UP, |_| panic!("gap")), 0);
        assert_eq!(r.receive(3, InputEvent::Reset, |_| false), 2);
        assert_eq!(r.receive(1, DOWN, |_| panic!("stale edge")), 2);
        assert_eq!(
            r.receive(4, DOWN, |e| {
                assert_eq!(e, InputEvent::Reset);
                false
            }),
            2
        );
        let mut events = Vec::new();
        assert_eq!(
            r.receive(3, InputEvent::Reset, |e| {
                events.push(e);
                true
            }),
            4
        );
        assert_eq!(events, [InputEvent::Reset, DOWN]);
        assert_eq!(r.receive(2, UP, |_| panic!("stale release")), 4);
    }

    #[test]
    fn failed_edge_retries_and_window_stays_bounded() {
        let mut r = Receiver::default();
        for seq in 2..=130 {
            r.receive(seq, UP, |_| panic!("gap"));
        }
        assert_eq!(r.pending.len(), INPUT_WINDOW - 1);
        assert_eq!(r.counters.outside_window, 66);
        assert_eq!(r.receive(1, DOWN, |_| false), 0);
        let mut count = 0;
        assert_eq!(
            r.receive(1, DOWN, |_| {
                count += 1;
                true
            }),
            64
        );
        assert_eq!(count, 64);
        assert!(r.pending.is_empty());
    }

    #[test]
    fn reset_barrier_unblocks_new_receiver_after_session_reconnect() {
        let click_down = InputEvent::Button {
            button: wire::input::MouseButton::Left,
            pressed: true,
        };
        let mut old_receiver = Receiver::default();
        assert_eq!(old_receiver.receive(1, DOWN, |_| true), 1);

        // Fresh host receiver starts at next = 1; without Reset, seq = 2 stalls.
        let mut fresh_without_reset = Receiver::default();
        let mut applied = Vec::new();
        assert_eq!(
            fresh_without_reset.receive(2, click_down, |e| {
                applied.push(e);
                true
            }),
            0
        );
        assert!(applied.is_empty());

        // Sending Reset at seq = 2 advances the barrier so seq = 3 clicks apply immediately.
        let mut fresh_with_reset = Receiver::default();
        assert_eq!(
            fresh_with_reset.receive(2, InputEvent::Reset, |e| {
                applied.push(e);
                true
            }),
            2
        );
        assert_eq!(
            fresh_with_reset.receive(3, click_down, |e| {
                applied.push(e);
                true
            }),
            3
        );
        assert_eq!(applied, [InputEvent::Reset, click_down]);
    }
}

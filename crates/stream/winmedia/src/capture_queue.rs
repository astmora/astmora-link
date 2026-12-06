//! Bounded selection before capture resources enter conversion or encoding.
use anyhow::{ensure, Result};

pub(crate) const CAPTURE_POOL_BUFFERS: usize = 2;

#[cfg(test)]
pub(crate) fn should_emit_cached_frame(
    capture_fresh: bool,
    cache_valid: bool,
    refresh_pending: bool,
) -> bool {
    capture_fresh || (cache_valid && refresh_pending)
}

/// Holds at most `capacity` leases, keeping the newest and releasing stale ones.
/// The fixed budget prevents a busy producer from keeping the consumer draining.
pub(crate) fn select_queued<T>(
    mut selected: T,
    capacity: usize,
    mut next: impl FnMut() -> Result<Option<T>>,
    timestamp: impl Fn(&T) -> i64,
) -> Result<(T, usize)> {
    ensure!(capacity > 0, "capture queue capacity must be positive");
    let mut discarded = 0;
    for _ in 1..capacity {
        let Some(candidate) = next()? else { break };
        discarded += 1;
        if timestamp(&candidate) > timestamp(&selected) {
            selected = candidate;
        }
    }
    Ok((selected, discarded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    struct Lease {
        id: i64,
        dropped: Arc<Mutex<Vec<i64>>>,
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            self.dropped.lock().unwrap().push(self.id);
        }
    }
    fn lease(id: i64, dropped: &Arc<Mutex<Vec<i64>>>) -> Lease {
        Lease {
            id,
            dropped: dropped.clone(),
        }
    }
    #[test]
    fn pressure_delivers_newest_and_releases_stale_before_consumer() {
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let mut queued = VecDeque::from([lease(20, &dropped), lease(30, &dropped)]);
        let (chosen, skipped) = select_queued(
            lease(10, &dropped),
            CAPTURE_POOL_BUFFERS,
            || Ok(queued.pop_front()),
            |f| f.id,
        )
        .unwrap();
        assert_eq!((chosen.id, skipped), (20, 1));
        assert_eq!(*dropped.lock().unwrap(), vec![10]);
        assert_eq!(queued.front().unwrap().id, 30); // No unbounded drain.
        drop(chosen);
        assert_eq!(*dropped.lock().unwrap(), vec![10, 20]);
    }
    #[test]
    fn no_backlog_keeps_only_frame() {
        assert_eq!(select_queued(10, 2, || Ok(None), |f| *f).unwrap(), (10, 0));
    }
    #[test]
    fn older_or_equal_candidate_never_replaces_newer_frame() {
        for candidate in [5, 10] {
            assert_eq!(
                select_queued(10, 2, || Ok(Some(candidate)), |f| *f).unwrap(),
                (10, 1)
            );
        }
    }
    #[test]
    fn failed_next_acquisition_releases_held_lease() {
        let dropped = Arc::new(Mutex::new(Vec::new()));
        assert!(select_queued(
            lease(10, &dropped),
            2,
            || anyhow::bail!("native acquisition failure"),
            |f| f.id
        )
        .is_err());
        assert_eq!(*dropped.lock().unwrap(), vec![10]);
    }
    #[test]
    fn zero_capacity_is_rejected() {
        assert!(select_queued(10, 0, || Ok(None), |f| *f).is_err());
    }

    #[test]
    fn cached_capture_is_only_emitted_for_pending_refresh() {
        assert!(should_emit_cached_frame(true, false, false));
        assert!(should_emit_cached_frame(true, true, false));
        assert!(!should_emit_cached_frame(false, true, false));
        assert!(should_emit_cached_frame(false, true, true));
        assert!(!should_emit_cached_frame(false, false, true));
    }
}

//! Reuse compact output storage only after every consumer releases its frame.
use std::sync::Arc;

// Mailbox (2) + presenter (1) + decoder writer (1). This limits retained cache
// storage, not the number of frames that callers may keep alive.
const CACHE_SLOTS: usize = 4;

pub(crate) struct OutputBuffers {
    len: usize,
    slots: Vec<Arc<Vec<u8>>>,
    replace: usize,
}

impl OutputBuffers {
    #[cfg(test)]
    pub(crate) fn cached_buffers(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn new(len: usize) -> Self {
        Self {
            len,
            slots: Vec::with_capacity(CACHE_SLOTS),
            replace: 0,
        }
    }

    pub(crate) fn write(
        &mut self,
        fill: impl FnOnce(&mut [u8]) -> anyhow::Result<()>,
    ) -> anyhow::Result<Arc<Vec<u8>>> {
        let index = if let Some(index) = self
            .slots
            .iter_mut()
            .position(|slot| Arc::get_mut(slot).is_some())
        {
            index
        } else {
            let buffer = Arc::new(vec![0; self.len]);
            if self.slots.len() < CACHE_SLOTS {
                self.slots.push(buffer);
                self.slots.len() - 1
            } else {
                let index = self.replace;
                self.replace = (index + 1) % CACHE_SLOTS;
                // External owners keep the evicted allocation alive.
                self.slots[index] = buffer;
                index
            }
        };
        let slot = &mut self.slots[index];
        fill(Arc::get_mut(slot).expect("output buffer is exclusively owned"))?;
        Ok(Arc::clone(slot))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled(pool: &mut OutputBuffers, value: u8) -> Arc<Vec<u8>> {
        pool.write(|bytes| {
            bytes.fill(value);
            Ok(())
        })
        .unwrap()
    }

    #[test]
    fn released_storage_is_reused_but_clones_and_weak_owners_are_preserved() {
        let mut pool = OutputBuffers::new(12);
        assert!(pool.slots.is_empty());
        let first = filled(&mut pool, 17);
        let pointer = first.as_ptr();
        let clone = first.clone();
        drop(first);
        let second = filled(&mut pool, 33);
        assert_ne!(second.as_ptr(), pointer);
        assert_eq!(clone.as_slice(), &[17; 12]);
        drop(clone);
        let reused = filled(&mut pool, 49);
        assert_eq!(reused.as_ptr(), pointer);
        let weak = Arc::downgrade(&reused);
        drop(reused);
        let third = filled(&mut pool, 65);
        assert_ne!(third.as_ptr(), pointer);
        assert_eq!(weak.upgrade().unwrap().as_slice(), &[49; 12]);
    }

    #[test]
    fn retained_frames_outlive_cache_eviction_and_decoder_storage() {
        let mut pool = OutputBuffers::new(12);
        let held: Vec<_> = (0..12).map(|value| filled(&mut pool, value)).collect();
        assert_eq!(pool.slots.len(), CACHE_SLOTS);
        drop(pool);
        for (value, bytes) in held.into_iter().enumerate() {
            assert_eq!(bytes.as_slice(), &[value as u8; 12]);
        }
    }

    #[test]
    fn failed_writer_publishes_nothing_and_can_reuse_its_storage() {
        let mut pool = OutputBuffers::new(12);
        assert!(pool
            .write(|bytes| {
                bytes[0] = 255;
                anyhow::bail!("injected write failure")
            })
            .is_err());
        let pointer = pool.slots[0].as_ptr();
        let output = filled(&mut pool, 81);
        assert_eq!(output.as_ptr(), pointer);
        assert_eq!(output.as_slice(), &[81; 12]);
    }
}

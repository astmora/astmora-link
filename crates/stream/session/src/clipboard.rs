//! Bounded UTF-8 text clipboard sync state machine over `Kind::Control`.
//!
//! Privacy invariant: clipboard contents must never be logged or exported in metrics.

use crate::control;
use std::time::{Duration, Instant};

pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
const MAX_CHUNK_JSON_BYTES: usize = 960;
const MAX_CHUNKS: usize = 512;
const RETRY_INTERVAL: Duration = Duration::from_millis(100);
const MAX_ATTEMPTS: u8 = 4;

pub fn normalize_text(text: &str) -> String {
    if text.contains("\r\n") {
        text.replace("\r\n", "\n")
    } else {
        text.to_string()
    }
}

fn escaped_json_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

/// Splits UTF-8 text on valid char boundaries so every chunk's JSON-escaped
/// string (including quotes) fits within `MAX_CHUNK_JSON_BYTES`.
pub fn chunk_utf8(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut json_len = 2; // surrounding quotes
    for (idx, ch) in text.char_indices() {
        let ch_json = escaped_json_char_len(ch);
        if idx > start && json_len + ch_json > MAX_CHUNK_JSON_BYTES {
            chunks.push(text[start..idx].to_string());
            start = idx;
            json_len = 2;
        }
        json_len += ch_json;
    }
    if start < text.len() {
        chunks.push(text[start..].to_string());
    }
    chunks
}

struct PendingTransfer {
    id: u32,
    chunks: Vec<String>,
    attempts: u8,
    last_sent: Option<Instant>,
}

struct IncomingTransfer {
    id: u32,
    total: usize,
    received: usize,
    total_bytes: usize,
    slots: Vec<Option<String>>,
}

pub struct ClipboardSync {
    next_id: u32,
    last_text: Option<String>,
    outgoing: Option<PendingTransfer>,
    incoming: Option<IncomingTransfer>,
    last_completed_peer_id: Option<u32>,
}

impl Default for ClipboardSync {
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardSync {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            last_text: None,
            outgoing: None,
            incoming: None,
            last_completed_peer_id: None,
        }
    }

    /// Offers locally copied text for transmission to the peer.
    /// Returns `true` if a new transfer was queued.
    pub fn offer_local(&mut self, raw: &str) -> bool {
        let normalized = normalize_text(raw);
        if normalized.is_empty() || normalized.len() > MAX_CLIPBOARD_BYTES {
            return false;
        }
        if self.last_text.as_deref() == Some(normalized.as_str()) {
            return false;
        }
        let chunks = chunk_utf8(&normalized);
        if chunks.is_empty() || chunks.len() > MAX_CHUNKS {
            return false;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.last_text = Some(normalized);
        self.outgoing = Some(PendingTransfer {
            id,
            chunks,
            attempts: 0,
            last_sent: None,
        });
        true
    }

    /// Returns control packets due for initial send or retry.
    pub fn poll_send(&mut self, now: Instant) -> Vec<control::Msg> {
        let Some(pending) = self.outgoing.as_mut() else {
            return Vec::new();
        };
        let due = pending
            .last_sent
            .is_none_or(|prev| now.saturating_duration_since(prev) >= RETRY_INTERVAL);
        if !due {
            return Vec::new();
        }
        if pending.attempts >= MAX_ATTEMPTS {
            self.outgoing = None;
            return Vec::new();
        }
        pending.attempts += 1;
        pending.last_sent = Some(now);
        let total = pending.chunks.len() as u16;
        pending
            .chunks
            .iter()
            .enumerate()
            .map(|(idx, data)| control::Msg::ClipboardChunk {
                v: 1,
                id: pending.id,
                idx: idx as u16,
                total,
                data: data.clone(),
            })
            .collect()
    }

    pub fn on_ack(&mut self, id: u32) {
        if self.outgoing.as_ref().is_some_and(|p| p.id == id) {
            self.outgoing = None;
        }
    }

    /// Feeds one incoming chunk. Returns `(optional_ack, optional_completed_text)`.
    /// Completed text suppresses echo against `last_text`.
    pub fn on_chunk(
        &mut self,
        id: u32,
        idx: u16,
        total: u16,
        data: String,
    ) -> (Option<control::Msg>, Option<String>) {
        let total_usize = usize::from(total);
        let idx_usize = usize::from(idx);
        if id == 0
            || total == 0
            || total_usize > MAX_CHUNKS
            || idx_usize >= total_usize
            || data.len() > MAX_CLIPBOARD_BYTES
        {
            return (None, None);
        }
        if self.last_completed_peer_id == Some(id) {
            return (Some(control::Msg::ClipboardAck { v: 1, id }), None);
        }
        let reset_incoming = self
            .incoming
            .as_ref()
            .is_none_or(|inc| inc.id != id || inc.total != total_usize);
        if reset_incoming {
            self.incoming = Some(IncomingTransfer {
                id,
                total: total_usize,
                received: 0,
                total_bytes: 0,
                slots: vec![None; total_usize],
            });
        }
        let inc = self.incoming.as_mut().unwrap();
        if inc.slots[idx_usize].is_none() {
            let new_bytes = inc.total_bytes.saturating_add(data.len());
            if new_bytes > MAX_CLIPBOARD_BYTES {
                self.incoming = None;
                return (None, None);
            }
            inc.total_bytes = new_bytes;
            inc.slots[idx_usize] = Some(data);
            inc.received += 1;
        }
        if inc.received < inc.total {
            return (None, None);
        }
        let finished = self.incoming.take().unwrap();
        self.last_completed_peer_id = Some(id);
        let mut joined = String::with_capacity(finished.total_bytes);
        for slot in finished.slots {
            if let Some(part) = slot {
                joined.push_str(&part);
            }
        }
        let normalized = normalize_text(&joined);
        let ack = Some(control::Msg::ClipboardAck { v: 1, id });
        if normalized.is_empty()
            || normalized.len() > MAX_CLIPBOARD_BYTES
            || self.last_text.as_deref() == Some(normalized.as_str())
        {
            return (ack, None);
        }
        self.last_text = Some(normalized.clone());
        (ack, Some(normalized))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_utf8_preserves_multibyte_boundaries_and_bounds_encoded_size() {
        let mut sample = String::new();
        for i in 0..300 {
            sample.push_str(match i % 4 {
                0 => "你好世界🦀",
                1 => "\"quoted\\line\n\t",
                2 => "\x01\x1f",
                _ => "ascii_segment_",
            });
        }
        let chunks = chunk_utf8(&sample);
        assert!(chunks.len() > 1);
        let mut rebuilt = String::new();
        for (idx, c) in chunks.iter().enumerate() {
            let escaped = serde_json::to_string(c).unwrap();
            assert!(escaped.len() <= MAX_CHUNK_JSON_BYTES);
            let encoded = control::encode(&control::Msg::ClipboardChunk {
                v: 1,
                id: u32::MAX,
                idx: idx as u16,
                total: chunks.len() as u16,
                data: c.clone(),
            });
            assert!(encoded.len() < 1100, "encoded chunk len={}", encoded.len());
            rebuilt.push_str(c);
        }
        assert_eq!(rebuilt, sample);
    }

    #[test]
    fn sync_handles_reordering_retry_ack_and_echo_suppression() {
        let mut host = ClipboardSync::new();
        let mut viewer = ClipboardSync::new();
        let text = "hello\r\n".repeat(350);
        assert!(host.offer_local(&text));
        // Offering equivalent normalized text is suppressed.
        assert!(!host.offer_local(&text.replace("\r\n", "\n")));

        let t0 = Instant::now();
        let first_batch = host.poll_send(t0);
        assert!(first_batch.len() >= 2);
        // Immediate poll does not duplicate before retry interval.
        assert!(host.poll_send(t0 + Duration::from_millis(20)).is_empty());

        // Deliver chunks in reverse order, dropping the first packet initially.
        for msg in first_batch.iter().skip(1).rev() {
            if let control::Msg::ClipboardChunk {
                id,
                idx,
                total,
                data,
                ..
            } = msg
            {
                assert_eq!(
                    viewer.on_chunk(*id, *idx, *total, data.clone()),
                    (None, None)
                );
            }
        }
        // Retry delivers the dropped chunk and completes assembly.
        let retry_batch = host.poll_send(t0 + RETRY_INTERVAL);
        assert_eq!(retry_batch.len(), first_batch.len());
        let mut ack_id = None;
        let mut delivered = None;
        for msg in &retry_batch {
            if let control::Msg::ClipboardChunk {
                id,
                idx,
                total,
                data,
                ..
            } = msg
            {
                let (ack, done) = viewer.on_chunk(*id, *idx, *total, data.clone());
                if let Some(control::Msg::ClipboardAck { id, .. }) = ack {
                    ack_id = Some(id);
                }
                if let Some(s) = done {
                    delivered = Some(s);
                }
            }
        }
        let expected = text.replace("\r\n", "\n");
        assert_eq!(delivered.as_deref(), Some(expected.as_str()));
        // Writing the received text back locally must not echo back to host.
        assert!(!viewer.offer_local(&expected));

        // Duplicate chunk after completion still yields ACK without re-emitting text.
        if let control::Msg::ClipboardChunk {
            id,
            idx,
            total,
            data,
            ..
        } = &retry_batch[0]
        {
            let (ack, done) = viewer.on_chunk(*id, *idx, *total, data.clone());
            assert!(matches!(ack, Some(control::Msg::ClipboardAck { .. })));
            assert!(done.is_none());
        }

        host.on_ack(ack_id.unwrap());
        assert!(host.poll_send(t0 + RETRY_INTERVAL * 3).is_empty());
    }

    #[test]
    fn oversize_and_empty_text_are_rejected() {
        let mut sync = ClipboardSync::new();
        assert!(!sync.offer_local(""));
        assert!(!sync.offer_local(&"a".repeat(MAX_CLIPBOARD_BYTES + 1)));
        assert!(sync.offer_local(&"a".repeat(MAX_CLIPBOARD_BYTES)));
    }
}

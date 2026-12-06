use std::{
    collections::VecDeque,
    io::Read,
    sync::{
        RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use tokio::sync::broadcast;

use crate::models::{
    CaptureEvent, CaptureKind, CaptureListQuery, CapturedEntry, CapturedEntrySummary,
    CapturedHeader, DEFAULT_MAX_BODY_BYTES, DEFAULT_MAX_ENTRIES, MAX_MAX_BODY_BYTES,
    MAX_MAX_ENTRIES, MIN_MAX_ENTRIES, WsFrameRecord,
};

const MAX_WS_FRAMES_PER_ENTRY: usize = 500;
const SENSITIVE_HEADER_NAMES: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
];

pub struct CaptureStore {
    next_id: AtomicU64,
    max_entries: RwLock<usize>,
    entries: RwLock<VecDeque<CapturedEntry>>,
    events: broadcast::Sender<CaptureEvent>,
}

impl CaptureStore {
    pub fn new(max_entries: usize) -> Self {
        let clamped = max_entries.clamp(MIN_MAX_ENTRIES, MAX_MAX_ENTRIES);
        let (tx, _) = broadcast::channel(512);
        Self {
            next_id: AtomicU64::new(1),
            max_entries: RwLock::new(clamped),
            entries: RwLock::new(VecDeque::with_capacity(clamped.min(256))),
            events: tx,
        }
    }

    pub fn set_max_entries(&self, max_entries: usize) {
        let clamped = max_entries.clamp(MIN_MAX_ENTRIES, MAX_MAX_ENTRIES);
        *self.max_entries.write().unwrap() = clamped;
        let mut guard = self.entries.write().unwrap();
        while guard.len() > clamped {
            guard.pop_front();
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CaptureEvent> {
        self.events.subscribe()
    }

    pub fn emit_event(&self, event: CaptureEvent) {
        let _ = self.events.send(event);
    }

    pub fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn len(&self) -> usize {
        self.entries.read().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.read().unwrap().is_empty()
    }

    pub fn latest_id(&self) -> u64 {
        self.next_id.load(Ordering::Relaxed).saturating_sub(1)
    }

    pub fn insert(&self, mut entry: CapturedEntry) -> u64 {
        if entry.id == 0 {
            entry.id = self.alloc_id();
        }
        let id = entry.id;
        let summary = CapturedEntrySummary::from(&entry);
        let cap = *self.max_entries.read().unwrap();
        {
            let mut guard = self.entries.write().unwrap();
            while guard.len() >= cap {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
        let _ = self.events.send(CaptureEvent::EntryAdded { entry: summary });
        id
    }

    pub fn update<F>(&self, id: u64, f: F)
    where
        F: FnOnce(&mut CapturedEntry),
    {
        let summary_opt = {
            let mut guard = self.entries.write().unwrap();
            if let Some(entry) = guard.iter_mut().rev().find(|e| e.id == id) {
                f(entry);
                Some(CapturedEntrySummary::from(&*entry))
            } else {
                None
            }
        };
        if let Some(summary) = summary_opt {
            let _ = self
                .events
                .send(CaptureEvent::EntryUpdated { entry: summary });
        }
    }

    pub fn append_ws_frame(&self, id: u64, mut frame: WsFrameRecord) {
        let mut emitted = None;
        {
            let mut guard = self.entries.write().unwrap();
            if let Some(entry) = guard.iter_mut().rev().find(|e| e.id == id) {
                frame.seq = (entry.ws_frames.len() as u64) + 1;
                if entry.ws_frames.len() >= MAX_WS_FRAMES_PER_ENTRY {
                    entry.ws_frames.remove(0);
                }
                entry.ws_frames.push(frame.clone());
                emitted = Some(CapturedEntrySummary::from(&*entry));
            }
        }
        if let Some(summary) = emitted {
            let _ = self.events.send(CaptureEvent::WsFrame {
                entry_id: id,
                frame,
            });
            let _ = self
                .events
                .send(CaptureEvent::EntryUpdated { entry: summary });
        }
    }

    pub fn clear(&self) {
        self.entries.write().unwrap().clear();
        let _ = self.events.send(CaptureEvent::Cleared {
            scope: "http".to_string(),
        });
    }

    pub fn list(&self, query: &CaptureListQuery) -> Vec<CapturedEntrySummary> {
        let limit = query.limit.unwrap_or(500).clamp(1, MAX_MAX_ENTRIES);
        let q = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let method_f = query
            .method
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_uppercase);
        let host_f = query
            .host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let status_f = query
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let kind_f = query
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let guard = self.entries.read().unwrap();
        let mut matched: Vec<CapturedEntrySummary> = guard
            .iter()
            .rev()
            .filter(|e| {
                if let Some(after) = query.after_id
                    && e.id <= after
                {
                    return false;
                }
                if let Some(ref m) = method_f
                    && e.method.to_ascii_uppercase() != *m
                {
                    return false;
                }
                if let Some(ref h) = host_f
                    && !e.host.to_ascii_lowercase().contains(h)
                {
                    return false;
                }
                if let Some(ref k) = kind_f
                    && !kind_matches(e.kind, k)
                {
                    return false;
                }
                if let Some(ref sf) = status_f
                    && !status_matches(e, sf)
                {
                    return false;
                }
                if let Some(ref needle) = q {
                    let hay_hit = e.url.to_ascii_lowercase().contains(needle)
                        || e.host.to_ascii_lowercase().contains(needle)
                        || e.path.to_ascii_lowercase().contains(needle)
                        || e.method.to_ascii_lowercase().contains(needle)
                        || e.sni
                            .as_deref()
                            .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
                        || e.status.is_some_and(|st| st.to_string().contains(needle))
                        || e.error
                            .as_deref()
                            .is_some_and(|err| err.to_ascii_lowercase().contains(needle));
                    if !hay_hit {
                        return false;
                    }
                }
                true
            })
            .take(limit)
            .map(CapturedEntrySummary::from)
            .collect();
        matched.reverse();
        matched
    }

    pub fn get(&self, id: u64, redact: bool) -> Option<CapturedEntry> {
        let guard = self.entries.read().unwrap();
        let mut entry = guard.iter().rev().find(|e| e.id == id)?.clone();
        if redact {
            redact_entry_headers(&mut entry);
        }
        Some(entry)
    }

    pub fn snapshot_all(&self, redact: bool) -> Vec<CapturedEntry> {
        let guard = self.entries.read().unwrap();
        guard
            .iter()
            .cloned()
            .map(|mut e| {
                if redact {
                    redact_entry_headers(&mut e);
                }
                e
            })
            .collect()
    }
}

impl Default for CaptureStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES)
    }
}

fn kind_matches(kind: CaptureKind, filter: &str) -> bool {
    match filter {
        "http" => kind == CaptureKind::Http,
        "https" => kind == CaptureKind::Https,
        "ws" | "websocket" | "web_socket" => kind == CaptureKind::WebSocket,
        "tls" | "tls_tunnel" => kind == CaptureKind::TlsTunnel,
        "tcp" | "tcp_tunnel" => kind == CaptureKind::TcpTunnel,
        _ => true,
    }
}

fn status_matches(entry: &CapturedEntry, filter: &str) -> bool {
    match filter {
        "2xx" => entry.status.is_some_and(|s| (200..300).contains(&s)),
        "3xx" => entry.status.is_some_and(|s| (300..400).contains(&s)),
        "4xx" => entry.status.is_some_and(|s| (400..500).contains(&s)),
        "5xx" => entry.status.is_some_and(|s| (500..600).contains(&s)),
        "err" | "error" => entry.error.is_some() || entry.status.is_some_and(|s| s >= 400),
        other => {
            if let Ok(code) = other.parse::<u16>() {
                entry.status == Some(code)
            } else {
                true
            }
        }
    }
}

pub fn is_sensitive_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    SENSITIVE_HEADER_NAMES.contains(&lower.as_str())
}

pub fn redact_headers(headers: &mut [CapturedHeader]) {
    for h in headers.iter_mut() {
        if is_sensitive_header(&h.name) {
            h.value = redact_value(&h.value);
        }
    }
}

fn redact_value(val: &str) -> String {
    let trimmed = val.trim();
    if trimmed.len() <= 8 {
        return "[REDACTED]".to_string();
    }
    if let Some((scheme, rest)) = trimmed.split_once(' ')
        && rest.len() > 6
    {
        return format!("{scheme} {}***[REDACTED]", &rest[..4]);
    }
    format!("{}***[REDACTED]", &trimmed[..4])
}

pub fn redact_entry_headers(entry: &mut CapturedEntry) {
    redact_headers(&mut entry.request_headers);
    redact_headers(&mut entry.response_headers);
}

#[derive(Debug, Default)]
pub struct DecodedBodyPreview {
    pub content_type: Option<String>,
    pub text: Option<String>,
    pub b64: Option<String>,
}

/// Decodes an HTTP request/response body for inspector preview:
/// - Automatically decompresses `gzip` / `deflate` when `Content-Encoding` indicates it (bounded against zip bombs)
/// - Produces `text` for valid UTF-8 payloads (JSON/HTML/text/form/XML), or `b64` for binary payloads.
pub fn decode_body_preview(
    raw: &[u8],
    headers: &[CapturedHeader],
    max_preview_bytes: usize,
) -> DecodedBodyPreview {
    let cap = max_preview_bytes.clamp(1024, MAX_MAX_BODY_BYTES);
    let content_type = headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.clone());
    if raw.is_empty() {
        return DecodedBodyPreview {
            content_type,
            text: None,
            b64: None,
        };
    }

    let encoding = headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("content-encoding"))
        .map(|h| h.value.to_ascii_lowercase())
        .unwrap_or_default();

    let decompressed = if encoding.contains("gzip") {
        decompress_bounded(GzDecoder::new(raw), cap)
    } else if encoding.contains("deflate") {
        decompress_bounded(ZlibDecoder::new(raw), cap)
            .or_else(|| decompress_bounded(DeflateDecoder::new(raw), cap))
    } else {
        None
    };

    let view_bytes: &[u8] = decompressed.as_deref().unwrap_or(raw);
    let sliced = if view_bytes.len() > cap {
        &view_bytes[..cap]
    } else {
        view_bytes
    };

    if looks_like_text(sliced, content_type.as_deref())
        && let Some(text) = lossy_or_utf8_prefix(sliced)
    {
        return DecodedBodyPreview {
            content_type,
            text: Some(text),
            b64: None,
        };
    }

    let b64_slice = if raw.len() > DEFAULT_MAX_BODY_BYTES.min(cap) {
        &raw[..DEFAULT_MAX_BODY_BYTES.min(cap)]
    } else {
        raw
    };
    DecodedBodyPreview {
        content_type,
        text: None,
        b64: Some(B64.encode(b64_slice)),
    }
}

fn decompress_bounded<R: Read>(reader: R, max_bytes: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    limited.read_to_end(&mut out).ok()?;
    if out.len() > max_bytes {
        out.truncate(max_bytes);
    }
    Some(out)
}

fn looks_like_text(bytes: &[u8], content_type: Option<&str>) -> bool {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("image/")
            || lower.contains("video/")
            || lower.contains("audio/")
            || lower.contains("octet-stream")
            || lower.contains("protobuf")
            || lower.contains("grpc")
        {
            return false;
        }
        if lower.starts_with("text/")
            || lower.contains("json")
            || lower.contains("xml")
            || lower.contains("javascript")
            || lower.contains("x-www-form-urlencoded")
            || lower.contains("svg")
        {
            return !bytes.contains(&0);
        }
    }
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

fn lossy_or_utf8_prefix(bytes: &[u8]) -> Option<String> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Some(s.to_string()),
        Err(e) => {
            let valid = e.valid_up_to();
            if valid > 0 && valid + 4 >= bytes.len() {
                std::str::from_utf8(&bytes[..valid])
                    .ok()
                    .map(str::to_string)
            } else {
                None
            }
        }
    }
}

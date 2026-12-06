use serde::{Deserialize, Serialize};

pub const DEFAULT_NETCAP_PROXY_LISTEN: &str = "127.0.0.1:18888";
pub const DEFAULT_MAX_ENTRIES: usize = 1000;
pub const MIN_MAX_ENTRIES: usize = 50;
pub const MAX_MAX_ENTRIES: usize = 5000;
pub const DEFAULT_MAX_BODY_BYTES: usize = 262_144;
pub const MAX_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetcapConfig {
    pub enabled: bool,
    pub mitm_enabled: bool,
    pub capture_userspace_proxy: bool,
    pub capture_tun: bool,
    pub proxy_listen: Option<String>,
    pub insecure_upstream: bool,
    pub redact_secrets: bool,
    pub max_entries: usize,
    pub max_body_bytes: usize,
    pub include_hosts: Vec<String>,
    pub exclude_hosts: Vec<String>,
}

impl Default for NetcapConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mitm_enabled: true,
            capture_userspace_proxy: true,
            capture_tun: true,
            proxy_listen: Some(DEFAULT_NETCAP_PROXY_LISTEN.to_string()),
            insecure_upstream: false,
            redact_secrets: false,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            include_hosts: Vec::new(),
            exclude_hosts: Vec::new(),
        }
    }
}

impl NetcapConfig {
    pub fn normalized(mut self) -> Self {
        self.max_entries = self.max_entries.clamp(MIN_MAX_ENTRIES, MAX_MAX_ENTRIES);
        self.max_body_bytes = self.max_body_bytes.clamp(1024, MAX_MAX_BODY_BYTES);
        self.include_hosts = self
            .include_hosts
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        self.exclude_hosts = self
            .exclude_hosts
            .into_iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        self.proxy_listen = self
            .proxy_listen
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    pub fn matches_mitm_host(&self, host: &str) -> bool {
        let lower = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        if lower.is_empty() {
            return false;
        }
        if self
            .exclude_hosts
            .iter()
            .any(|pat| host_pattern_matches(&lower, pat))
        {
            return false;
        }
        if self.include_hosts.is_empty() {
            return true;
        }
        self.include_hosts
            .iter()
            .any(|pat| host_pattern_matches(&lower, pat))
    }
}

pub fn host_pattern_matches(host: &str, pattern: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    if p.is_empty() {
        return false;
    }
    if p == "*" {
        return true;
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        return host == suffix || host.ends_with(&format!(".{suffix}"));
    }
    if p.starts_with('.') {
        let bare = &p[1..];
        return host == bare || host.ends_with(&p);
    }
    host == p || host.ends_with(&format!(".{p}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureKind {
    Http,
    Https,
    WebSocket,
    TlsTunnel,
    TcpTunnel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSource {
    CaptureProxy,
    UserspaceProxy,
    Replay,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsFrameRecord {
    pub seq: u64,
    pub timestamp_ms: i64,
    /// `"client"` (client -> server) or `"server"` (server -> client).
    pub direction: String,
    /// `"text"`, `"binary"`, `"ping"`, `"pong"`, `"close"`, `"cont"`.
    pub opcode: String,
    pub payload_len: usize,
    pub text_preview: Option<String>,
    pub payload_b64: Option<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedEntry {
    pub id: u64,
    pub kind: CaptureKind,
    pub source: CaptureSource,
    pub route_via: String,
    pub client_addr: String,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub scheme: String,
    pub method: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub url: String,
    pub http_version: String,
    pub sni: Option<String>,
    pub status: Option<u16>,
    pub status_text: Option<String>,
    pub request_headers: Vec<CapturedHeader>,
    pub request_body_size: usize,
    pub request_body_truncated: bool,
    pub request_body_text: Option<String>,
    pub request_body_b64: Option<String>,
    pub request_content_type: Option<String>,
    pub response_headers: Vec<CapturedHeader>,
    pub response_body_size: usize,
    pub response_body_truncated: bool,
    pub response_body_text: Option<String>,
    pub response_body_b64: Option<String>,
    pub response_content_type: Option<String>,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub error: Option<String>,
    pub ws_frames: Vec<WsFrameRecord>,
    pub ws_open: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedEntrySummary {
    pub id: u64,
    pub kind: CaptureKind,
    pub source: CaptureSource,
    pub route_via: String,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub scheme: String,
    pub method: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub url: String,
    pub sni: Option<String>,
    pub status: Option<u16>,
    pub request_body_size: usize,
    pub response_body_size: usize,
    pub response_content_type: Option<String>,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub error: Option<String>,
    pub ws_frame_count: usize,
    pub ws_open: bool,
}

impl From<&CapturedEntry> for CapturedEntrySummary {
    fn from(e: &CapturedEntry) -> Self {
        Self {
            id: e.id,
            kind: e.kind,
            source: e.source,
            route_via: e.route_via.clone(),
            started_at_ms: e.started_at_ms,
            duration_ms: e.duration_ms,
            scheme: e.scheme.clone(),
            method: e.method.clone(),
            host: e.host.clone(),
            port: e.port,
            path: e.path.clone(),
            url: e.url.clone(),
            sni: e.sni.clone(),
            status: e.status,
            request_body_size: e.request_body_size,
            response_body_size: e.response_body_size,
            response_content_type: e.response_content_type.clone(),
            tx_bytes: e.tx_bytes,
            rx_bytes: e.rx_bytes,
            error: e.error.clone(),
            ws_frame_count: e.ws_frames.len(),
            ws_open: e.ws_open,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CaptureEvent {
    EntryAdded {
        entry: CapturedEntrySummary,
    },
    EntryUpdated {
        entry: CapturedEntrySummary,
    },
    WsFrame {
        entry_id: u64,
        frame: WsFrameRecord,
    },
    Cleared {
        scope: String,
    },
    ConfigUpdated {
        config: NetcapConfig,
        proxy_bound_addr: Option<String>,
        proxy_error: Option<String>,
    },
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CaptureListQuery {
    pub q: Option<String>,
    pub method: Option<String>,
    pub status: Option<String>,
    pub host: Option<String>,
    pub kind: Option<String>,
    pub after_id: Option<u64>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaInfo {
    pub subject: String,
    pub sha256_fingerprint: String,
    pub subject_hash_old: String,
    pub android_filename: String,
    pub not_before_ms: i64,
    pub not_after_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct L3FlowSummary {
    pub key: String,
    pub proto: String,
    pub src_ip: String,
    pub src_port: u16,
    pub dst_ip: String,
    pub dst_port: u16,
    pub domain: Option<String>,
    pub sni: Option<String>,
    pub tx_packets: u64,
    pub rx_packets: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnsRecordSummary {
    pub timestamp_ms: i64,
    pub domain: String,
    pub answers: Vec<String>,
    pub rcode: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PcapStatsSnapshot {
    pub packet_count: usize,
    pub total_bytes: usize,
    pub dropped_packets: u64,
    pub flow_count: usize,
    pub dns_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetcapStatusSnapshot {
    pub ok: bool,
    pub config: NetcapConfig,
    pub proxy_bound_addr: Option<String>,
    pub proxy_error: Option<String>,
    pub entry_count: usize,
    pub latest_id: u64,
    pub pcap: PcapStatsSnapshot,
    pub ca: CaInfo,
    pub lan_ips: Vec<String>,
    pub userspace_proxy_addr: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReplayRequestOverride {
    pub method: Option<String>,
    pub url: Option<String>,
    pub headers: Option<Vec<CapturedHeader>>,
    pub body_text: Option<String>,
    pub body_b64: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct NetcapConfigPatch {
    pub enabled: Option<bool>,
    pub mitm_enabled: Option<bool>,
    pub capture_userspace_proxy: Option<bool>,
    pub capture_tun: Option<bool>,
    pub proxy_listen: Option<Option<String>>,
    pub insecure_upstream: Option<bool>,
    pub redact_secrets: Option<bool>,
    pub max_entries: Option<usize>,
    pub max_body_bytes: Option<usize>,
    pub include_hosts: Option<Vec<String>>,
    pub exclude_hosts: Option<Vec<String>>,
}

impl Default for NetcapConfigPatch {
    fn default() -> Self {
        Self {
            enabled: None,
            mitm_enabled: None,
            capture_userspace_proxy: None,
            capture_tun: None,
            proxy_listen: None,
            insecure_upstream: None,
            redact_secrets: None,
            max_entries: None,
            max_body_bytes: None,
            include_hosts: None,
            exclude_hosts: None,
        }
    }
}

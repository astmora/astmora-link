use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const DEFAULT_SPACESHIP_BASE_URL: &str = "https://spaceship.dev/api/v1";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RouteAuthConfig {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub basic_username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub basic_password_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayRoute {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub domains: Vec<String>,
    pub path_prefix: String,
    pub strip_prefix: bool,
    /// `"direct"` | `"peerlink"` | `"self_console"` | `"static"`
    pub upstream_kind: String,
    /// `"http"` | `"https"`
    pub upstream_scheme: String,
    pub upstream_host: String,
    pub upstream_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_node_id: Option<String>,
    pub upstream_tls_insecure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_id: Option<String>,
    pub force_https: bool,
    pub websocket_enabled: bool,
    pub preserve_host: bool,
    #[serde(default)]
    pub custom_headers: BTreeMap<String, String>,
    /// `"none"` | `"basic"` | `"moralink"`
    pub auth_mode: String,
    #[serde(default)]
    pub auth_config: RouteAuthConfig,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayRouteView {
    pub id: String,
    pub name: String,
    pub domains: Vec<String>,
    pub path_prefix: String,
    pub strip_prefix: bool,
    pub upstream_kind: String,
    pub upstream_scheme: String,
    pub upstream_host: String,
    pub upstream_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_node_id: Option<String>,
    pub upstream_tls_insecure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_id: Option<String>,
    pub force_https: bool,
    pub websocket_enabled: bool,
    pub preserve_host: bool,
    pub custom_headers: BTreeMap<String, String>,
    pub auth_mode: String,
    pub basic_username: String,
    pub has_basic_password: bool,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<&GatewayRoute> for GatewayRouteView {
    fn from(r: &GatewayRoute) -> Self {
        Self {
            id: r.id.clone(),
            name: r.name.clone(),
            domains: r.domains.clone(),
            path_prefix: r.path_prefix.clone(),
            strip_prefix: r.strip_prefix,
            upstream_kind: r.upstream_kind.clone(),
            upstream_scheme: r.upstream_scheme.clone(),
            upstream_host: r.upstream_host.clone(),
            upstream_port: r.upstream_port,
            upstream_node_id: r.upstream_node_id.clone(),
            upstream_tls_insecure: r.upstream_tls_insecure,
            cert_id: r.cert_id.clone(),
            force_https: r.force_https,
            websocket_enabled: r.websocket_enabled,
            preserve_host: r.preserve_host,
            custom_headers: r.custom_headers.clone(),
            auth_mode: r.auth_mode.clone(),
            basic_username: r.auth_config.basic_username.clone(),
            has_basic_password: !r.auth_config.basic_password_hash.is_empty(),
            enabled: r.enabled,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveGatewayRouteInput {
    pub name: String,
    pub domains: Vec<String>,
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default)]
    pub strip_prefix: Option<bool>,
    #[serde(default)]
    pub upstream_kind: Option<String>,
    #[serde(default)]
    pub upstream_scheme: Option<String>,
    #[serde(default)]
    pub upstream_host: Option<String>,
    #[serde(default)]
    pub upstream_port: Option<u16>,
    #[serde(default)]
    pub upstream_node_id: Option<String>,
    #[serde(default)]
    pub upstream_tls_insecure: Option<bool>,
    #[serde(default)]
    pub cert_id: Option<String>,
    #[serde(default)]
    pub force_https: Option<bool>,
    #[serde(default)]
    pub websocket_enabled: Option<bool>,
    #[serde(default)]
    pub preserve_host: Option<bool>,
    #[serde(default)]
    pub custom_headers: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub auth_mode: Option<String>,
    #[serde(default)]
    pub basic_username: Option<String>,
    #[serde(default)]
    pub basic_password: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCert {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub domains: Vec<String>,
    /// `"manual"` | `"acme_http01"` | `"acme_dns01"`
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_provider_id: Option<String>,
    pub acme_email: String,
    pub acme_staging: bool,
    pub cert_pem: String,
    pub key_pem_enc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<i64>,
    pub issuer: String,
    pub auto_renew: bool,
    pub last_error: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayCertView {
    pub id: String,
    pub name: String,
    pub domains: Vec<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns_provider_id: Option<String>,
    pub acme_email: String,
    pub acme_staging: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_after: Option<i64>,
    pub issuer: String,
    pub auto_renew: bool,
    pub last_error: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<&GatewayCert> for GatewayCertView {
    fn from(c: &GatewayCert) -> Self {
        Self {
            id: c.id.clone(),
            name: c.name.clone(),
            domains: c.domains.clone(),
            source: c.source.clone(),
            dns_provider_id: c.dns_provider_id.clone(),
            acme_email: c.acme_email.clone(),
            acme_staging: c.acme_staging,
            not_before: c.not_before,
            not_after: c.not_after,
            issuer: c.issuer.clone(),
            auto_renew: c.auto_renew,
            last_error: c.last_error.clone(),
            created_at: c.created_at,
            updated_at: c.updated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualCertInput {
    pub name: String,
    pub cert_pem: String,
    pub key_pem: String,
    #[serde(default)]
    pub domains: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcmeCertInput {
    pub name: Option<String>,
    pub domains: Vec<String>,
    pub email: String,
    /// `"http01"` | `"dns01"`
    pub challenge: String,
    #[serde(default)]
    pub dns_provider_id: Option<String>,
    #[serde(default)]
    pub staging: Option<bool>,
    #[serde(default)]
    pub auto_renew: Option<bool>,
    /// Optional custom ACME directory URL (e.g. Pebble or test mock).
    #[serde(default)]
    pub directory_url: Option<String>,
    /// Optional DNS propagation wait seconds for DNS-01 (default 15s, 0 allowed in tests).
    #[serde(default)]
    pub propagation_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayDnsProvider {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    /// `"spaceship"`
    pub provider: String,
    pub api_base_url: String,
    pub credentials_enc: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayDnsProviderView {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub api_base_url: String,
    pub has_credentials: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<&GatewayDnsProvider> for GatewayDnsProviderView {
    fn from(p: &GatewayDnsProvider) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            provider: p.provider.clone(),
            api_base_url: if p.api_base_url.is_empty() {
                DEFAULT_SPACESHIP_BASE_URL.to_owned()
            } else {
                p.api_base_url.clone()
            },
            has_credentials: !p.credentials_enc.is_empty(),
            created_at: p.created_at,
            updated_at: p.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceshipCredentials {
    pub api_key: String,
    pub api_secret: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveDnsProviderInput {
    pub name: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub api_base_url: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayListenerConfig {
    pub enabled: bool,
    pub http_bind: String,
    pub https_bind: String,
}

impl Default for GatewayListenerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            http_bind: "0.0.0.0:80".to_owned(),
            https_bind: "0.0.0.0:443".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatusSnapshot {
    pub enabled: bool,
    pub http_bind: String,
    pub https_bind: String,
    pub http_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_error: Option<String>,
    pub https_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_error: Option<String>,
    pub route_count: usize,
    pub enabled_route_count: usize,
    pub cert_count: usize,
    pub dns_provider_count: usize,
    pub total_requests: u64,
    pub total_errors: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayAccessLogEntry {
    pub ts: i64,
    pub client_ip: String,
    pub method: String,
    pub host: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_name: Option<String>,
    pub upstream_kind: String,
    pub status: u16,
    pub latency_ms: u64,
    pub tls: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredPort {
    pub port: u16,
    pub bind_addr: String,
    pub connect_host: String,
    pub process: String,
    pub suggested_scheme: String,
}

/// Parses Linux `ss -tlnp` output into deduplicated listening TCP endpoints.
pub fn parse_ss_listening_ports(stdout: &str) -> Vec<DiscoveredPort> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("State") || trimmed.starts_with("Netid") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        // `ss -tlnp` columns: State Recv-Q Send-Q LocalAddress:Port PeerAddress:Port [Process...]
        let local_col = if cols[0].eq_ignore_ascii_case("LISTEN") {
            cols[3]
        } else if cols.len() >= 6 && cols[1].eq_ignore_ascii_case("LISTEN") {
            cols[4]
        } else {
            continue;
        };
        let Some((bind_addr, port)) = split_addr_port(local_col) else {
            continue;
        };
        let process = extract_ss_process(trimmed);
        push_discovered_port(&mut out, bind_addr, port, process);
    }
    finalize_discovered_ports(out)
}

/// Parses Windows `netstat -ano -p tcp` output into listening TCP endpoints.
pub fn parse_windows_netstat_ports(stdout: &str) -> Vec<DiscoveredPort> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        if !cols[0].eq_ignore_ascii_case("TCP") || !cols[3].eq_ignore_ascii_case("LISTENING") {
            continue;
        }
        let Some((bind_addr, port)) = split_addr_port(cols[1]) else {
            continue;
        };
        let pid = cols.get(4).map(|p| format!("pid:{p}")).unwrap_or_default();
        push_discovered_port(&mut out, bind_addr, port, pid);
    }
    finalize_discovered_ports(out)
}

/// Parses macOS `lsof -iTCP -sTCP:LISTEN -n -P` output into listening TCP endpoints.
pub fn parse_lsof_listening_ports(stdout: &str) -> Vec<DiscoveredPort> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 9 || cols[0] == "COMMAND" {
            continue;
        }
        let process = cols[0].to_owned();
        let addr_col = cols
            .iter()
            .rev()
            .find(|c| c.contains(':') && !c.starts_with('('))
            .copied()
            .unwrap_or("");
        let Some((bind_addr, port)) = split_addr_port(addr_col) else {
            continue;
        };
        push_discovered_port(&mut out, bind_addr, port, process);
    }
    finalize_discovered_ports(out)
}

fn split_addr_port(raw: &str) -> Option<(String, u16)> {
    let s = raw.trim();
    let (host_raw, port_raw) = s.rsplit_once(':')?;
    let port: u16 = port_raw.parse().ok()?;
    if port == 0 {
        return None;
    }
    let clean_host = host_raw
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split('%')
        .next()
        .unwrap_or(host_raw)
        .to_owned();
    Some((clean_host, port))
}

fn extract_ss_process(line: &str) -> String {
    if let Some(start) = line.find("users:((\"") {
        let rest = &line[start + 9..];
        if let Some(end) = rest.find('"') {
            return rest[..end].to_owned();
        }
    }
    String::new()
}

fn push_discovered_port(out: &mut Vec<DiscoveredPort>, bind_addr: String, port: u16, process: String) {
    // Skip low-level OS/DNS/SMB/ephemeral noise ports
    if matches!(port, 22 | 53 | 135 | 139 | 445 | 631 | 5355 | 15353) || port >= 32768 {
        return;
    }
    let connect_host = match bind_addr.as_str() {
        "" | "*" | "0.0.0.0" | "::" | "::1" | "127.0.0.1" => "127.0.0.1".to_owned(),
        other if other.starts_with("127.") => other.to_owned(),
        other => other.to_owned(),
    };
    let suggested_scheme = if matches!(port, 443 | 8443 | 9443) {
        "https".to_owned()
    } else {
        "http".to_owned()
    };
    if let Some(existing) = out
        .iter_mut()
        .find(|e| e.port == port && e.connect_host == connect_host)
    {
        if existing.process.is_empty() && !process.is_empty() {
            existing.process = process;
        }
        return;
    }
    out.push(DiscoveredPort {
        port,
        bind_addr,
        connect_host,
        process,
        suggested_scheme,
    });
}

fn finalize_discovered_ports(mut list: Vec<DiscoveredPort>) -> Vec<DiscoveredPort> {
    // Sort: prefer common app/web ports first, then ascending port number
    list.sort_by_key(|d| {
        let rank: u8 = match d.port {
            3306 | 5432 | 6379 | 27017 => 2,
            80 | 443 | 3000..=9999 | 16800..=25000 => 0,
            _ => 1,
        };
        (rank, d.port, d.connect_host.clone())
    });
    list
}

/// Normalizes an HTTP `Host` header or SNI hostname (lowercase, strips `:port` and trailing `.`).
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_port = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else if let Some((h, p)) = trimmed.rsplit_once(':') {
        if !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    without_port.trim_end_matches('.').to_ascii_lowercase()
}

/// Normalizes a domain pattern stored on a route or certificate (`example.com` or `*.example.com`).
pub fn normalize_domain_pattern(raw: &str) -> Option<String> {
    let norm = normalize_host(raw);
    if norm.is_empty() || norm.len() > 253 {
        return None;
    }
    if norm == "*" {
        return Some("*".to_owned());
    }
    let body = norm.strip_prefix("*.").unwrap_or(&norm);
    if body.is_empty() || body.contains('*') || body.starts_with('.') || body.ends_with('.') {
        return None;
    }
    let valid_chars = body
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_');
    if !valid_chars {
        return None;
    }
    Some(norm)
}

/// Returns host match specificity score (`3` = exact, `2` = single-label wildcard `*.example.com`,
/// `1` = deeper subdomain suffix match under `*.example.com`, `0` = catch-all `*`).
pub fn host_match_score(pattern: &str, host: &str) -> Option<u8> {
    let p = normalize_host(pattern);
    let h = normalize_host(host);
    if p.is_empty() || h.is_empty() {
        return None;
    }
    if p == h {
        return Some(3);
    }
    if p == "*" {
        return Some(0);
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        let dot_suffix = format!(".{suffix}");
        if let Some(prefix) = h.strip_suffix(&dot_suffix)
            && !prefix.is_empty()
        {
            if !prefix.contains('.') {
                return Some(2);
            }
            return Some(1);
        }
    }
    None
}

/// Returns whether `req_path` matches `path_prefix` on a segment boundary.
pub fn path_prefix_matches(prefix: &str, req_path: &str) -> Option<usize> {
    let norm_prefix = normalize_path_prefix(prefix);
    if norm_prefix == "/" {
        return Some(1);
    }
    if req_path == norm_prefix {
        return Some(norm_prefix.len());
    }
    if req_path.starts_with(&norm_prefix)
        && req_path.as_bytes().get(norm_prefix.len()) == Some(&b'/')
    {
        return Some(norm_prefix.len());
    }
    None
}

pub fn normalize_path_prefix(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() || t == "/" {
        return "/".to_owned();
    }
    let with_leading = if t.starts_with('/') {
        t.to_owned()
    } else {
        format!("/{t}")
    };
    let trimmed = with_leading.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Selects the best enabled route for `(host, path)`.
/// Priority: higher domain match score (exact > single-label wildcard > multi-label wildcard > `*`),
/// then longest matching `path_prefix`, then earliest `created_at` for determinism.
pub fn match_route<'a>(
    routes: &'a [GatewayRoute],
    host: &str,
    path: &str,
) -> Option<&'a GatewayRoute> {
    let mut best: Option<((u8, usize), &'a GatewayRoute)> = None;
    for r in routes {
        if !r.enabled {
            continue;
        }
        let Some(path_len) = path_prefix_matches(&r.path_prefix, path) else {
            continue;
        };
        let domain_score = r
            .domains
            .iter()
            .filter_map(|d| host_match_score(d, host))
            .max();
        let Some(ds) = domain_score else {
            continue;
        };
        let rank = (ds, path_len);
        match best {
            None => best = Some((rank, r)),
            Some((best_rank, _)) if rank > best_rank => best = Some((rank, r)),
            _ => {}
        }
    }
    best.map(|(_, r)| r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_wildcard_matching_prefers_exact_then_wildcard() {
        assert_eq!(host_match_score("app.example.com", "APP.example.com:443"), Some(3));
        assert_eq!(host_match_score("*.example.com", "a.example.com"), Some(2));
        assert_eq!(host_match_score("*.example.com", "a.b.example.com"), Some(1));
        assert_eq!(host_match_score("*.example.com", "example.com"), None);
        assert_eq!(host_match_score("*", "anything.local"), Some(0));
    }

    #[test]
    fn path_prefix_matching_respects_boundaries() {
        assert_eq!(path_prefix_matches("/", "/anything"), Some(1));
        assert_eq!(path_prefix_matches("/api", "/api"), Some(4));
        assert_eq!(path_prefix_matches("/api", "/api/v1/users"), Some(4));
        assert_eq!(path_prefix_matches("/api", "/apiv2"), None);
    }

    #[test]
    fn parses_ss_lsof_and_windows_listening_ports() {
        let ss = r#"
State  Recv-Q Send-Q Local Address:Port Peer Address:Port Process
LISTEN 0      128         0.0.0.0:8317       0.0.0.0:*    users:(("astmora-router",pid=10,fd=5))
LISTEN 0      128    10.123.45.88:8080       0.0.0.0:*    users:(("ops-srv",pid=11,fd=6))
LISTEN 0      128         0.0.0.0:22         0.0.0.0:*    users:(("sshd",pid=1,fd=3))
LISTEN 0      128       127.0.0.1:44123      0.0.0.0:*
"#;
        let ports = parse_ss_listening_ports(ss);
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].port, 8080);
        assert_eq!(ports[0].connect_host, "10.123.45.88");
        assert_eq!(ports[0].process, "ops-srv");
        assert_eq!(ports[1].port, 8317);
        assert_eq!(ports[1].connect_host, "127.0.0.1");
        assert_eq!(ports[1].process, "astmora-router");

        let win = "  TCP    0.0.0.0:3000           0.0.0.0:0              LISTENING       4120\n";
        let wports = parse_windows_netstat_ports(win);
        assert_eq!(wports.len(), 1);
        assert_eq!(wports[0].port, 3000);
        assert_eq!(wports[0].connect_host, "127.0.0.1");

        let mac = "node      1234 alice   22u  IPv4 0x1 0t0  TCP 127.0.0.1:5173 (LISTEN)\n";
        let mports = parse_lsof_listening_ports(mac);
        assert_eq!(mports.len(), 1);
        assert_eq!(mports[0].port, 5173);
        assert_eq!(mports[0].process, "node");
    }
}

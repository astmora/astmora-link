//! Pure-Rust Elasticsearch / OpenSearch Ops driver with HTTP/HTTPS + proxy_chain tunneling,
//! Basic / ApiKey / Bearer authentication, self-signed TLS bypass (`tls_skip_verify`),
//! ES 6/7/8/9 & OpenSearch compatibility, secret redaction, and ergonomic CLI + DevTool support.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

use base64::Engine as _;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    backend::{OpsBackend, ResolvedOpsAsset},
    error::{OpsError, OpsResult},
    proxy_chain,
    registry::{DriverTestResult, OpsDriverRegistry},
};

const MAX_WORKBENCH_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_CLI_PREVIEW_BYTES: usize = 256 * 1024;

const ALLOWED_CAT_ENDPOINTS: &[&str] = &[
    "health",
    "nodes",
    "indices",
    "shards",
    "aliases",
    "allocation",
    "count",
    "master",
    "pending_tasks",
    "plugins",
    "recovery",
    "segments",
    "templates",
    "thread_pool",
    "tasks",
];

#[derive(Clone)]
pub struct EsEndpointConfig {
    pub endpoint: String,
    pub auth_type: String,
    pub username: String,
    pub password: Option<String>,
    pub api_key: Option<String>,
    pub bearer_token: Option<String>,
    pub default_index: String,
    pub tls_skip_verify: bool,
    pub read_only: bool,
    pub timeout_secs: u64,
}

impl fmt::Debug for EsEndpointConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EsEndpointConfig")
            .field("endpoint", &self.endpoint)
            .field("auth_type", &self.auth_type)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("default_index", &self.default_index)
            .field("tls_skip_verify", &self.tls_skip_verify)
            .field("read_only", &self.read_only)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

/// Redacts all configured ES authentication secrets and derived encoded tokens from text.
pub fn redact_es_secrets(text: &str, cfg: &EsEndpointConfig) -> String {
    let mut out = text.to_owned();
    if let Some(pw) = cfg.password.as_deref().filter(|s| !s.is_empty()) {
        out = out.replace(pw, "[REDACTED]");
        let raw_pair = format!("{}:{pw}", cfg.username);
        let b64 = base64::engine::general_purpose::STANDARD.encode(raw_pair.as_bytes());
        if !b64.is_empty() {
            out = out.replace(&b64, "[REDACTED]");
        }
    }
    if let Some(ak) = cfg.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out = out.replace(ak, "[REDACTED]");
        if ak.contains(':') {
            let b64 = base64::engine::general_purpose::STANDARD.encode(ak.as_bytes());
            if !b64.is_empty() {
                out = out.replace(&b64, "[REDACTED]");
            }
        }
    }
    if let Some(bt) = cfg
        .bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out = out.replace(bt, "[REDACTED]");
    }
    out
}

// ── Endpoint Parsing & URL Encoding ────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEsEndpoint {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub base_path: String,
}

pub fn parse_endpoint(raw: &str) -> OpsResult<ParsedEsEndpoint> {
    let trimmed = raw.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https".to_owned(), r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http".to_owned(), r)
    } else {
        return Err(OpsError::Validation(format!(
            "Elasticsearch endpoint 必须以 http:// 或 https:// 开头（收到 `{trimmed}`）"
        )));
    };
    let (authority, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(OpsError::Validation(
            "Elasticsearch endpoint 缺少主机名".to_owned(),
        ));
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(bracket_rest) = authority.strip_prefix('[') {
        let Some((ipv6_host, after)) = bracket_rest.split_once(']') else {
            return Err(OpsError::Validation(
                "无效的 IPv6 Elasticsearch endpoint".to_owned(),
            ));
        };
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| OpsError::Validation("无效的 Elasticsearch endpoint 端口".to_owned()))?
        } else {
            default_port
        };
        (ipv6_host.to_owned(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':')
        && let Ok(parsed_p) = p.parse::<u16>()
        && parsed_p > 0
    {
        (h.to_owned(), parsed_p)
    } else {
        (authority.to_owned(), default_port)
    };
    if host.is_empty() {
        return Err(OpsError::Validation(
            "Elasticsearch endpoint 主机名不能为空".to_owned(),
        ));
    }
    Ok(ParsedEsEndpoint {
        scheme,
        host,
        port,
        base_path: base_path.to_owned(),
    })
}

fn format_host_header(scheme: &str, host: &str, port: u16) -> String {
    let host_disp = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if (scheme == "http" && port == 80) || (scheme == "https" && port == 443) {
        host_disp
    } else {
        format!("{host_disp}:{port}")
    }
}

fn encode_path_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'*' | b',' | b'~') {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn encode_query_component(val: &str) -> String {
    let mut out = String::with_capacity(val.len());
    for b in val.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

pub fn validate_single_index(raw: &str) -> OpsResult<&str> {
    let idx = raw.trim();
    if idx.is_empty() {
        return Err(OpsError::Validation("索引名不能为空".to_owned()));
    }
    if idx == "."
        || idx == ".."
        || idx.contains("..")
        || idx.contains('/')
        || idx.contains('\\')
        || idx.contains('?')
        || idx.contains('#')
        || idx.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(OpsError::Validation(format!(
            "非法索引名称 `{idx}`"
        )));
    }
    Ok(idx)
}

pub fn validate_index_pattern(raw: &str) -> OpsResult<&str> {
    let pat = raw.trim();
    if pat.is_empty() {
        return Err(OpsError::Validation("索引模式不能为空".to_owned()));
    }
    if pat == "."
        || pat == ".."
        || pat.contains("..")
        || pat.contains('/')
        || pat.contains('\\')
        || pat.contains('?')
        || pat.contains('#')
        || pat.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(OpsError::Validation(format!(
            "非法索引模式 `{pat}`"
        )));
    }
    Ok(pat)
}

pub fn validate_doc_id(raw: &str) -> OpsResult<&str> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(OpsError::Validation("文档 _id 不能为空".to_owned()));
    }
    if id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains('?')
        || id.contains('#')
        || id.chars().any(char::is_control)
    {
        return Err(OpsError::Validation(format!("非法文档 _id `{id}`")));
    }
    Ok(id)
}

pub fn build_auth_header(cfg: &EsEndpointConfig) -> OpsResult<Option<String>> {
    let mode = cfg.auth_type.trim().to_ascii_lowercase();
    match mode.as_str() {
        "" | "none" => Ok(None),
        "basic" => {
            let pw = cfg.password.as_deref().unwrap_or("");
            if cfg.username.trim().is_empty() && pw.is_empty() {
                return Err(OpsError::Validation(
                    "Elasticsearch Basic 认证缺少用户名或密码".to_owned(),
                ));
            }
            let raw = format!("{}:{pw}", cfg.username.trim());
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
            Ok(Some(format!("Basic {encoded}")))
        }
        "api_key" => {
            let raw = cfg
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    OpsError::Validation("Elasticsearch ApiKey 认证缺少 apiKey".to_owned())
                })?;
            let encoded = if raw.contains(':') {
                base64::engine::general_purpose::STANDARD.encode(raw.as_bytes())
            } else {
                raw.to_owned()
            };
            Ok(Some(format!("ApiKey {encoded}")))
        }
        "bearer" => {
            let tok = cfg
                .bearer_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    OpsError::Validation("Elasticsearch Bearer 认证缺少 bearerToken".to_owned())
                })?;
            Ok(Some(format!("Bearer {tok}")))
        }
        other => Err(OpsError::Validation(format!(
            "不支持的 Elasticsearch 认证方式 `{other}`（支持 none / basic / api_key / bearer）"
        ))),
    }
}

// ── Transport ──────────────────────────────────────────────────────────────

struct EsHttpOutcome {
    status: u16,
    headers: HashMap<String, String>,
    body_bytes: Vec<u8>,
    truncated: bool,
    elapsed_ms: u64,
    via_tunnel: bool,
    sanitized_url: String,
}

fn is_ndjson_path(path_and_query: &str) -> bool {
    let path_only = path_and_query
        .split('?')
        .next()
        .unwrap_or(path_and_query)
        .trim_end_matches('/')
        .to_ascii_lowercase();
    path_only == "/_bulk"
        || path_only.ends_with("/_bulk")
        || path_only == "/_msearch"
        || path_only.ends_with("/_msearch")
}

#[allow(clippy::too_many_arguments)]
async fn send_es_request<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    method: Method,
    rel_path: &str,
    body: Option<String>,
    timeout_override: Option<u64>,
    max_body_bytes: usize,
) -> OpsResult<EsHttpOutcome> {
    let started = Instant::now();
    if !rel_path.starts_with('/') {
        return Err(OpsError::Validation(format!(
            "安全约束：Elasticsearch 请求路径必须以 `/` 开头（收到 `{rel_path}`）"
        )));
    }

    let ep = parse_endpoint(&cfg.endpoint)?;
    let auth_header = build_auth_header(cfg)?;

    let dialed = proxy_chain::dial_for_asset(registry, backend, token, asset, &ep.host, ep.port)
        .await
        .map_err(|e| OpsError::DriverConnection(redact_es_secrets(&e.to_string(), cfg)))?;

    let logical_host = format_host_header(&ep.scheme, &ep.host, ep.port);
    let combined_path = if ep.base_path.is_empty() {
        rel_path.to_owned()
    } else {
        format!("{}{rel_path}", ep.base_path.trim_end_matches('/'))
    };
    let sanitized_url = format!("{}://{logical_host}{combined_path}", ep.scheme);

    let actual_url = if dialed.via_tunnel && ep.scheme == "http" {
        let dial_host_disp = if dialed.dial_host.contains(':') && !dialed.dial_host.starts_with('[')
        {
            format!("[{}]", dialed.dial_host)
        } else {
            dialed.dial_host.clone()
        };
        format!(
            "http://{dial_host_disp}:{}{combined_path}",
            dialed.dial_port
        )
    } else {
        sanitized_url.clone()
    };

    let timeout = timeout_override.unwrap_or(cfg.timeout_secs).clamp(1, 300);
    let mut client_builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout))
        .no_proxy();
    if cfg.tls_skip_verify {
        client_builder = client_builder.danger_accept_invalid_certs(true);
    }
    if dialed.via_tunnel && ep.scheme == "https" {
        let dial_ip: IpAddr = dialed
            .dial_host
            .parse()
            .unwrap_or_else(|_| IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        client_builder = client_builder.resolve(&ep.host, SocketAddr::new(dial_ip, dialed.dial_port));
    }
    let client = client_builder
        .build()
        .map_err(|e| OpsError::Internal(format!("构造 Elasticsearch HTTP 客户端失败: {e}")))?;

    let mut req = client
        .request(method, &actual_url)
        .header(reqwest::header::ACCEPT, "application/json, text/plain;q=0.8");
    if dialed.via_tunnel && ep.scheme == "http" {
        req = req.header(reqwest::header::HOST, &logical_host);
    }
    if let Some(auth) = auth_header {
        req = req.header(reqwest::header::AUTHORIZATION, auth);
    }

    if let Some(mut body_str) = body
        && !body_str.is_empty()
    {
        if is_ndjson_path(rel_path) {
            if !body_str.ends_with('\n') {
                body_str.push('\n');
            }
            req = req.header(reqwest::header::CONTENT_TYPE, "application/x-ndjson");
        } else {
            req = req.header(reqwest::header::CONTENT_TYPE, "application/json");
        }
        req = req.body(body_str);
    }

    let resp = req.send().await.map_err(|e| {
        OpsError::DriverConnection(redact_es_secrets(
            &format!("Elasticsearch 请求失败: {e}"),
            cfg,
        ))
    })?;

    let status = resp.status().as_u16();
    let mut headers = HashMap::new();
    for (k, v) in resp.headers() {
        if let Ok(val_str) = v.to_str() {
            headers.insert(k.as_str().to_owned(), val_str.to_owned());
        }
    }
    let raw_bytes = resp
        .bytes()
        .await
        .map_err(|e| {
            OpsError::DriverQuery(redact_es_secrets(
                &format!("读取 Elasticsearch 响应失败: {e}"),
                cfg,
            ))
        })?
        .to_vec();

    drop(dialed.lease);

    let truncated = raw_bytes.len() > max_body_bytes;
    let body_bytes = if truncated {
        raw_bytes[..max_body_bytes].to_vec()
    } else {
        raw_bytes
    };

    Ok(EsHttpOutcome {
        status,
        headers,
        body_bytes,
        truncated,
        elapsed_ms: started.elapsed().as_millis() as u64,
        via_tunnel: dialed.via_tunnel,
        sanitized_url,
    })
}

fn format_es_error_body(status: u16, bytes: &[u8], cfg: &EsEndpointConfig) -> OpsError {
    let text = String::from_utf8_lossy(bytes);
    let redacted = redact_es_secrets(&text, cfg);
    if let Ok(val) = serde_json::from_str::<Value>(&redacted) {
        let err_type = val
            .pointer("/error/type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let reason = val
            .pointer("/error/reason")
            .and_then(Value::as_str)
            .or_else(|| val.get("error").and_then(Value::as_str))
            .unwrap_or("");
        if !reason.is_empty() || !err_type.is_empty() {
            let msg = if err_type.is_empty() {
                format!("Elasticsearch HTTP {status}: {reason}")
            } else {
                format!("Elasticsearch HTTP {status} ({err_type}): {reason}")
            };
            return if status == 401 {
                OpsError::Unauthorized(msg)
            } else if status == 403 {
                OpsError::Forbidden(msg)
            } else if status == 404 {
                OpsError::NotFound(msg)
            } else {
                OpsError::DriverQuery(msg)
            };
        }
    }
    let snippet: String = redacted.chars().take(400).collect();
    let msg = format!("Elasticsearch HTTP {status}: {snippet}");
    if status == 401 {
        OpsError::Unauthorized(msg)
    } else if status == 403 {
        OpsError::Forbidden(msg)
    } else if status == 404 {
        OpsError::NotFound(msg)
    } else {
        OpsError::DriverQuery(msg)
    }
}

async fn send_es_json<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    method: Method,
    rel_path: &str,
    body: Option<String>,
) -> OpsResult<(Value, EsHttpOutcome)> {
    let out = send_es_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        method,
        rel_path,
        body,
        None,
        MAX_WORKBENCH_BODY_BYTES,
    )
    .await?;
    if out.status >= 400 {
        return Err(format_es_error_body(out.status, &out.body_bytes, cfg));
    }
    let text = String::from_utf8_lossy(&out.body_bytes);
    let val = if text.trim().is_empty() {
        json!({ "ok": true })
    } else {
        serde_json::from_str::<Value>(&text).unwrap_or_else(|_| Value::String(text.into_owned()))
    };
    Ok((val, out))
}

// ── Defensive JSON Parsers (ES 6/7/8/9 & OpenSearch) ───────────────────────

fn parse_u64_val(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<u64>().or_else(|_| s.trim().parse::<f64>().map(|f| f.max(0.0) as u64)).unwrap_or(0),
        _ => 0,
    }
}

fn parse_opt_u64_val(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<u64>().ok().or_else(|| t.parse::<f64>().ok().map(|f| f.max(0.0) as u64))
            }
        }
        _ => None,
    }
}

fn parse_opt_f64_val(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() { None } else { t.parse::<f64>().ok() }
        }
        _ => None,
    }
}

fn parse_str_val(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn parse_opt_str_val(v: Option<&Value>) -> Option<String> {
    let s = parse_str_val(v);
    if s.trim().is_empty() { None } else { Some(s) }
}

pub fn parse_hits_total(total_val: Option<&Value>) -> (u64, String) {
    match total_val {
        Some(Value::Number(n)) => (n.as_u64().unwrap_or(0), "eq".to_owned()),
        Some(Value::Object(map)) => {
            let val = parse_u64_val(map.get("value"));
            let rel = map
                .get("relation")
                .and_then(Value::as_str)
                .unwrap_or("eq")
                .to_owned();
            (val, rel)
        }
        _ => (0, "eq".to_owned()),
    }
}

// ── Public Structured DTOs ─────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsClusterOverview {
    pub cluster_name: String,
    pub cluster_uuid: String,
    pub node_name: String,
    pub version: String,
    pub distribution: String,
    pub tagline: String,
    pub status: String,
    pub timed_out: bool,
    pub number_of_nodes: u64,
    pub number_of_data_nodes: u64,
    pub active_primary_shards: u64,
    pub active_shards: u64,
    pub relocating_shards: u64,
    pub initializing_shards: u64,
    pub unassigned_shards: u64,
    pub indices_count: u64,
    pub docs_count: u64,
    pub store_size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster_stats: Option<Value>,
    pub via_tunnel: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsNodeSummary {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub roles: String,
    pub is_master: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap_current_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap_max_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_current_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_max_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_used_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_used_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_avail_bytes: Option<u64>,
    pub uptime: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsIndexSummary {
    pub index: String,
    pub uuid: String,
    pub health: String,
    pub status: String,
    pub pri: u64,
    pub rep: u64,
    pub docs_count: u64,
    pub docs_deleted: u64,
    pub store_size_bytes: u64,
    pub pri_store_size_bytes: u64,
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_date: Option<String>,
    pub is_system: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsIndexDetail {
    pub index: String,
    pub mappings: Value,
    pub settings: Value,
    pub aliases: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsShardSummary {
    pub index: String,
    pub shard: String,
    pub prirep: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unassigned_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsDocHit {
    #[serde(rename = "_index")]
    pub index: String,
    #[serde(rename = "_id")]
    pub id: String,
    #[serde(rename = "_score", skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    #[serde(rename = "_source")]
    pub source: Value,
    #[serde(rename = "_explanation", skip_serializing_if = "Option::is_none")]
    pub explanation: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsSearchResult {
    pub took_ms: u64,
    pub timed_out: bool,
    pub total: u64,
    pub total_relation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_score: Option<f64>,
    pub hits: Vec<EsDocHit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aggregations: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<Value>,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsAnalyzeToken {
    pub token: String,
    pub start_offset: u64,
    pub end_offset: u64,
    #[serde(rename = "type")]
    pub token_type: String,
    pub position: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EsRawResponse {
    pub method: String,
    pub path: String,
    pub url: String,
    pub status_code: u16,
    pub headers: HashMap<String, String>,
    pub body_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_json: Option<Value>,
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub via_tunnel: bool,
}

#[derive(Debug, Clone)]
pub struct EsExecResult {
    pub stdout: String,
    pub data: Value,
    pub elapsed_ms: u64,
    pub via_tunnel: bool,
}

// ── Driver Operations ──────────────────────────────────────────────────────

pub async fn test_connection<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
) -> OpsResult<DriverTestResult> {
    let (root, out) = send_es_json(registry, backend, token, asset, cfg, Method::GET, "/", None)
        .await?;
    let ver = root
        .pointer("/version/number")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let dist = root
        .pointer("/version/distribution")
        .and_then(Value::as_str)
        .unwrap_or("elasticsearch");
    let engine = if dist.eq_ignore_ascii_case("opensearch") {
        "OpenSearch"
    } else {
        "Elasticsearch"
    };
    let cluster_name = root
        .get("cluster_name")
        .and_then(Value::as_str)
        .unwrap_or("-");
    let node_name = root.get("name").and_then(Value::as_str).unwrap_or("-");
    let version_str = format!("{engine} {ver} · cluster={cluster_name}");
    Ok(DriverTestResult {
        ok: true,
        latency_ms: out.elapsed_ms,
        version: Some(version_str.clone()),
        message: format!("连接成功：{version_str}（节点 {node_name}）"),
        via_tunnel: out.via_tunnel,
        dial_origin: backend.dial_origin().to_owned(),
    })
}

pub async fn get_cluster_overview<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
) -> OpsResult<EsClusterOverview> {
    let (root_res, health_res, stats_res) = tokio::join!(
        send_es_json(registry, backend, token, asset, cfg, Method::GET, "/", None),
        send_es_json(
            registry,
            backend,
            token,
            asset,
            cfg,
            Method::GET,
            "/_cluster/health",
            None,
        ),
        send_es_json(
            registry,
            backend,
            token,
            asset,
            cfg,
            Method::GET,
            "/_cluster/stats",
            None,
        ),
    );

    let (root, root_out) = root_res?;
    let (health, health_via_tunnel) = match health_res {
        Ok((h, out)) => (h, out.via_tunnel),
        Err(_) => (Value::Null, false),
    };
    let stats = stats_res.ok().map(|(v, _)| v);

    let version = root
        .pointer("/version/number")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let dist = root
        .pointer("/version/distribution")
        .and_then(Value::as_str)
        .unwrap_or("elasticsearch")
        .to_owned();
    let cluster_name = health
        .get("cluster_name")
        .and_then(Value::as_str)
        .or_else(|| root.get("cluster_name").and_then(Value::as_str))
        .unwrap_or("-")
        .to_owned();
    let cluster_uuid = root
        .get("cluster_uuid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let node_name = root
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("-")
        .to_owned();
    let tagline = root
        .get("tagline")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    let indices_count = stats
        .as_ref()
        .map(|s| parse_u64_val(s.pointer("/indices/count")))
        .unwrap_or(0);
    let docs_count = stats
        .as_ref()
        .map(|s| parse_u64_val(s.pointer("/indices/docs/count")))
        .unwrap_or(0);
    let store_size_bytes = stats
        .as_ref()
        .map(|s| parse_u64_val(s.pointer("/indices/store/size_in_bytes")))
        .unwrap_or(0);

    Ok(EsClusterOverview {
        cluster_name,
        cluster_uuid,
        node_name,
        version,
        distribution: dist,
        tagline,
        status: health
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        timed_out: health
            .get("timed_out")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        number_of_nodes: parse_u64_val(health.get("number_of_nodes")),
        number_of_data_nodes: parse_u64_val(health.get("number_of_data_nodes")),
        active_primary_shards: parse_u64_val(health.get("active_primary_shards")),
        active_shards: parse_u64_val(health.get("active_shards")),
        relocating_shards: parse_u64_val(health.get("relocating_shards")),
        initializing_shards: parse_u64_val(health.get("initializing_shards")),
        unassigned_shards: parse_u64_val(health.get("unassigned_shards")),
        indices_count,
        docs_count,
        store_size_bytes,
        cluster_stats: stats,
        via_tunnel: root_out.via_tunnel || health_via_tunnel,
    })
}

pub async fn list_nodes<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
) -> OpsResult<Vec<EsNodeSummary>> {
    let path = "/_cat/nodes?format=json&bytes=b&h=id,name,ip,node.role,master,heap.percent,heap.current,heap.max,ram.percent,ram.current,ram.max,cpu,load_1m,disk.used_percent,disk.used,disk.total,disk.avail,uptime,version";
    let (val, _) = send_es_json(registry, backend, token, asset, cfg, Method::GET, path, None).await?;
    let arr = val.as_array().cloned().unwrap_or_default();
    let nodes = arr
        .into_iter()
        .map(|item| {
            let master_str = parse_str_val(item.get("master"));
            EsNodeSummary {
                id: parse_str_val(item.get("id")),
                name: parse_str_val(item.get("name")),
                ip: parse_str_val(item.get("ip")),
                roles: parse_str_val(item.get("node.role")),
                is_master: master_str == "*" || master_str.eq_ignore_ascii_case("true"),
                heap_percent: parse_opt_f64_val(item.get("heap.percent")),
                heap_current_bytes: parse_opt_u64_val(item.get("heap.current")),
                heap_max_bytes: parse_opt_u64_val(item.get("heap.max")),
                ram_percent: parse_opt_f64_val(item.get("ram.percent")),
                ram_current_bytes: parse_opt_u64_val(item.get("ram.current")),
                ram_max_bytes: parse_opt_u64_val(item.get("ram.max")),
                cpu_percent: parse_opt_f64_val(item.get("cpu")),
                load_1m: parse_opt_f64_val(item.get("load_1m")),
                disk_used_percent: parse_opt_f64_val(item.get("disk.used_percent")),
                disk_used_bytes: parse_opt_u64_val(item.get("disk.used")),
                disk_total_bytes: parse_opt_u64_val(item.get("disk.total")),
                disk_avail_bytes: parse_opt_u64_val(item.get("disk.avail")),
                uptime: parse_str_val(item.get("uptime")),
                version: parse_str_val(item.get("version")),
            }
        })
        .collect();
    Ok(nodes)
}

pub async fn list_indices<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
) -> OpsResult<Vec<EsIndexSummary>> {
    let cat_path = "/_cat/indices?format=json&bytes=b&h=health,status,index,uuid,pri,rep,docs.count,docs.deleted,store.size,pri.store.size,creation.date.string";
    let (cat_res, aliases_res) = tokio::join!(
        send_es_json(registry, backend, token, asset, cfg, Method::GET, cat_path, None),
        send_es_json(
            registry,
            backend,
            token,
            asset,
            cfg,
            Method::GET,
            "/_aliases",
            None,
        ),
    );
    let (cat_val, _) = match cat_res {
        Ok(ok) => ok,
        Err(_) => send_es_json(
            registry,
            backend,
            token,
            asset,
            cfg,
            Method::GET,
            "/_cat/indices?format=json&bytes=b",
            None,
        )
        .await?,
    };
    let mut alias_map: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok((aliases_val, _)) = aliases_res
        && let Some(obj) = aliases_val.as_object()
    {
        for (idx_name, idx_entry) in obj {
            if let Some(a_obj) = idx_entry.get("aliases").and_then(Value::as_object) {
                let mut names: Vec<String> = a_obj.keys().cloned().collect();
                names.sort();
                alias_map.insert(idx_name.clone(), names);
            }
        }
    }

    let arr = cat_val.as_array().cloned().unwrap_or_default();
    let mut out: Vec<EsIndexSummary> = arr
        .into_iter()
        .map(|item| {
            let index = parse_str_val(item.get("index"));
            let is_system = index.starts_with('.');
            let aliases = alias_map.remove(&index).unwrap_or_default();
            EsIndexSummary {
                index,
                uuid: parse_str_val(item.get("uuid")),
                health: parse_str_val(item.get("health")),
                status: parse_str_val(item.get("status")),
                pri: parse_u64_val(item.get("pri")),
                rep: parse_u64_val(item.get("rep")),
                docs_count: parse_u64_val(item.get("docs.count")),
                docs_deleted: parse_u64_val(item.get("docs.deleted")),
                store_size_bytes: parse_u64_val(item.get("store.size")),
                pri_store_size_bytes: parse_u64_val(item.get("pri.store.size")),
                aliases,
                creation_date: parse_opt_str_val(item.get("creation.date.string")),
                is_system,
            }
        })
        .collect();
    out.sort_by(|a, b| a.index.cmp(&b.index));
    Ok(out)
}

pub async fn list_shards<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: Option<&str>,
) -> OpsResult<Vec<EsShardSummary>> {
    let prefix = match index.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pat) => {
            let clean = validate_index_pattern(pat)?;
            format!("/_cat/shards/{}", encode_path_segment(clean))
        }
        None => "/_cat/shards".to_owned(),
    };
    let path = format!(
        "{prefix}?format=json&bytes=b&h=index,shard,prirep,state,docs,store,ip,node,unassigned.reason"
    );
    let (val, _) = send_es_json(registry, backend, token, asset, cfg, Method::GET, &path, None).await?;
    let arr = val.as_array().cloned().unwrap_or_default();
    let shards = arr
        .into_iter()
        .map(|item| EsShardSummary {
            index: parse_str_val(item.get("index")),
            shard: parse_str_val(item.get("shard")),
            prirep: parse_str_val(item.get("prirep")),
            state: parse_str_val(item.get("state")),
            docs: parse_opt_u64_val(item.get("docs")),
            store_bytes: parse_opt_u64_val(item.get("store")),
            ip: parse_opt_str_val(item.get("ip")),
            node: parse_opt_str_val(item.get("node")),
            unassigned_reason: parse_opt_str_val(item.get("unassigned.reason")),
        })
        .collect();
    Ok(shards)
}

pub async fn get_index_detail<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
) -> OpsResult<EsIndexDetail> {
    let clean = validate_single_index(index)?;
    let enc = encode_path_segment(clean);
    let meta_path = format!("/{enc}");
    let stats_path = format!("/{enc}/_stats/docs,store,indexing,search");

    let (meta_res, stats_res) = tokio::join!(
        send_es_json(registry, backend, token, asset, cfg, Method::GET, &meta_path, None),
        send_es_json(registry, backend, token, asset, cfg, Method::GET, &stats_path, None),
    );
    let (meta_val, _) = meta_res?;
    let stats_val = stats_res.ok().map(|(v, _)| v);

    let entry = meta_val
        .get(clean)
        .or_else(|| meta_val.as_object().and_then(|m| m.values().next()))
        .cloned()
        .unwrap_or_else(|| meta_val.clone());

    Ok(EsIndexDetail {
        index: clean.to_owned(),
        mappings: entry.get("mappings").cloned().unwrap_or_else(|| json!({})),
        settings: entry.get("settings").cloned().unwrap_or_else(|| json!({})),
        aliases: entry.get("aliases").cloned().unwrap_or_else(|| json!({})),
        stats: stats_val,
    })
}

pub async fn create_index<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    body: Option<Value>,
) -> OpsResult<Value> {
    let clean = validate_single_index(index)?;
    let path = format!("/{}", encode_path_segment(clean));
    let body_str = body.map(|v| v.to_string());
    let (val, _) =
        send_es_json(registry, backend, token, asset, cfg, Method::PUT, &path, body_str).await?;
    Ok(val)
}

pub async fn delete_index<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
) -> OpsResult<Value> {
    let clean = validate_single_index(index)?;
    let path = format!("/{}", encode_path_segment(clean));
    let (val, _) =
        send_es_json(registry, backend, token, asset, cfg, Method::DELETE, &path, None).await?;
    Ok(val)
}

pub async fn index_action<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    action: &str,
) -> OpsResult<Value> {
    let clean = validate_single_index(index)?;
    let act = action.trim().to_ascii_lowercase();
    if !matches!(
        act.as_str(),
        "open" | "close" | "refresh" | "flush" | "forcemerge"
    ) {
        return Err(OpsError::Validation(format!(
            "不支持的索引操作 `{action}`（支持 open / close / refresh / flush / forcemerge）"
        )));
    }
    let path = format!("/{}/_{act}", encode_path_segment(clean));
    let (val, _) =
        send_es_json(registry, backend, token, asset, cfg, Method::POST, &path, None).await?;
    Ok(val)
}

pub async fn update_index_settings<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    body: Value,
) -> OpsResult<Value> {
    let clean = validate_single_index(index)?;
    let path = format!("/{}/_settings", encode_path_segment(clean));
    let (val, _) = send_es_json(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::PUT,
        &path,
        Some(body.to_string()),
    )
    .await?;
    Ok(val)
}

pub async fn update_index_mapping<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    body: Value,
) -> OpsResult<Value> {
    let clean = validate_single_index(index)?;
    let path = format!("/{}/_mapping", encode_path_segment(clean));
    let (val, _) = send_es_json(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::PUT,
        &path,
        Some(body.to_string()),
    )
    .await?;
    Ok(val)
}

pub async fn manage_aliases<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    body: Value,
) -> OpsResult<Value> {
    let (val, _) = send_es_json(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::POST,
        "/_aliases",
        Some(body.to_string()),
    )
    .await?;
    Ok(val)
}

pub async fn search<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: Option<&str>,
    mut body: Value,
    explain: bool,
    profile: bool,
) -> OpsResult<EsSearchResult> {
    let effective_index = index
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let di = cfg.default_index.trim();
            if di.is_empty() { None } else { Some(di) }
        });
    let base_path = match effective_index {
        Some(pat) => {
            let clean = validate_index_pattern(pat)?;
            format!("/{}/_search", encode_path_segment(clean))
        }
        None => "/_search".to_owned(),
    };
    if let Some(obj) = body.as_object_mut() {
        if explain && !obj.contains_key("explain") {
            obj.insert("explain".to_owned(), Value::Bool(true));
        }
        if profile && !obj.contains_key("profile") {
            obj.insert("profile".to_owned(), Value::Bool(true));
        }
    }
    let (raw, _) = send_es_json(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::POST,
        &base_path,
        Some(body.to_string()),
    )
    .await?;

    let took_ms = parse_u64_val(raw.get("took"));
    let timed_out = raw.get("timed_out").and_then(Value::as_bool).unwrap_or(false);
    let hits_obj = raw.get("hits");
    let (total, total_relation) = parse_hits_total(hits_obj.and_then(|h| h.get("total")));
    let max_score = parse_opt_f64_val(hits_obj.and_then(|h| h.get("max_score")));
    let hits_arr = hits_obj
        .and_then(|h| h.get("hits"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let hits = hits_arr
        .into_iter()
        .map(|h| EsDocHit {
            index: parse_str_val(h.get("_index")),
            id: parse_str_val(h.get("_id")),
            score: parse_opt_f64_val(h.get("_score")),
            source: h.get("_source").cloned().unwrap_or_else(|| json!({})),
            explanation: h.get("_explanation").cloned(),
            sort: h.get("sort").cloned(),
        })
        .collect();

    Ok(EsSearchResult {
        took_ms,
        timed_out,
        total,
        total_relation,
        max_score,
        hits,
        aggregations: raw.get("aggregations").cloned(),
        profile: raw.get("profile").cloned(),
        raw,
    })
}

pub async fn get_doc<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    doc_id: &str,
) -> OpsResult<Value> {
    let clean_idx = validate_single_index(index)?;
    let clean_id = validate_doc_id(doc_id)?;
    let path = format!(
        "/{}/_doc/{}",
        encode_path_segment(clean_idx),
        encode_path_segment(clean_id)
    );
    let (val, _) =
        send_es_json(registry, backend, token, asset, cfg, Method::GET, &path, None).await?;
    Ok(val)
}

pub async fn index_doc<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    doc_id: Option<&str>,
    source: Value,
    refresh: Option<&str>,
) -> OpsResult<Value> {
    let clean_idx = validate_single_index(index)?;
    let (method, mut path) = match doc_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            let clean_id = validate_doc_id(id)?;
            (
                Method::PUT,
                format!(
                    "/{}/_doc/{}",
                    encode_path_segment(clean_idx),
                    encode_path_segment(clean_id)
                ),
            )
        }
        None => (
            Method::POST,
            format!("/{}/_doc", encode_path_segment(clean_idx)),
        ),
    };
    if let Some(rf) = refresh.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("?refresh=");
        path.push_str(&encode_query_component(rf));
    }
    let (val, _) = send_es_json(
        registry,
        backend,
        token,
        asset,
        cfg,
        method,
        &path,
        Some(source.to_string()),
    )
    .await?;
    Ok(val)
}

pub async fn update_doc<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    doc_id: &str,
    body: Value,
    refresh: Option<&str>,
) -> OpsResult<Value> {
    let clean_idx = validate_single_index(index)?;
    let clean_id = validate_doc_id(doc_id)?;
    let mut path = format!(
        "/{}/_update/{}",
        encode_path_segment(clean_idx),
        encode_path_segment(clean_id)
    );
    if let Some(rf) = refresh.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("?refresh=");
        path.push_str(&encode_query_component(rf));
    }
    let (val, _) = send_es_json(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::POST,
        &path,
        Some(body.to_string()),
    )
    .await?;
    Ok(val)
}

pub async fn delete_doc<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: &str,
    doc_id: &str,
    refresh: Option<&str>,
) -> OpsResult<Value> {
    let clean_idx = validate_single_index(index)?;
    let clean_id = validate_doc_id(doc_id)?;
    let mut path = format!(
        "/{}/_doc/{}",
        encode_path_segment(clean_idx),
        encode_path_segment(clean_id)
    );
    if let Some(rf) = refresh.map(str::trim).filter(|s| !s.is_empty()) {
        path.push_str("?refresh=");
        path.push_str(&encode_query_component(rf));
    }
    let (val, _) =
        send_es_json(registry, backend, token, asset, cfg, Method::DELETE, &path, None).await?;
    Ok(val)
}

pub async fn analyze<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    index: Option<&str>,
    body: Value,
) -> OpsResult<Vec<EsAnalyzeToken>> {
    let path = match index.map(str::trim).filter(|s| !s.is_empty()) {
        Some(idx) => {
            let clean = validate_single_index(idx)?;
            format!("/{}/_analyze", encode_path_segment(clean))
        }
        None => "/_analyze".to_owned(),
    };
    let (val, _) = send_es_json(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::POST,
        &path,
        Some(body.to_string()),
    )
    .await?;
    let arr = val
        .get("tokens")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let tokens = arr
        .into_iter()
        .map(|t| EsAnalyzeToken {
            token: parse_str_val(t.get("token")),
            start_offset: parse_u64_val(t.get("start_offset")),
            end_offset: parse_u64_val(t.get("end_offset")),
            token_type: parse_str_val(t.get("type")),
            position: parse_u64_val(t.get("position")),
        })
        .collect();
    Ok(tokens)
}

pub async fn cat_query<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    endpoint: &str,
    query: Option<&str>,
) -> OpsResult<Value> {
    let norm = endpoint.trim().to_ascii_lowercase();
    if !ALLOWED_CAT_ENDPOINTS.contains(&norm.as_str()) {
        return Err(OpsError::Validation(format!(
            "不支持的 _cat 端点 `{endpoint}`"
        )));
    }
    let mut path = format!("/_cat/{norm}?format=json");
    if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
        let extra = q.trim_start_matches(['?', '&']);
        if !extra.is_empty() {
            path.push('&');
            path.push_str(extra);
        }
    }
    let (val, _) =
        send_es_json(registry, backend, token, asset, cfg, Method::GET, &path, None).await?;
    Ok(val)
}

pub async fn raw_request<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    method: &str,
    path: &str,
    body: Option<String>,
    timeout_secs: Option<u64>,
) -> OpsResult<EsRawResponse> {
    let method_upper = method.trim().to_ascii_uppercase();
    if !matches!(
        method_upper.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "DELETE"
    ) {
        return Err(OpsError::Validation(format!(
            "不支持的 HTTP 方法 `{method_upper}`（支持 GET/HEAD/OPTIONS/POST/PUT/DELETE）"
        )));
    }
    let trimmed_path = path.trim();
    if !trimmed_path.starts_with('/') {
        return Err(OpsError::Validation(format!(
            "安全约束：Elasticsearch 请求路径必须以 `/` 开头（收到 `{trimmed_path}`）"
        )));
    }
    let req_method = Method::from_bytes(method_upper.as_bytes())
        .map_err(|e| OpsError::Validation(format!("无效 HTTP 方法: {e}")))?;

    let out = send_es_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        req_method,
        trimmed_path,
        body,
        timeout_secs,
        MAX_WORKBENCH_BODY_BYTES,
    )
    .await?;

    let body_text = redact_es_secrets(&String::from_utf8_lossy(&out.body_bytes), cfg);
    let body_json = serde_json::from_str::<Value>(&body_text).ok();

    Ok(EsRawResponse {
        method: method_upper,
        path: trimmed_path.to_owned(),
        url: out.sanitized_url,
        status_code: out.status,
        headers: out.headers,
        body_text,
        body_json,
        truncated: out.truncated,
        elapsed_ms: out.elapsed_ms,
        via_tunnel: out.via_tunnel,
    })
}

// ── CLI / Unified Exec Command Parser & Executor ───────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEsCommand {
    pub method: String,
    pub path_and_query: String,
    pub body: Option<String>,
    pub is_shorthand: bool,
}

fn split_first_word(input: &str) -> (&str, &str) {
    let trimmed = input.trim();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim_start()),
        None => (trimmed, ""),
    }
}

pub fn parse_es_command(raw: &str) -> OpsResult<ParsedEsCommand> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(OpsError::Validation("Elasticsearch 命令不能为空".to_owned()));
    }
    let (first, rest) = split_first_word(trimmed);
    let first_upper = first.to_ascii_uppercase();

    if matches!(
        first_upper.as_str(),
        "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" | "DELETE"
    ) {
        if rest.is_empty() {
            return Err(OpsError::Validation(format!(
                "REST 请求 `{first_upper}` 缺少路径（示例：`{first_upper} /_cluster/health`）"
            )));
        }
        let (path_raw, body_opt) = match rest.find(char::is_whitespace) {
            Some(idx) => {
                let p = rest[..idx].trim();
                let b = rest[idx..].trim();
                (p, if b.is_empty() { None } else { Some(b.to_owned()) })
            }
            None => (rest, None),
        };
        if !path_raw.starts_with('/') {
            return Err(OpsError::Validation(format!(
                "安全约束：Elasticsearch 请求路径必须以 `/` 开头（收到 `{path_raw}`）"
            )));
        }
        return Ok(ParsedEsCommand {
            method: first_upper,
            path_and_query: path_raw.to_owned(),
            body: body_opt,
            is_shorthand: false,
        });
    }

    let first_lower = first.to_ascii_lowercase();
    match first_lower.as_str() {
        "health" => Ok(ParsedEsCommand {
            method: "GET".to_owned(),
            path_and_query: "/_cluster/health".to_owned(),
            body: None,
            is_shorthand: true,
        }),
        "info" => Ok(ParsedEsCommand {
            method: "GET".to_owned(),
            path_and_query: "/".to_owned(),
            body: None,
            is_shorthand: true,
        }),
        "nodes" => Ok(ParsedEsCommand {
            method: "GET".to_owned(),
            path_and_query: "/_cat/nodes?v&h=ip,name,node.role,master,heap.percent,ram.percent,cpu,disk.used_percent".to_owned(),
            body: None,
            is_shorthand: true,
        }),
        "indices" => {
            let path = if rest.is_empty() {
                "/_cat/indices?v&s=store.size:desc".to_owned()
            } else {
                let pat = validate_index_pattern(rest)?;
                format!("/_cat/indices/{}?v&s=store.size:desc", encode_path_segment(pat))
            };
            Ok(ParsedEsCommand {
                method: "GET".to_owned(),
                path_and_query: path,
                body: None,
                is_shorthand: true,
            })
        }
        "shards" => {
            let path = if rest.is_empty() {
                "/_cat/shards?v".to_owned()
            } else {
                let pat = validate_index_pattern(rest)?;
                format!("/_cat/shards/{}?v", encode_path_segment(pat))
            };
            Ok(ParsedEsCommand {
                method: "GET".to_owned(),
                path_and_query: path,
                body: None,
                is_shorthand: true,
            })
        }
        "aliases" => {
            let path = if rest.is_empty() {
                "/_cat/aliases?v".to_owned()
            } else {
                let pat = validate_index_pattern(rest)?;
                format!("/_cat/aliases/{}?v", encode_path_segment(pat))
            };
            Ok(ParsedEsCommand {
                method: "GET".to_owned(),
                path_and_query: path,
                body: None,
                is_shorthand: true,
            })
        }
        "mapping" => {
            let pat = validate_index_pattern(rest).map_err(|_| {
                OpsError::Validation("mapping 命令格式：`mapping <index>`".to_owned())
            })?;
            Ok(ParsedEsCommand {
                method: "GET".to_owned(),
                path_and_query: format!("/{}/_mapping", encode_path_segment(pat)),
                body: None,
                is_shorthand: true,
            })
        }
        "settings" => {
            let pat = validate_index_pattern(rest).map_err(|_| {
                OpsError::Validation("settings 命令格式：`settings <index>`".to_owned())
            })?;
            Ok(ParsedEsCommand {
                method: "GET".to_owned(),
                path_and_query: format!("/{}/_settings", encode_path_segment(pat)),
                body: None,
                is_shorthand: true,
            })
        }
        "count" => {
            let path = if rest.is_empty() {
                "/_count".to_owned()
            } else {
                let pat = validate_index_pattern(rest)?;
                format!("/{}/_count", encode_path_segment(pat))
            };
            Ok(ParsedEsCommand {
                method: "GET".to_owned(),
                path_and_query: path,
                body: None,
                is_shorthand: true,
            })
        }
        "search" => {
            let (idx_raw, body_raw) = split_first_word(rest);
            let pat = validate_index_pattern(idx_raw).map_err(|_| {
                OpsError::Validation("search 命令格式：`search <index> [json_body]`".to_owned())
            })?;
            let body = if body_raw.is_empty() {
                r#"{"size":20}"#.to_owned()
            } else {
                body_raw.to_owned()
            };
            Ok(ParsedEsCommand {
                method: "POST".to_owned(),
                path_and_query: format!("/{}/_search", encode_path_segment(pat)),
                body: Some(body),
                is_shorthand: true,
            })
        }
        "sql" => {
            let sql_text = rest.trim();
            if sql_text.is_empty() {
                return Err(OpsError::Validation(
                    "sql 命令格式：`sql SELECT * FROM logs LIMIT 10`".to_owned(),
                ));
            }
            Ok(ParsedEsCommand {
                method: "POST".to_owned(),
                path_and_query: "/_sql?format=json".to_owned(),
                body: Some(json!({ "query": sql_text }).to_string()),
                is_shorthand: true,
            })
        }
        "get" => {
            let (idx_raw, id_raw) = split_first_word(rest);
            let clean_idx = validate_single_index(idx_raw).map_err(|_| {
                OpsError::Validation("get 命令格式：`get <index> <doc_id>`".to_owned())
            })?;
            let clean_id = validate_doc_id(id_raw).map_err(|_| {
                OpsError::Validation("get 命令格式：`get <index> <doc_id>`".to_owned())
            })?;
            Ok(ParsedEsCommand {
                method: "GET".to_owned(),
                path_and_query: format!(
                    "/{}/_doc/{}",
                    encode_path_segment(clean_idx),
                    encode_path_segment(clean_id)
                ),
                body: None,
                is_shorthand: true,
            })
        }
        "delete-index" => {
            let clean_idx = validate_index_pattern(rest).map_err(|_| {
                OpsError::Validation("delete-index 命令格式：`delete-index <index>`".to_owned())
            })?;
            Ok(ParsedEsCommand {
                method: "DELETE".to_owned(),
                path_and_query: format!("/{}", encode_path_segment(clean_idx)),
                body: None,
                is_shorthand: true,
            })
        }
        "delete-doc" => {
            let (idx_raw, id_raw) = split_first_word(rest);
            let clean_idx = validate_single_index(idx_raw).map_err(|_| {
                OpsError::Validation("delete-doc 命令格式：`delete-doc <index> <doc_id>`".to_owned())
            })?;
            let clean_id = validate_doc_id(id_raw).map_err(|_| {
                OpsError::Validation("delete-doc 命令格式：`delete-doc <index> <doc_id>`".to_owned())
            })?;
            Ok(ParsedEsCommand {
                method: "DELETE".to_owned(),
                path_and_query: format!(
                    "/{}/_doc/{}",
                    encode_path_segment(clean_idx),
                    encode_path_segment(clean_id)
                ),
                body: None,
                is_shorthand: true,
            })
        }
        _ => Err(OpsError::Validation(format!(
            "未知 Elasticsearch 命令 `{first}`（支持 REST `GET/POST/PUT/DELETE /...` 或简写 `health|info|nodes|indices|shards|aliases|mapping|settings|count|search|sql|get|delete-index|delete-doc`）"
        ))),
    }
}

pub async fn execute_es_command<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &EsEndpointConfig,
    raw_command: &str,
    timeout_override: Option<u64>,
) -> OpsResult<EsExecResult> {
    let parsed = parse_es_command(raw_command)?;
    let req_method = Method::from_bytes(parsed.method.as_bytes())
        .map_err(|e| OpsError::Validation(format!("无效 HTTP 方法: {e}")))?;

    let out = send_es_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        req_method,
        &parsed.path_and_query,
        parsed.body,
        timeout_override,
        MAX_CLI_PREVIEW_BYTES,
    )
    .await?;

    if out.status >= 400 {
        return Err(format_es_error_body(out.status, &out.body_bytes, cfg));
    }

    let text = redact_es_secrets(&String::from_utf8_lossy(&out.body_bytes), cfg);
    let parsed_json = serde_json::from_str::<Value>(&text).ok();
    let stdout = match &parsed_json {
        Some(v) => serde_json::to_string_pretty(v).unwrap_or_else(|_| text.clone()),
        None => text.clone(),
    };
    let data = parsed_json.unwrap_or_else(|| json!({ "statusCode": out.status, "text": text }));

    Ok(EsExecResult {
        stdout,
        data,
        elapsed_ms: out.elapsed_ms,
        via_tunnel: out.via_tunnel,
    })
}

/// Helper used by `resolve_aliases_for_index` or future index inspection.
pub fn parse_aliases_by_index(aliases_val: &Value) -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    if let Some(obj) = aliases_val.as_object() {
        for (idx_name, idx_entry) in obj {
            if let Some(a_obj) = idx_entry.get("aliases").and_then(Value::as_object) {
                let mut names: Vec<String> = a_obj.keys().cloned().collect();
                names.sort();
                map.insert(idx_name.clone(), names);
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_cfg() -> EsEndpointConfig {
        EsEndpointConfig {
            endpoint: "https://es.internal:9200".into(),
            auth_type: "basic".into(),
            username: "elastic".into(),
            password: Some("SuperSecretEsPass_123!".into()),
            api_key: Some("keyId1:rawSecretKeyValue".into()),
            bearer_token: Some("bearer-jwt-token-999".into()),
            default_index: String::new(),
            tls_skip_verify: true,
            read_only: false,
            timeout_secs: 30,
        }
    }

    #[test]
    fn parse_endpoint_handles_ipv4_ipv6_and_base_path() {
        let ep1 = parse_endpoint("https://10.0.0.5:9200/es-proxy/").unwrap();
        assert_eq!(ep1.scheme, "https");
        assert_eq!(ep1.host, "10.0.0.5");
        assert_eq!(ep1.port, 9200);
        assert_eq!(ep1.base_path, "/es-proxy");

        let ep2 = parse_endpoint("http://[::1]:9201").unwrap();
        assert_eq!(ep2.scheme, "http");
        assert_eq!(ep2.host, "::1");
        assert_eq!(ep2.port, 9201);
        assert_eq!(ep2.base_path, "");

        let ep3 = parse_endpoint("https://search.example.com").unwrap();
        assert_eq!(ep3.port, 443);

        assert!(parse_endpoint("es.internal:9200").is_err());
    }

    #[test]
    fn parse_es_command_supports_rest_and_shorthands() {
        let rest = parse_es_command(r#"POST /logs-*/_search {"size":10}"#).unwrap();
        assert_eq!(rest.method, "POST");
        assert_eq!(rest.path_and_query, "/logs-*/_search");
        assert_eq!(rest.body.as_deref(), Some(r#"{"size":10}"#));
        assert!(!rest.is_shorthand);

        assert_eq!(parse_es_command("health").unwrap().path_and_query, "/_cluster/health");
        assert_eq!(parse_es_command("info").unwrap().path_and_query, "/");
        assert!(parse_es_command("indices logs-*").unwrap().path_and_query.starts_with("/_cat/indices/logs-*"));
        assert_eq!(parse_es_command("mapping orders").unwrap().path_and_query, "/orders/_mapping");

        let srch = parse_es_command("search orders").unwrap();
        assert_eq!(srch.method, "POST");
        assert_eq!(srch.path_and_query, "/orders/_search");
        assert_eq!(srch.body.as_deref(), Some(r#"{"size":20}"#));

        let sql = parse_es_command("sql SELECT * FROM orders LIMIT 5").unwrap();
        assert_eq!(sql.method, "POST");
        assert_eq!(sql.path_and_query, "/_sql?format=json");
        assert!(sql.body.unwrap().contains("SELECT * FROM orders LIMIT 5"));

        let del_idx = parse_es_command("delete-index logs-*").unwrap();
        assert_eq!(del_idx.method, "DELETE");
        assert_eq!(del_idx.path_and_query, "/logs-*");

        assert!(parse_es_command("GET http://evil.com/steal").is_err());
        assert!(parse_es_command("unknown_cmd").is_err());
    }

    #[test]
    fn parses_es6_and_es7_hits_total_defensively() {
        assert_eq!(parse_hits_total(Some(&json!(42))), (42, "eq".to_owned()));
        assert_eq!(
            parse_hits_total(Some(&json!({"value": 10000, "relation": "gte"}))),
            (10000, "gte".to_owned())
        );
        assert_eq!(parse_hits_total(None), (0, "eq".to_owned()));
    }

    #[test]
    fn apikey_auto_encodes_id_colon_secret_and_secrets_redact() {
        let mut cfg = sample_cfg();
        cfg.auth_type = "api_key".into();
        let hdr = build_auth_header(&cfg).unwrap().unwrap();
        let expected_b64 = base64::engine::general_purpose::STANDARD.encode("keyId1:rawSecretKeyValue");
        assert_eq!(hdr, format!("ApiKey {expected_b64}"));

        // Already base64 encoded passes through unchanged
        cfg.api_key = Some(expected_b64.clone());
        assert_eq!(build_auth_header(&cfg).unwrap().unwrap(), format!("ApiKey {expected_b64}"));

        // Redaction masks raw password, derived Basic b64, apiKey, and bearer token
        let basic_b64 = base64::engine::general_purpose::STANDARD.encode("elastic:SuperSecretEsPass_123!");
        let noisy = format!(
            "err pw=SuperSecretEsPass_123! auth={basic_b64} ak=keyId1:rawSecretKeyValue bt=bearer-jwt-token-999"
        );
        let cleaned = redact_es_secrets(&noisy, &sample_cfg());
        assert!(!cleaned.contains("SuperSecretEsPass_123!"));
        assert!(!cleaned.contains(&basic_b64));
        assert!(!cleaned.contains("rawSecretKeyValue"));
        assert!(!cleaned.contains("bearer-jwt-token-999"));
    }
}

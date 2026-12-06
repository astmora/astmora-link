//! Pure-Rust S3-compatible Object Storage driver (AWS S3 / MinIO / Cloudflare R2 / Aliyun OSS /
//! Tencent COS / Volcengine TOS) with AWS Signature Version 4 signing, presigned GET URL
//! generation, lightweight XML parsing, and unified `proxy_chain` tunneling.
//!
//! Zero external AWS SDK dependencies — reuses `crate::totp::{sha256, hmac_sha256}`.

use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};

use chrono::Utc;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    backend::{OpsBackend, ResolvedOpsAsset},
    error::{OpsError, OpsResult},
    proxy_chain,
    registry::{DriverTestResult, OpsDriverRegistry},
    totp::{hmac_sha256, sha256},
};

const EMPTY_PAYLOAD_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const MAX_CAT_PREVIEW_BYTES: usize = 256 * 1024;
const DEFAULT_PRESIGN_EXPIRES_SECS: u64 = 900;
const MAX_PRESIGN_EXPIRES_SECS: u64 = 86_400;

/// Resolved runtime S3 endpoint configuration (never logs plaintext secrets).
#[derive(Clone)]
pub struct S3EndpointConfig {
    pub endpoint: String,
    pub region: String,
    pub default_bucket: Option<String>,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub path_style: bool,
    pub tls_skip_verify: bool,
}

impl fmt::Debug for S3EndpointConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3EndpointConfig")
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("default_bucket", &self.default_bucket)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[REDACTED]")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("path_style", &self.path_style)
            .field("tls_skip_verify", &self.tls_skip_verify)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3BucketSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3ObjectEntry {
    pub key: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3ListObjectsResult {
    pub bucket: String,
    pub prefix: String,
    pub delimiter: String,
    pub common_prefixes: Vec<String>,
    pub objects: Vec<S3ObjectEntry>,
    pub is_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_continuation_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct S3ObjectData {
    pub bucket: String,
    pub key: String,
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub etag: Option<String>,
    pub size: u64,
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3ObjectStat {
    pub bucket: String,
    pub key: String,
    pub size: u64,
    pub content_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3PutResult {
    pub bucket: String,
    pub key: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct S3PresignResult {
    pub bucket: String,
    pub key: String,
    pub url: String,
    pub expires_secs: u64,
}

#[derive(Debug, Clone)]
pub struct S3ExecResult {
    pub stdout: String,
    pub data: Value,
    pub elapsed_ms: u64,
    pub via_tunnel: bool,
}

/// Redacts S3 secret key and optional STS session token from any error or output text.
pub fn redact_s3_secrets(text: &str, cfg: &S3EndpointConfig) -> String {
    let mut out = text.to_owned();
    if !cfg.secret_access_key.is_empty() {
        out = out.replace(&cfg.secret_access_key, "[REDACTED]");
        let enc = uri_encode(&cfg.secret_access_key, true);
        if enc != cfg.secret_access_key {
            out = out.replace(&enc, "[REDACTED]");
        }
    }
    if let Some(tok) = cfg.session_token.as_deref().filter(|s| !s.is_empty()) {
        out = out.replace(tok, "[REDACTED]");
        let enc = uri_encode(tok, true);
        if enc != tok {
            out = out.replace(&enc, "[REDACTED]");
        }
    }
    out
}

// ── Endpoint & URI Encoding Helpers ────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEndpoint {
    scheme: String,
    host: String,
    port: u16,
    base_path: String,
}

fn parse_endpoint(raw: &str) -> OpsResult<ParsedEndpoint> {
    let trimmed = raw.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https".to_owned(), r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http".to_owned(), r)
    } else {
        return Err(OpsError::Validation(format!(
            "S3 endpoint 必须以 http:// 或 https:// 开头（收到 `{trimmed}`）"
        )));
    };
    let (authority, base_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(OpsError::Validation("S3 endpoint 缺少主机名".to_owned()));
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(bracket_rest) = authority.strip_prefix('[') {
        let Some((ipv6_host, after)) = bracket_rest.split_once(']') else {
            return Err(OpsError::Validation("无效的 IPv6 S3 endpoint".to_owned()));
        };
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p > 0)
                .ok_or_else(|| OpsError::Validation("无效的 S3 endpoint 端口".to_owned()))?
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
        return Err(OpsError::Validation("S3 endpoint 主机名不能为空".to_owned()));
    }
    Ok(ParsedEndpoint {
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

/// AWS SigV4 RFC 3986 percent-encoding (uppercase hex).
pub fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push('%');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn build_target_host_and_uri(
    ep: &ParsedEndpoint,
    path_style: bool,
    bucket: Option<&str>,
    key: Option<&str>,
) -> OpsResult<(String, String, String)> {
    let clean_bucket = bucket.map(|b| b.trim().trim_matches('/')).filter(|b| !b.is_empty());
    let clean_key = key.map(|k| k.trim_start_matches('/')).filter(|k| !k.is_empty());

    let (target_host, rel_path) = match (path_style, clean_bucket, clean_key) {
        (_, None, _) => (ep.host.clone(), "/".to_owned()),
        (true, Some(b), None) => (ep.host.clone(), format!("/{}", uri_encode(b, true))),
        (true, Some(b), Some(k)) => (
            ep.host.clone(),
            format!("/{}/{}", uri_encode(b, true), uri_encode(k, false)),
        ),
        (false, Some(b), None) => (format!("{b}.{}", ep.host), "/".to_owned()),
        (false, Some(b), Some(k)) => (
            format!("{b}.{}", ep.host),
            format!("/{}", uri_encode(k, false)),
        ),
    };

    let canonical_uri = if ep.base_path.is_empty() {
        rel_path
    } else {
        let enc_base = uri_encode(ep.base_path.trim_end_matches('/'), false);
        if rel_path == "/" {
            if enc_base.is_empty() {
                "/".to_owned()
            } else {
                enc_base
            }
        } else {
            format!("{enc_base}{rel_path}")
        }
    };

    let logical_host = format_host_header(&ep.scheme, &target_host, ep.port);
    Ok((target_host, logical_host, canonical_uri))
}

fn build_canonical_query(params: &[(String, String)]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut encoded: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    encoded.sort();
    encoded
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

// ── AWS Signature Version 4 ────────────────────────────────────────────────

fn derive_signing_key(
    secret_access_key: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> [u8; 32] {
    let k_secret = format!("AWS4{secret_access_key}");
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

fn normalize_header_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = false;
    for ch in raw.trim().chars() {
        if ch == ' ' || ch == '\t' {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out
}

/// Computes AWS Signature Version 4 `Authorization` header and lowercase hex signature.
///
/// `headers` must contain all headers to sign (including `host`, `x-amz-date`, and
/// `x-amz-content-sha256` for standard S3 requests).
#[allow(clippy::too_many_arguments)]
pub fn sign_v4_request_at(
    method: &str,
    canonical_uri: &str,
    query_params: &[(String, String)],
    headers: &[(String, String)],
    payload_hash: &str,
    access_key_id: &str,
    secret_access_key: &str,
    region: &str,
    service: &str,
    amz_date: &str,
) -> (String, String) {
    let date_stamp = &amz_date[..8.min(amz_date.len())];
    let canonical_query = build_canonical_query(query_params);

    let mut norm_headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), normalize_header_value(v)))
        .collect();
    norm_headers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut canonical_headers = String::new();
    let mut signed_header_names = Vec::with_capacity(norm_headers.len());
    for (k, v) in &norm_headers {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
        signed_header_names.push(k.as_str());
    }
    let signed_headers = signed_header_names.join(";");

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        canonical_uri,
        canonical_query,
        canonical_headers,
        signed_headers,
        payload_hash
    );

    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let canonical_hash = hex::encode(sha256(canonical_request.as_bytes()));
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{canonical_hash}"
    );

    let signing_key = derive_signing_key(secret_access_key, date_stamp, region, service);
    let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key_id}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    (authorization, signature)
}

/// Generates a locally signed AWS SigV4 presigned GET URL at an explicit timestamp (`YYYYMMDDTHHMMSSZ`).
pub fn presign_get_url_at(
    cfg: &S3EndpointConfig,
    bucket: &str,
    key: &str,
    expires_secs: u64,
    amz_date: &str,
) -> OpsResult<S3PresignResult> {
    let bucket_clean = bucket.trim().trim_matches('/');
    let key_clean = key.trim_start_matches('/');
    if bucket_clean.is_empty() || key_clean.is_empty() {
        return Err(OpsError::Validation("presign 需要有效的 bucket 与 key".to_owned()));
    }
    let expires = if expires_secs == 0 {
        DEFAULT_PRESIGN_EXPIRES_SECS
    } else {
        expires_secs.clamp(1, MAX_PRESIGN_EXPIRES_SECS)
    };
    let ep = parse_endpoint(&cfg.endpoint)?;
    let (_, logical_host, canonical_uri) =
        build_target_host_and_uri(&ep, cfg.path_style, Some(bucket_clean), Some(key_clean))?;

    let date_stamp = &amz_date[..8.min(amz_date.len())];
    let region = if cfg.region.trim().is_empty() {
        "us-east-1"
    } else {
        cfg.region.trim()
    };
    let credential_scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let credential = format!("{}/{credential_scope}", cfg.access_key_id);

    let mut query_params = vec![
        ("X-Amz-Algorithm".to_owned(), "AWS4-HMAC-SHA256".to_owned()),
        ("X-Amz-Credential".to_owned(), credential),
        ("X-Amz-Date".to_owned(), amz_date.to_owned()),
        ("X-Amz-Expires".to_owned(), expires.to_string()),
        ("X-Amz-SignedHeaders".to_owned(), "host".to_owned()),
    ];
    if let Some(tok) = cfg.session_token.as_deref().filter(|s| !s.is_empty()) {
        query_params.push(("X-Amz-Security-Token".to_owned(), tok.to_owned()));
    }

    let canonical_query = build_canonical_query(&query_params);
    let headers = vec![("host".to_owned(), logical_host.clone())];
    let (_, signature) = sign_v4_request_at(
        "GET",
        &canonical_uri,
        &query_params,
        &headers,
        "UNSIGNED-PAYLOAD",
        &cfg.access_key_id,
        &cfg.secret_access_key,
        region,
        "s3",
        amz_date,
    );

    let url = format!(
        "{}://{logical_host}{canonical_uri}?{canonical_query}&X-Amz-Signature={signature}",
        ep.scheme
    );
    Ok(S3PresignResult {
        bucket: bucket_clean.to_owned(),
        key: key_clean.to_owned(),
        url,
        expires_secs: expires,
    })
}

/// Generates a locally signed AWS SigV4 presigned GET URL using the current UTC time.
pub fn presign_get_url(
    cfg: &S3EndpointConfig,
    bucket: &str,
    key: &str,
    expires_secs: Option<u64>,
) -> OpsResult<S3PresignResult> {
    let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    presign_get_url_at(
        cfg,
        bucket,
        key,
        expires_secs.unwrap_or(DEFAULT_PRESIGN_EXPIRES_SECS),
        &amz_date,
    )
}

// ── Unified HTTP + Proxy Chain Transport ───────────────────────────────────

struct S3RawResponse {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
    via_tunnel: bool,
}

#[allow(clippy::too_many_arguments)]
async fn send_s3_request<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
    method: Method,
    bucket: Option<&str>,
    key: Option<&str>,
    query_params: &[(String, String)],
    body: Vec<u8>,
    content_type: Option<&str>,
    timeout_secs: u64,
) -> OpsResult<S3RawResponse> {
    let ep = parse_endpoint(&cfg.endpoint)?;
    let (target_host, logical_host, canonical_uri) =
        build_target_host_and_uri(&ep, cfg.path_style, bucket, key)?;

    let dialed =
        proxy_chain::dial_for_asset(registry, backend, token, asset, &target_host, ep.port)
            .await
            .map_err(|e| OpsError::DriverConnection(redact_s3_secrets(&e.to_string(), cfg)))?;

    let payload_hash = if body.is_empty() {
        EMPTY_PAYLOAD_SHA256.to_owned()
    } else {
        hex::encode(sha256(&body))
    };
    let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let region = if cfg.region.trim().is_empty() {
        "us-east-1"
    } else {
        cfg.region.trim()
    };

    let mut headers_to_sign: Vec<(String, String)> = vec![
        ("host".to_owned(), logical_host.clone()),
        ("x-amz-content-sha256".to_owned(), payload_hash.clone()),
        ("x-amz-date".to_owned(), amz_date.clone()),
    ];
    if let Some(tok) = cfg.session_token.as_deref().filter(|s| !s.is_empty()) {
        headers_to_sign.push(("x-amz-security-token".to_owned(), tok.to_owned()));
    }

    let (authorization, _) = sign_v4_request_at(
        method.as_str(),
        &canonical_uri,
        query_params,
        &headers_to_sign,
        &payload_hash,
        &cfg.access_key_id,
        &cfg.secret_access_key,
        region,
        "s3",
        &amz_date,
    );

    let canonical_query = build_canonical_query(query_params);
    let qs_suffix = if canonical_query.is_empty() {
        String::new()
    } else {
        format!("?{canonical_query}")
    };

    let actual_url = if dialed.via_tunnel && ep.scheme == "http" {
        let dial_host_disp = if dialed.dial_host.contains(':') && !dialed.dial_host.starts_with('[')
        {
            format!("[{}]", dialed.dial_host)
        } else {
            dialed.dial_host.clone()
        };
        format!(
            "http://{dial_host_disp}:{}{canonical_uri}{qs_suffix}",
            dialed.dial_port
        )
    } else {
        format!("{}://{logical_host}{canonical_uri}{qs_suffix}", ep.scheme)
    };

    let mut client_builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.clamp(2, 300)))
        .no_proxy();
    if cfg.tls_skip_verify {
        client_builder = client_builder.danger_accept_invalid_certs(true);
    }
    if dialed.via_tunnel && ep.scheme == "https" {
        let dial_ip: IpAddr = dialed
            .dial_host
            .parse()
            .unwrap_or_else(|_| IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        client_builder =
            client_builder.resolve(&target_host, SocketAddr::new(dial_ip, dialed.dial_port));
    }
    let client = client_builder
        .build()
        .map_err(|e| OpsError::Internal(format!("构造 S3 HTTP 客户端失败: {e}")))?;

    let mut req = client
        .request(method, &actual_url)
        .header(reqwest::header::HOST, &logical_host)
        .header("x-amz-date", &amz_date)
        .header("x-amz-content-sha256", &payload_hash)
        .header(reqwest::header::AUTHORIZATION, &authorization);

    if let Some(tok) = cfg.session_token.as_deref().filter(|s| !s.is_empty()) {
        req = req.header("x-amz-security-token", tok);
    }
    if let Some(ct) = content_type.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header(reqwest::header::CONTENT_TYPE, ct);
    }
    if !body.is_empty() {
        req = req.body(body);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| OpsError::DriverConnection(redact_s3_secrets(&format!("S3 请求失败: {e}"), cfg)))?;

    let status = resp.status().as_u16();
    let resp_headers = resp.headers().clone();
    let resp_bytes = resp
        .bytes()
        .await
        .map_err(|e| OpsError::DriverQuery(redact_s3_secrets(&format!("读取 S3 响应失败: {e}"), cfg)))?
        .to_vec();

    drop(dialed.lease);

    Ok(S3RawResponse {
        status,
        headers: resp_headers,
        body: resp_bytes,
        via_tunnel: dialed.via_tunnel,
    })
}

fn s3_http_error(action: &str, resp: &S3RawResponse, cfg: &S3EndpointConfig) -> OpsError {
    let body_text = String::from_utf8_lossy(&resp.body);
    let code = xml_find_tag_text(&body_text, "Code");
    let msg = xml_find_tag_text(&body_text, "Message");
    let detail = match (code, msg) {
        (Some(c), Some(m)) => format!("{c}: {m}"),
        (Some(c), None) => c,
        (None, Some(m)) => m,
        (None, None) => body_text.trim().chars().take(240).collect(),
    };
    let clean = redact_s3_secrets(&detail, cfg);
    let full = if clean.is_empty() {
        format!("S3 {action} 失败 (HTTP {})", resp.status)
    } else {
        format!("S3 {action} 失败 (HTTP {}): {clean}", resp.status)
    };
    match resp.status {
        404 => OpsError::NotFound(full),
        401 | 403 => OpsError::DriverConnection(full),
        _ => OpsError::DriverQuery(full),
    }
}

// ── Lightweight Pure-Rust XML Parser ───────────────────────────────────────

fn xml_unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        let Some(semi) = rest.find(';') else {
            out.push('&');
            break;
        };
        let entity = &rest[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Ok(code) = u32::from_str_radix(&entity[2..], 16)
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                }
            }
            _ if entity.starts_with('#') => {
                if let Ok(code) = entity[1..].parse::<u32>()
                    && let Some(ch) = char::from_u32(code)
                {
                    out.push(ch);
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// Finds all inner slices of `<tag ...>...</tag>` (also handles self-closing `<tag/>` as `""`).
fn xml_find_blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut results = Vec::new();
    let open_prefix = format!("<{tag}");
    let close_tag = format!("</{tag}>");
    let mut pos = 0;

    while let Some(rel_start) = xml[pos..].find(&open_prefix) {
        let start = pos + rel_start;
        let after_name = start + open_prefix.len();
        let next_byte = xml.as_bytes().get(after_name).copied();
        // Ensure exact tag name boundary (`>`, `/`, or whitespace)
        if !matches!(
            next_byte,
            Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
        ) {
            pos = after_name;
            continue;
        }
        let Some(rel_gt) = xml[after_name..].find('>') else {
            break;
        };
        let gt_idx = after_name + rel_gt;
        // Self-closing tag `<Tag .../>`
        if xml.as_bytes().get(gt_idx.saturating_sub(1)) == Some(&b'/') {
            results.push("");
            pos = gt_idx + 1;
            continue;
        }
        let content_start = gt_idx + 1;
        let Some(rel_end) = xml[content_start..].find(&close_tag) else {
            break;
        };
        let content_end = content_start + rel_end;
        results.push(&xml[content_start..content_end]);
        pos = content_end + close_tag.len();
    }
    results
}

fn xml_strip_blocks(xml: &str, tag: &str) -> String {
    let open_prefix = format!("<{tag}");
    let close_tag = format!("</{tag}>");
    let mut out = String::with_capacity(xml.len());
    let mut pos = 0;

    while let Some(rel_start) = xml[pos..].find(&open_prefix) {
        let start = pos + rel_start;
        let after_name = start + open_prefix.len();
        let next_byte = xml.as_bytes().get(after_name).copied();
        if !matches!(
            next_byte,
            Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')
        ) {
            out.push_str(&xml[pos..after_name]);
            pos = after_name;
            continue;
        }
        out.push_str(&xml[pos..start]);
        let Some(rel_gt) = xml[after_name..].find('>') else {
            pos = xml.len();
            break;
        };
        let gt_idx = after_name + rel_gt;
        if xml.as_bytes().get(gt_idx.saturating_sub(1)) == Some(&b'/') {
            pos = gt_idx + 1;
            continue;
        }
        let content_start = gt_idx + 1;
        let Some(rel_end) = xml[content_start..].find(&close_tag) else {
            pos = xml.len();
            break;
        };
        pos = content_start + rel_end + close_tag.len();
    }
    out.push_str(&xml[pos..]);
    out
}

fn xml_find_tag_text(xml: &str, tag: &str) -> Option<String> {
    xml_find_blocks(xml, tag)
        .into_iter()
        .next()
        .map(xml_unescape)
}

pub fn parse_list_buckets_xml(xml: &str) -> Vec<S3BucketSummary> {
    let mut buckets = Vec::new();
    for blk in xml_find_blocks(xml, "Bucket") {
        if let Some(name) = xml_find_tag_text(blk, "Name").filter(|s| !s.is_empty()) {
            let creation_date = xml_find_tag_text(blk, "CreationDate").filter(|s| !s.is_empty());
            buckets.push(S3BucketSummary {
                name,
                creation_date,
            });
        }
    }
    buckets
}

pub fn parse_list_objects_v2_xml(
    xml: &str,
    fallback_bucket: &str,
    fallback_prefix: &str,
    fallback_delimiter: &str,
) -> S3ListObjectsResult {
    let top_level = xml_strip_blocks(&xml_strip_blocks(xml, "Contents"), "CommonPrefixes");

    let bucket = xml_find_tag_text(&top_level, "Name")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_bucket.to_owned());
    let prefix = xml_find_tag_text(&top_level, "Prefix").unwrap_or_else(|| fallback_prefix.to_owned());
    let delimiter = xml_find_tag_text(&top_level, "Delimiter")
        .unwrap_or_else(|| fallback_delimiter.to_owned());
    let is_truncated = xml_find_tag_text(&top_level, "IsTruncated")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    let next_continuation_token =
        xml_find_tag_text(&top_level, "NextContinuationToken").filter(|s| !s.is_empty());

    let mut common_prefixes = Vec::new();
    for blk in xml_find_blocks(xml, "CommonPrefixes") {
        if let Some(p) = xml_find_tag_text(blk, "Prefix").filter(|s| !s.is_empty()) {
            common_prefixes.push(p);
        }
    }

    let mut objects = Vec::new();
    for blk in xml_find_blocks(xml, "Contents") {
        let Some(key) = xml_find_tag_text(blk, "Key").filter(|s| !s.is_empty()) else {
            continue;
        };
        let size = xml_find_tag_text(blk, "Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = xml_find_tag_text(blk, "LastModified").filter(|s| !s.is_empty());
        let etag = xml_find_tag_text(blk, "ETag")
            .map(|s| s.trim().trim_matches('"').to_owned())
            .filter(|s| !s.is_empty());
        let storage_class = xml_find_tag_text(blk, "StorageClass").filter(|s| !s.is_empty());
        objects.push(S3ObjectEntry {
            key,
            size,
            last_modified,
            etag,
            storage_class,
        });
    }

    S3ListObjectsResult {
        bucket,
        prefix,
        delimiter,
        common_prefixes,
        objects,
        is_truncated,
        next_continuation_token,
    }
}

// ── Public S3 Operations ───────────────────────────────────────────────────

pub async fn test_connection<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
) -> OpsResult<DriverTestResult> {
    let started = Instant::now();
    if let Some(bucket) = cfg
        .default_bucket
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let resp = send_s3_request(
            registry,
            backend,
            token,
            asset,
            cfg,
            Method::HEAD,
            Some(bucket),
            None,
            &[],
            Vec::new(),
            None,
            10,
        )
        .await?;
        if resp.status == 405 {
            // Fallback for minimal endpoints that don't handle HEAD /bucket
            let list = list_objects(registry, backend, token, asset, cfg, bucket, "", "/", Some(1), None).await?;
            return Ok(DriverTestResult {
                ok: true,
                latency_ms: started.elapsed().as_millis() as u64,
                version: Some(format!("S3 ({})", cfg.region)),
                message: format!(
                    "S3 连接成功 (bucket={}{})",
                    list.bucket,
                    if resp.via_tunnel { " · 经代理/隧道" } else { "" }
                ),
                via_tunnel: resp.via_tunnel,
                dial_origin: backend.dial_origin().to_owned(),
            });
        }
        if !(200..300).contains(&resp.status) {
            return Err(s3_http_error("HeadBucket", &resp, cfg));
        }
        return Ok(DriverTestResult {
            ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            version: Some(format!("S3 ({})", cfg.region)),
            message: format!(
                "S3 连接成功 (bucket={bucket}{})",
                if resp.via_tunnel { " · 经代理/隧道" } else { "" }
            ),
            via_tunnel: resp.via_tunnel,
            dial_origin: backend.dial_origin().to_owned(),
        });
    }

    let resp = send_s3_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::GET,
        None,
        None,
        &[],
        Vec::new(),
        None,
        10,
    )
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(s3_http_error("ListBuckets", &resp, cfg));
    }
    let body_text = String::from_utf8_lossy(&resp.body);
    let buckets = parse_list_buckets_xml(&body_text);
    Ok(DriverTestResult {
        ok: true,
        latency_ms: started.elapsed().as_millis() as u64,
        version: Some(format!("S3 ({})", cfg.region)),
        message: format!(
            "S3 连接成功 ({} buckets, region={}{})",
            buckets.len(),
            cfg.region,
            if resp.via_tunnel { " · 经代理/隧道" } else { "" }
        ),
        via_tunnel: resp.via_tunnel,
        dial_origin: backend.dial_origin().to_owned(),
    })
}

pub async fn list_buckets<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
) -> OpsResult<(Vec<S3BucketSummary>, bool)> {
    let resp = send_s3_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::GET,
        None,
        None,
        &[],
        Vec::new(),
        None,
        20,
    )
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(s3_http_error("ListBuckets", &resp, cfg));
    }
    let xml = String::from_utf8_lossy(&resp.body);
    Ok((parse_list_buckets_xml(&xml), resp.via_tunnel))
}

#[allow(clippy::too_many_arguments)]
pub async fn list_objects<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
    bucket: &str,
    prefix: &str,
    delimiter: &str,
    max_keys: Option<u32>,
    continuation_token: Option<&str>,
) -> OpsResult<S3ListObjectsResult> {
    let bucket_clean = bucket.trim().trim_matches('/');
    if bucket_clean.is_empty() {
        return Err(OpsError::Validation("S3 bucket 名称不能为空".to_owned()));
    }
    let mut params = vec![("list-type".to_owned(), "2".to_owned())];
    if !prefix.is_empty() {
        params.push(("prefix".to_owned(), prefix.to_owned()));
    }
    if !delimiter.is_empty() {
        params.push(("delimiter".to_owned(), delimiter.to_owned()));
    }
    let eff_max = max_keys.unwrap_or(200).clamp(1, 1000);
    params.push(("max-keys".to_owned(), eff_max.to_string()));
    if let Some(ct) = continuation_token.map(str::trim).filter(|s| !s.is_empty()) {
        params.push(("continuation-token".to_owned(), ct.to_owned()));
    }

    let resp = send_s3_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::GET,
        Some(bucket_clean),
        None,
        &params,
        Vec::new(),
        None,
        25,
    )
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(s3_http_error("ListObjectsV2", &resp, cfg));
    }
    let xml = String::from_utf8_lossy(&resp.body);
    Ok(parse_list_objects_v2_xml(&xml, bucket_clean, prefix, delimiter))
}

pub async fn head_object<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
    bucket: &str,
    key: &str,
) -> OpsResult<(S3ObjectStat, bool)> {
    let bucket_clean = bucket.trim().trim_matches('/');
    let key_clean = key.trim_start_matches('/');
    if bucket_clean.is_empty() || key_clean.is_empty() {
        return Err(OpsError::Validation("必须指定有效的 bucket 与 key".to_owned()));
    }
    let resp = send_s3_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::HEAD,
        Some(bucket_clean),
        Some(key_clean),
        &[],
        Vec::new(),
        None,
        20,
    )
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(s3_http_error("HeadObject", &resp, cfg));
    }
    let size = resp
        .headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let content_type = resp
        .headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let etag = resp
        .headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty());
    let last_modified = resp
        .headers
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    Ok((
        S3ObjectStat {
            bucket: bucket_clean.to_owned(),
            key: key_clean.to_owned(),
            size,
            content_type,
            etag,
            last_modified,
        },
        resp.via_tunnel,
    ))
}

pub async fn get_object<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
    bucket: &str,
    key: &str,
) -> OpsResult<(S3ObjectData, bool)> {
    let bucket_clean = bucket.trim().trim_matches('/');
    let key_clean = key.trim_start_matches('/');
    if bucket_clean.is_empty() || key_clean.is_empty() {
        return Err(OpsError::Validation("必须指定有效的 bucket 与 key".to_owned()));
    }
    let resp = send_s3_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::GET,
        Some(bucket_clean),
        Some(key_clean),
        &[],
        Vec::new(),
        None,
        60,
    )
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(s3_http_error("GetObject", &resp, cfg));
    }
    let content_type = resp
        .headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let etag = resp
        .headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty());
    let last_modified = resp
        .headers
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let size = resp.body.len() as u64;

    Ok((
        S3ObjectData {
            bucket: bucket_clean.to_owned(),
            key: key_clean.to_owned(),
            bytes: resp.body,
            content_type,
            etag,
            size,
            last_modified,
        },
        resp.via_tunnel,
    ))
}

#[allow(clippy::too_many_arguments)]
pub async fn put_object<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
    bucket: &str,
    key: &str,
    bytes: Vec<u8>,
    content_type: Option<&str>,
) -> OpsResult<(S3PutResult, bool)> {
    let bucket_clean = bucket.trim().trim_matches('/');
    let key_clean = key.trim_start_matches('/');
    if bucket_clean.is_empty() || key_clean.is_empty() {
        return Err(OpsError::Validation("必须指定有效的 bucket 与 key".to_owned()));
    }
    let size = bytes.len() as u64;
    let eff_ct = content_type
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream");
    let resp = send_s3_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::PUT,
        Some(bucket_clean),
        Some(key_clean),
        &[],
        bytes,
        Some(eff_ct),
        120,
    )
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(s3_http_error("PutObject", &resp, cfg));
    }
    let etag = resp
        .headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty());

    Ok((
        S3PutResult {
            bucket: bucket_clean.to_owned(),
            key: key_clean.to_owned(),
            size,
            etag,
        },
        resp.via_tunnel,
    ))
}

pub async fn delete_object<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
    bucket: &str,
    key: &str,
) -> OpsResult<bool> {
    let bucket_clean = bucket.trim().trim_matches('/');
    let key_clean = key.trim_start_matches('/');
    if bucket_clean.is_empty() || key_clean.is_empty() {
        return Err(OpsError::Validation("必须指定有效的 bucket 与 key".to_owned()));
    }
    let resp = send_s3_request(
        registry,
        backend,
        token,
        asset,
        cfg,
        Method::DELETE,
        Some(bucket_clean),
        Some(key_clean),
        &[],
        Vec::new(),
        None,
        30,
    )
    .await?;
    if !(200..300).contains(&resp.status) {
        return Err(s3_http_error("DeleteObject", &resp, cfg));
    }
    Ok(resp.via_tunnel)
}

// ── CLI Command Parser & Unified Executor ──────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum S3CliCommand {
    Buckets,
    Ls {
        bucket: String,
        prefix: String,
    },
    Stat {
        bucket: String,
        key: String,
    },
    Cat {
        bucket: String,
        key: String,
    },
    Presign {
        bucket: String,
        key: String,
        expires_secs: Option<u64>,
    },
    Put {
        bucket: String,
        key: String,
        text: String,
    },
    Rm {
        bucket: String,
        key: String,
    },
}

fn split_cli_words(raw: &str) -> OpsResult<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = raw.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(esc) = chars.next() {
                    cur.push(esc);
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            other => {
                cur.push(other);
                in_token = true;
            }
        }
    }
    if let Some(q) = quote {
        return Err(OpsError::Validation(format!(
            "S3 命令语法错误：存在未闭合引号 `{q}`"
        )));
    }
    if in_token {
        out.push(cur);
    }
    if out.is_empty() {
        return Err(OpsError::Validation("S3 命令不能为空".to_owned()));
    }
    Ok(out)
}

fn split_bucket_and_key(raw_target: &str, default_bucket: Option<&str>) -> OpsResult<(String, String)> {
    let stripped = raw_target
        .trim()
        .strip_prefix("s3://")
        .unwrap_or(raw_target.trim())
        .trim_start_matches('/');
    if stripped.is_empty() {
        return Err(OpsError::Validation("缺少目标对象路径 `<bucket>/<key>`".to_owned()));
    }
    if let Some((b, k)) = stripped.split_once('/') {
        let bucket = b.trim();
        let key = k.trim_start_matches('/');
        if bucket.is_empty() || key.is_empty() {
            return Err(OpsError::Validation(format!(
                "对象路径必须包含 bucket 与 key（收到 `{raw_target}`）"
            )));
        }
        Ok((bucket.to_owned(), key.to_owned()))
    } else if let Some(def_b) = default_bucket.map(str::trim).filter(|s| !s.is_empty()) {
        Ok((def_b.to_owned(), stripped.to_owned()))
    } else {
        Err(OpsError::Validation(format!(
            "请指定完整对象路径 `<bucket>/<key>`（或在资产中配置默认 bucket），收到 `{raw_target}`"
        )))
    }
}

pub fn parse_s3_command(raw: &str, default_bucket: Option<&str>) -> OpsResult<S3CliCommand> {
    let words = split_cli_words(raw)?;
    let effective = if words[0].eq_ignore_ascii_case("s3") && words.len() > 1 {
        &words[1..]
    } else {
        &words[..]
    };
    let verb = effective[0].to_ascii_lowercase();
    match verb.as_str() {
        "buckets" => Ok(S3CliCommand::Buckets),
        "ls" | "list" => {
            let Some(arg) = effective.get(1) else {
                return Ok(S3CliCommand::Buckets);
            };
            let stripped = arg
                .trim()
                .strip_prefix("s3://")
                .unwrap_or(arg.trim())
                .trim_start_matches('/');
            if stripped.is_empty() {
                return Ok(S3CliCommand::Buckets);
            }
            let (bucket, prefix) = match stripped.split_once('/') {
                Some((b, p)) => (b.to_owned(), p.to_owned()),
                None => (stripped.to_owned(), String::new()),
            };
            Ok(S3CliCommand::Ls { bucket, prefix })
        }
        "stat" | "head" => {
            let target = effective.get(1).ok_or_else(|| {
                OpsError::Validation("用法：`stat <bucket>/<key>`".to_owned())
            })?;
            let (bucket, key) = split_bucket_and_key(target, default_bucket)?;
            Ok(S3CliCommand::Stat { bucket, key })
        }
        "cat" | "get" => {
            let target = effective.get(1).ok_or_else(|| {
                OpsError::Validation("用法：`cat <bucket>/<key>`".to_owned())
            })?;
            let (bucket, key) = split_bucket_and_key(target, default_bucket)?;
            Ok(S3CliCommand::Cat { bucket, key })
        }
        "presign" => {
            let target = effective.get(1).ok_or_else(|| {
                OpsError::Validation("用法：`presign <bucket>/<key> [expires_secs]`".to_owned())
            })?;
            let (bucket, key) = split_bucket_and_key(target, default_bucket)?;
            let expires_secs = match effective.get(2) {
                Some(raw_exp) => {
                    let parsed = raw_exp.parse::<u64>().map_err(|_| {
                        OpsError::Validation(format!(
                            "presign 过期秒数必须为正整数（收到 `{raw_exp}`）"
                        ))
                    })?;
                    if parsed == 0 || parsed > MAX_PRESIGN_EXPIRES_SECS {
                        return Err(OpsError::Validation(format!(
                            "presign 过期秒数需在 1..={MAX_PRESIGN_EXPIRES_SECS} 之间"
                        )));
                    }
                    Some(parsed)
                }
                None => None,
            };
            Ok(S3CliCommand::Presign {
                bucket,
                key,
                expires_secs,
            })
        }
        "rm" | "del" | "delete" => {
            let target = effective.get(1).ok_or_else(|| {
                OpsError::Validation("用法：`rm <bucket>/<key>`".to_owned())
            })?;
            let (bucket, key) = split_bucket_and_key(target, default_bucket)?;
            Ok(S3CliCommand::Rm { bucket, key })
        }
        "put" | "upload" => {
            let target = effective.get(1).ok_or_else(|| {
                OpsError::Validation("用法：`put <bucket>/<key> <text>`".to_owned())
            })?;
            if effective.len() < 3 {
                return Err(OpsError::Validation(
                    "用法：`put <bucket>/<key> <text>`（缺少写入内容）".to_owned(),
                ));
            }
            let (bucket, key) = split_bucket_and_key(target, default_bucket)?;
            let text = effective[2..].join(" ");
            Ok(S3CliCommand::Put { bucket, key, text })
        }
        other => Err(OpsError::Validation(format!(
            "不支持的 S3 命令 `{other}`（支持 buckets / ls / stat / head / cat / presign / put / rm）"
        ))),
    }
}

pub async fn execute_s3_command<B: OpsBackend>(
    registry: &OpsDriverRegistry,
    backend: &B,
    token: &str,
    asset: &ResolvedOpsAsset,
    cfg: &S3EndpointConfig,
    raw_command: &str,
) -> OpsResult<S3ExecResult> {
    let started = Instant::now();
    let cmd = parse_s3_command(raw_command, cfg.default_bucket.as_deref())?;

    match cmd {
        S3CliCommand::Buckets => {
            let (buckets, via_tunnel) = list_buckets(registry, backend, token, asset, cfg).await?;
            let stdout = if buckets.is_empty() {
                "(no buckets)".to_owned()
            } else {
                buckets
                    .iter()
                    .map(|b| match b.creation_date.as_deref() {
                        Some(ts) => format!("{}\t{ts}", b.name),
                        None => b.name.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            Ok(S3ExecResult {
                stdout,
                data: json!({ "buckets": buckets }),
                elapsed_ms: started.elapsed().as_millis() as u64,
                via_tunnel,
            })
        }
        S3CliCommand::Ls { bucket, prefix } => {
            let listing =
                list_objects(registry, backend, token, asset, cfg, &bucket, &prefix, "/", Some(200), None)
                    .await?;
            let mut lines = Vec::new();
            for p in &listing.common_prefixes {
                lines.push(format!("PRE\t{p}"));
            }
            for obj in &listing.objects {
                let ts = obj.last_modified.as_deref().unwrap_or("-");
                lines.push(format!("{}\t{}\t{ts}", obj.size, obj.key));
            }
            if lines.is_empty() {
                lines.push("(empty)".to_owned());
            }
            Ok(S3ExecResult {
                stdout: lines.join("\n"),
                data: serde_json::to_value(&listing).unwrap_or_else(|_| json!({})),
                elapsed_ms: started.elapsed().as_millis() as u64,
                via_tunnel: false,
            })
        }
        S3CliCommand::Stat { bucket, key } => {
            let (stat, via_tunnel) =
                head_object(registry, backend, token, asset, cfg, &bucket, &key).await?;
            let stdout = format!(
                "s3://{}/{}\nsize: {}\ncontent-type: {}\netag: {}\nlast-modified: {}",
                stat.bucket,
                stat.key,
                stat.size,
                stat.content_type,
                stat.etag.as_deref().unwrap_or("-"),
                stat.last_modified.as_deref().unwrap_or("-"),
            );
            Ok(S3ExecResult {
                stdout,
                data: serde_json::to_value(&stat).unwrap_or_else(|_| json!({})),
                elapsed_ms: started.elapsed().as_millis() as u64,
                via_tunnel,
            })
        }
        S3CliCommand::Cat { bucket, key } => {
            let (obj, via_tunnel) =
                get_object(registry, backend, token, asset, cfg, &bucket, &key).await?;
            let truncated = obj.bytes.len() > MAX_CAT_PREVIEW_BYTES;
            let slice = if truncated {
                &obj.bytes[..MAX_CAT_PREVIEW_BYTES]
            } else {
                &obj.bytes[..]
            };
            let text = redact_s3_secrets(&String::from_utf8_lossy(slice), cfg);
            Ok(S3ExecResult {
                stdout: text,
                data: json!({
                    "bucket": obj.bucket,
                    "key": obj.key,
                    "size": obj.size,
                    "contentType": obj.content_type,
                    "etag": obj.etag,
                    "truncated": truncated,
                }),
                elapsed_ms: started.elapsed().as_millis() as u64,
                via_tunnel,
            })
        }
        S3CliCommand::Presign {
            bucket,
            key,
            expires_secs,
        } => {
            let res = presign_get_url(cfg, &bucket, &key, expires_secs)?;
            Ok(S3ExecResult {
                stdout: res.url.clone(),
                data: serde_json::to_value(&res).unwrap_or_else(|_| json!({})),
                elapsed_ms: started.elapsed().as_millis() as u64,
                via_tunnel: false,
            })
        }
        S3CliCommand::Put { bucket, key, text } => {
            let ct = if key.ends_with(".json") || text.trim_start().starts_with('{') {
                "application/json; charset=utf-8"
            } else {
                "text/plain; charset=utf-8"
            };
            let (res, via_tunnel) = put_object(
                registry,
                backend,
                token,
                asset,
                cfg,
                &bucket,
                &key,
                text.into_bytes(),
                Some(ct),
            )
            .await?;
            Ok(S3ExecResult {
                stdout: format!(
                    "uploaded s3://{}/{} ({} bytes)",
                    res.bucket, res.key, res.size
                ),
                data: serde_json::to_value(&res).unwrap_or_else(|_| json!({})),
                elapsed_ms: started.elapsed().as_millis() as u64,
                via_tunnel,
            })
        }
        S3CliCommand::Rm { bucket, key } => {
            let via_tunnel =
                delete_object(registry, backend, token, asset, cfg, &bucket, &key).await?;
            Ok(S3ExecResult {
                stdout: format!("deleted s3://{bucket}/{key}"),
                data: json!({ "ok": true, "bucket": bucket, "key": key }),
                elapsed_ms: started.elapsed().as_millis() as u64,
                via_tunnel,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aws_sigv4_official_get_object_vector() {
        // Official AWS S3 SigV4 documentation test vector: "Example: GET Object"
        let headers = vec![
            ("host".to_owned(), "examplebucket.s3.amazonaws.com".to_owned()),
            ("range".to_owned(), "bytes=0-9".to_owned()),
            (
                "x-amz-content-sha256".to_owned(),
                EMPTY_PAYLOAD_SHA256.to_owned(),
            ),
            ("x-amz-date".to_owned(), "20130524T000000Z".to_owned()),
        ];
        let (auth, sig) = sign_v4_request_at(
            "GET",
            "/test.txt",
            &[],
            &headers,
            EMPTY_PAYLOAD_SHA256,
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "us-east-1",
            "s3",
            "20130524T000000Z",
        );
        assert_eq!(
            sig,
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn aws_sigv4_official_presigned_url_vector() {
        // Official AWS S3 SigV4 documentation test vector: "Example: GET Object (Presigned URL)"
        let cfg = S3EndpointConfig {
            endpoint: "https://s3.amazonaws.com".to_owned(),
            region: "us-east-1".to_owned(),
            default_bucket: None,
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_owned(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_owned(),
            session_token: None,
            path_style: false,
            tls_skip_verify: false,
        };
        let res = presign_get_url_at(&cfg, "examplebucket", "test.txt", 86400, "20130524T000000Z")
            .unwrap();
        assert_eq!(
            res.url,
            "https://examplebucket.s3.amazonaws.com/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
        // Secret key must never appear in presigned URL
        assert!(!res.url.contains("wJalrXUtnFEMI"));
    }

    #[test]
    fn xml_parsers_handle_buckets_and_list_objects_v2() {
        let buckets_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListAllMyBucketsResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Buckets>
    <Bucket>
      <Name>prod-assets</Name>
      <CreationDate>2025-02-01T12:00:00.000Z</CreationDate>
    </Bucket>
    <Bucket>
      <Name>logs-archive</Name>
      <CreationDate>2025-03-10T08:30:00.000Z</CreationDate>
    </Bucket>
  </Buckets>
</ListAllMyBucketsResult>"#;
        let buckets = parse_list_buckets_xml(buckets_xml);
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].name, "prod-assets");
        assert_eq!(
            buckets[0].creation_date.as_deref(),
            Some("2025-02-01T12:00:00.000Z")
        );
        assert_eq!(buckets[1].name, "logs-archive");

        let objects_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>prod-assets</Name>
  <Prefix>docs/</Prefix>
  <Delimiter>/</Delimiter>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>tok_page_2</NextContinuationToken>
  <CommonPrefixes><Prefix>docs/2025/</Prefix></CommonPrefixes>
  <CommonPrefixes><Prefix>docs/2026/</Prefix></CommonPrefixes>
  <Contents>
    <Key>docs/readme &amp; notes.txt</Key>
    <LastModified>2026-01-15T10:00:00.000Z</LastModified>
    <ETag>&quot;deadbeef1234&quot;</ETag>
    <Size>4096</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
</ListBucketResult>"#;
        let page = parse_list_objects_v2_xml(objects_xml, "prod-assets", "docs/", "/");
        assert_eq!(page.bucket, "prod-assets");
        assert_eq!(page.prefix, "docs/");
        assert!(page.is_truncated);
        assert_eq!(page.next_continuation_token.as_deref(), Some("tok_page_2"));
        assert_eq!(page.common_prefixes, vec!["docs/2025/", "docs/2026/"]);
        assert_eq!(page.objects.len(), 1);
        assert_eq!(page.objects[0].key, "docs/readme & notes.txt");
        assert_eq!(page.objects[0].size, 4096);
        assert_eq!(page.objects[0].etag.as_deref(), Some("deadbeef1234"));
    }

    #[test]
    fn cli_command_parser_and_secret_redaction() {
        assert_eq!(parse_s3_command("buckets", None).unwrap(), S3CliCommand::Buckets);
        assert_eq!(parse_s3_command("ls", None).unwrap(), S3CliCommand::Buckets);
        assert_eq!(
            parse_s3_command("ls s3://my-bucket/logs/2026/", None).unwrap(),
            S3CliCommand::Ls {
                bucket: "my-bucket".to_owned(),
                prefix: "logs/2026/".to_owned(),
            }
        );
        assert_eq!(
            parse_s3_command("cat app.json", Some("default-b")).unwrap(),
            S3CliCommand::Cat {
                bucket: "default-b".to_owned(),
                key: "app.json".to_owned(),
            }
        );
        assert_eq!(
            parse_s3_command("put my-bucket/hello.txt \"hello world\"", None).unwrap(),
            S3CliCommand::Put {
                bucket: "my-bucket".to_owned(),
                key: "hello.txt".to_owned(),
                text: "hello world".to_owned(),
            }
        );
        assert_eq!(
            parse_s3_command("presign my-bucket/file.bin 1800", None).unwrap(),
            S3CliCommand::Presign {
                bucket: "my-bucket".to_owned(),
                key: "file.bin".to_owned(),
                expires_secs: Some(1800),
            }
        );

        let cfg = S3EndpointConfig {
            endpoint: "http://127.0.0.1:9000".to_owned(),
            region: "us-east-1".to_owned(),
            default_bucket: None,
            access_key_id: "AKIA123".to_owned(),
            secret_access_key: "TOP_SECRET_S3_KEY_XYZ".to_owned(),
            session_token: Some("STS_TOKEN_999".to_owned()),
            path_style: true,
            tls_skip_verify: false,
        };
        let leaked = format!(
            "error with {} and {} in debug: {:?}",
            cfg.secret_access_key,
            cfg.session_token.as_deref().unwrap(),
            cfg
        );
        let redacted = redact_s3_secrets(&leaked, &cfg);
        assert!(!redacted.contains("TOP_SECRET_S3_KEY_XYZ"));
        assert!(!redacted.contains("STS_TOKEN_999"));
        assert!(format!("{cfg:?}").contains("[REDACTED]"));
    }
}

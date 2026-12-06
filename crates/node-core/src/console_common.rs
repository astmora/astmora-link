//! Shared helpers, security guards, reverse proxies, AI skill handlers, Android Shell Boost,
//! native GPU viewer process management, and unified RDP launcher + ephemeral TCP tunnel
//! shared across `local_console.rs`, `desktop_console.rs`, and `lan_web.rs`.

use crate::actions::ActionRegistry;
use crate::android_shell_boost::{AndroidBoostReport, maybe_boost_android_shell_host_async};
use crate::port_forward::{CreatePortForwardRequest, PortForwardManager};
use crate::udp_tunnel::LocalCh1UdpTunnel;
use crate::ws_bridge::{BridgeTarget, WebSessionRegistry, handle_ws_stream};
use astmora_control_proto::{ActionSpec, AssetSummary};
use astmora_identity::{Capability, NodeId, PortProtocol};
use astmora_p2p::{PathSnapshot, PeerLink, PeerPathKind, StreamHeader, StreamKind};
use axum::body::Body;
use axum::extract::ws::{Message as AxumWsMsg, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Json, Response};
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
#[cfg(feature = "web-console")]
use rust_embed::Embed;
use serde::Deserialize;
use serde_json::{Value, json};
use session::control;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path as FsPath, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio_tungstenite::tungstenite::Message as TungMsg;
use tracing::{info, warn};

pub use astmora_control_proto::{
    DEFAULT_LOCAL_API_PORT, DEFAULT_STREAM_UDP_PORT, STREAM_UDP_PORT_MAX, STREAM_UDP_PORT_MIN,
};

pub(crate) const SELF_LOOP_WS_ERROR_MSG: &str =
    "为防止本机控制本机陷入死循环，已禁止在本机浏览器远控当前设备；请从局域网其他电脑或手机控制本机";

pub(crate) const DEFAULT_EPHEMERAL_TCP_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
pub(crate) const DEFAULT_EPHEMERAL_TCP_POLL_INTERVAL: Duration = Duration::from_secs(15);

#[cfg(feature = "web-console")]
#[derive(Embed)]
#[folder = "../../web/dist"]
struct LocalConsoleAssets;

// ── Shared Request DTOs ────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
pub(crate) struct SkillManageBody {
    #[serde(default)]
    pub(crate) agents: Vec<String>,
    #[serde(default)]
    pub(crate) all: bool,
    #[serde(default)]
    pub(crate) server_url: Option<String>,
    #[serde(default)]
    pub(crate) access_key: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TogglePortForwardRequest {
    #[serde(default)]
    pub(crate) enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct OpenNativeRemoteRequest {
    #[serde(default)]
    pub(crate) asset_id: Option<String>,
    #[serde(default)]
    pub(crate) dst_node_id: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) virtual_ip: Option<String>,
    #[serde(default)]
    pub(crate) mode: Option<String>,
    #[serde(default)]
    pub(crate) port: Option<u16>,
    #[serde(default)]
    pub(crate) fps: Option<u32>,
    #[serde(default)]
    pub(crate) bitrate_mbps: Option<u32>,
    #[serde(default)]
    pub(crate) auto_resolution: Option<bool>,
    #[serde(default)]
    pub(crate) virtual_display_mode: Option<String>,
    #[serde(default)]
    pub(crate) virtual_displays: Option<u8>,
    #[serde(default)]
    pub(crate) audio_mode: Option<String>,
    #[serde(default)]
    pub(crate) username: Option<String>,
    #[serde(default)]
    pub(crate) password: Option<String>,
    #[serde(default)]
    pub(crate) domain: Option<String>,
    #[serde(default)]
    pub(crate) credential_id: Option<String>,
    #[serde(default)]
    pub(crate) control_access_key: Option<String>,
    #[serde(default)]
    pub(crate) fullscreen: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AndroidBoostRequest {
    #[serde(default)]
    pub(crate) asset_id: Option<String>,
    #[serde(default)]
    pub(crate) dst_node_id: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) virtual_ip: Option<String>,
    #[serde(default)]
    pub(crate) control_access_key: Option<String>,
    #[serde(default)]
    pub(crate) force: Option<bool>,
}

// ── Security, Auth, Embedded Assets & URL Helpers ─────────────────────────────

/// Generates a cryptographically strong 256-bit local console bearer token from OS CSPRNG.
pub(crate) fn generate_local_token() -> String {
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let mut hex = String::with_capacity(68);
    hex.push_str("loc_");
    for b in raw {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(crate) fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn check_bearer(headers: &HeaderMap, expected: &str) -> bool {
    extract_bearer_token(headers)
        .is_some_and(|t| constant_time_eq(t.as_bytes(), expected.as_bytes()))
}

pub(crate) fn unauthorized_response() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "ok": false, "error": "unauthorized" })),
    )
        .into_response()
}

pub(crate) fn extract_control_key(
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    fallback: Option<String>,
) -> Option<String> {
    headers
        .get("x-control-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            query
                .get("access_key")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or(fallback)
}

pub(crate) fn extract_ws_access_token(
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    fallback: Option<String>,
) -> Option<String> {
    query
        .get("token")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| extract_bearer_token(headers))
        .or(fallback)
}

/// Validates a reverse-proxy subpath (e.g. from `/api/v1/{*path}` or `/ws/v1/ops/{*path}`)
/// against path traversal, empty segments (`//`), backslashes, query/fragment injection, and
/// percent-encoded dot/slash bypasses (`%2e`, `%2f`, `%5c`, case-insensitive).
pub fn validate_proxy_subpath(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty proxy path".into());
    }
    if path.starts_with('/')
        || path.ends_with('/')
        || path.contains("//")
        || path.contains('\\')
        || path.contains('?')
        || path.contains('#')
        || path.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err("invalid characters or empty segment in proxy path".into());
    }
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err("percent-encoded traversal characters forbidden in proxy path".into());
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err("dot or empty segment forbidden in proxy path".into());
        }
    }
    Ok(())
}

fn is_valid_numeric_port(port_str: &str) -> bool {
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok()
}

pub(crate) fn is_loopback_host(host_header: &str) -> bool {
    let h = host_header.trim();
    if h.is_empty()
        || h.contains('@')
        || h.contains('/')
        || h.contains('\\')
        || h.contains('?')
        || h.contains('#')
        || h.chars().any(char::is_whitespace)
    {
        return false;
    }
    if let Some(rest) = h.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return false;
        };
        if !after.is_empty() {
            let Some(port_str) = after.strip_prefix(':') else {
                return false;
            };
            if !is_valid_numeric_port(port_str) {
                return false;
            }
        }
        return host == "::1";
    }
    let host_only = match h.split_once(':') {
        Some((host, port_str)) => {
            if !is_valid_numeric_port(port_str) {
                return false;
            }
            host
        }
        None => h,
    };
    matches!(
        host_only.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost"
    )
}

pub(crate) fn is_loopback_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    is_loopback_host(rest)
}

/// Defends the local loopback console against DNS Rebinding (`Host` validation) and Cross-Origin /
/// Cross-Site WebSocket Hijacking (`Origin` validation on ALL routes and `/internal/ws/*`).
pub async fn enforce_loopback_guard(
    req: Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path();
    let headers = req.headers();

    // 1. Block DNS Rebinding: reject non-UTF-8 or non-loopback `Host` headers.
    for raw_host in headers.get_all(header::HOST) {
        let Ok(host_val) = raw_host.to_str() else {
            warn!(%path, "blocked non-UTF-8 Host header on local console");
            return (StatusCode::FORBIDDEN, "forbidden host").into_response();
        };
        if !is_loopback_host(host_val) {
            warn!(host = %host_val, %path, "blocked non-loopback Host header on local console");
            return (StatusCode::FORBIDDEN, "forbidden host").into_response();
        }
    }

    // 2. Block Cross-Origin requests & Cross-Site WebSocket Hijacking (CSWSH):
    //    - Reject non-UTF-8 `Origin` headers.
    //    - `/internal/ws/*` is strictly for non-browser PeerLink Ch2 loopback bridges (no Origin).
    //    - Any browser request carrying `Origin` on ANY route must originate from loopback.
    for raw_origin in headers.get_all(header::ORIGIN) {
        let Ok(origin) = raw_origin.to_str() else {
            warn!(%path, "blocked non-UTF-8 Origin header on local console");
            return (StatusCode::FORBIDDEN, "cross-origin forbidden").into_response();
        };
        if path.starts_with("/internal/ws/") {
            warn!(%origin, %path, "blocked browser Origin on internal stream bridge");
            return (StatusCode::FORBIDDEN, "cross-origin internal ws forbidden").into_response();
        }
        if !is_loopback_origin(origin) {
            warn!(%origin, %path, "blocked cross-origin request on local console");
            return (StatusCode::FORBIDDEN, "cross-origin forbidden").into_response();
        }
    }

    next.run(req).await
}

#[cfg(feature = "web-console")]
pub fn serve_web_console_index(inject_js: Option<&str>) -> Response {
    let Some(file) = LocalConsoleAssets::get("index.html") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let html = String::from_utf8_lossy(file.data.as_ref());
    let body = match inject_js.map(str::trim).filter(|s| !s.is_empty()) {
        Some(js) => {
            let inject = format!("<script>{js}</script></head>");
            if html.contains("</head>") {
                html.replacen("</head>", &inject, 1)
            } else {
                format!("{inject}{html}")
            }
        }
        None => html.into_owned(),
    };
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

#[cfg(feature = "web-console")]
pub(crate) fn serve_embedded_index(inject_js: &str) -> Response {
    serve_web_console_index(Some(inject_js))
}

#[cfg(not(feature = "web-console"))]
pub(crate) fn serve_embedded_index(_inject_js: &str) -> Response {
    Json(json!({
        "ok": true,
        "service": "moralink-node",
        "role": "node",
        "web_console": false,
        "hint": "Web UI is served by moralink-console (run `moralink-console web` to open the Web Console)"
    }))
    .into_response()
}

#[cfg(feature = "web-console")]
pub fn serve_web_console_path(
    path: &str,
    req_headers: &HeaderMap,
    cache_control: &'static str,
) -> Response {
    let accept_enc = req_headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (file, encoding) = if accept_enc.contains("br")
        && let Some(f) = LocalConsoleAssets::get(&format!("{path}.br"))
    {
        (f, Some("br"))
    } else if accept_enc.contains("gzip")
        && let Some(f) = LocalConsoleAssets::get(&format!("{path}.gz"))
    {
        (f, Some("gzip"))
    } else if let Some(f) = LocalConsoleAssets::get(path) {
        (f, None)
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let hash = file.metadata.sha256_hash();
    let mut hash_hex = String::with_capacity(16);
    for b in &hash[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hash_hex, "{b:02x}");
    }
    let etag = match encoding {
        Some(enc) => format!("\"{hash_hex}-{enc}\""),
        None => format!("\"{hash_hex}\""),
    };
    if req_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag))
    {
        return (
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, cache_control.to_string()),
                (header::VARY, "Accept-Encoding".to_string()),
            ],
        )
            .into_response();
    }

    let mime_str = if path.ends_with(".webmanifest") {
        "application/manifest+json".to_string()
    } else if path.ends_with(".ico") {
        "image/x-icon".to_string()
    } else {
        mime_guess::from_path(path).first_or_octet_stream().as_ref().to_string()
    };
    let body = match file.data {
        std::borrow::Cow::Borrowed(slice) => axum::body::Bytes::from_static(slice),
        std::borrow::Cow::Owned(vec) => axum::body::Bytes::from(vec),
    };
    let mut resp = (
        [
            (header::CONTENT_TYPE, mime_str),
            (header::CACHE_CONTROL, cache_control.to_string()),
            (header::ETAG, etag),
            (header::VARY, "Accept-Encoding".to_string()),
        ],
        body,
    )
        .into_response();
    if let Some(enc) = encoding
        && let Ok(val) = HeaderValue::from_str(enc)
    {
        resp.headers_mut().insert(header::CONTENT_ENCODING, val);
    }
    resp
}

#[cfg(feature = "web-console")]
fn serve_local_embedded_path(
    path: &str,
    req_headers: &HeaderMap,
    cache_control: &'static str,
) -> Response {
    serve_web_console_path(path, req_headers, cache_control)
}

#[cfg(not(feature = "web-console"))]
fn serve_local_embedded_path(
    _path: &str,
    _req_headers: &HeaderMap,
    _cache_control: &'static str,
) -> Response {
    StatusCode::NOT_FOUND.into_response()
}

pub(crate) async fn serve_local_favicon(headers: HeaderMap) -> Response {
    serve_local_embedded_path("favicon.svg", &headers, "public, max-age=86400")
}

pub(crate) async fn serve_local_favicon_ico(headers: HeaderMap) -> Response {
    serve_local_embedded_path("favicon.ico", &headers, "public, max-age=86400")
}

pub(crate) async fn serve_local_manifest(headers: HeaderMap) -> Response {
    serve_local_embedded_path("manifest.webmanifest", &headers, "public, max-age=86400")
}

pub(crate) async fn serve_local_asset(
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Response {
    serve_local_embedded_path(
        &format!("assets/{path}"),
        &headers,
        "public, max-age=31536000, immutable",
    )
}

pub(crate) fn url_encode_simple(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub(crate) fn http_url_to_ws_base(server_url: &str) -> String {
    let trimmed = server_url.trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        format!("ws://{trimmed}")
    }
}

pub(crate) fn format_reqwest_error(err: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut parts = vec![err.to_string()];
    let mut cur = err.source();
    while let Some(src) = cur {
        let s = src.to_string();
        if !parts.iter().any(|p| p == &s) {
            parts.push(s);
        }
        cur = src.source();
    }
    parts.join(" -> ")
}

// ── Stream / Asset / Topology Enrichment Helpers ──────────────────────────────

/// Appends the built-in `stream.moralink` capability spec when this node hosts the integrated
/// 60fps streaming engine (`stream_port`) and local WS bridge (`bridge_port`).
pub fn actions_with_stream(
    actions: &ActionRegistry,
    bridge_port: Option<u16>,
    stream_port: Option<u16>,
) -> Vec<ActionSpec> {
    let mut specs = actions.specs();
    if let (Some(bp), Some(sp)) = (bridge_port, stream_port)
        && bp != 0
        && sp != 0
        && !specs.iter().any(|s| s.name == "stream.moralink")
    {
        specs.push(ActionSpec {
            name: "stream.moralink".into(),
            description: format!(
                "MoraLink real-time remote desktop/audio host (UDP :{sp}, WS bridge :{bp})"
            ),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "bridge_port": { "type": "integer", "default": bp },
                    "stream_port": { "type": "integer", "default": sp }
                }
            }),
            dangerous: false,
            required_cap: Capability::Observe,
        });
        specs.sort_by(|a, b| a.name.cmp(&b.name));
    }
    specs
}

pub(crate) fn resolve_bridge_port(
    query: &HashMap<String, String>,
    asset: Option<&AssetSummary>,
) -> u16 {
    if let Some(p) = query
        .get("bridge_port")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p >= 1024)
    {
        return p;
    }
    if let Some(a) = asset
        && let Some(spec) = a.actions.iter().find(|s| s.name == "stream.moralink")
        && let Some(p) = spec
            .params_schema
            .pointer("/properties/bridge_port/default")
            .and_then(Value::as_u64)
            .and_then(|v| u16::try_from(v).ok())
        && p >= 1024
    {
        return p;
    }
    DEFAULT_LOCAL_API_PORT
}

pub(crate) fn advertised_stream_udp_port(asset: &AssetSummary) -> Option<u16> {
    asset
        .actions
        .iter()
        .find(|s| s.name == "stream.moralink")
        .and_then(|s| s.params_schema.pointer("/properties/stream_port/default"))
        .and_then(Value::as_u64)
        .and_then(|v| u16::try_from(v).ok())
        .filter(|&p| p >= 1024)
}

pub(crate) fn resolve_stream_udp_port(asset: Option<&AssetSummary>) -> u16 {
    asset
        .and_then(advertised_stream_udp_port)
        .unwrap_or(DEFAULT_STREAM_UDP_PORT)
}

pub(crate) fn query_stream_port_override(
    query: &HashMap<String, String>,
    default_port: u16,
) -> u16 {
    query
        .get("stream_port")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p == default_port || (STREAM_UDP_PORT_MIN..=STREAM_UDP_PORT_MAX).contains(&p))
        .unwrap_or(default_port)
}

pub(crate) fn effective_stream_udp_port(
    query: &HashMap<String, String>,
    asset: Option<&AssetSummary>,
) -> Option<u16> {
    asset
        .and_then(advertised_stream_udp_port)
        .map(|base| query_stream_port_override(query, base))
        .or_else(|| {
            query
                .get("stream_port")
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|&p| (STREAM_UDP_PORT_MIN..=STREAM_UDP_PORT_MAX).contains(&p))
        })
}

pub(crate) fn build_internal_stream_uri(
    bridge_port: u16,
    query: &HashMap<String, String>,
) -> String {
    let mut parts = Vec::new();
    for key in [
        "fps",
        "bitrate_mbps",
        "audio_mode",
        "display",
        "virtual_display_mode",
        "virtual_displays",
        "auto_resolution",
        "window_w",
        "window_h",
        "stream_port",
        "is_android",
    ] {
        if let Some(val) = query.get(key)
            && !val.trim().is_empty()
        {
            parts.push(format!("{key}={}", url_encode_simple(val.trim())));
        }
    }
    if parts.is_empty() {
        format!("ws://127.0.0.1:{bridge_port}/internal/ws/stream")
    } else {
        format!(
            "ws://127.0.0.1:{bridge_port}/internal/ws/stream?{}",
            parts.join("&")
        )
    }
}

pub(crate) fn build_server_ws_fallback_url(
    server_url: &str,
    asset_id: &str,
    access_key: &str,
    query: &HashMap<String, String>,
) -> String {
    let ws_base = http_url_to_ws_base(server_url);
    let mut parts = vec![format!("token={}", url_encode_simple(access_key))];
    for (k, v) in query {
        if k == "token" || v.trim().is_empty() {
            continue;
        }
        parts.push(format!("{}={}", url_encode_simple(k), url_encode_simple(v)));
    }
    format!(
        "{ws_base}/ws/v1/assets/{}/stream?{}",
        url_encode_simple(asset_id),
        parts.join("&")
    )
}

/// Picks smooth path-aware streaming defaults (`(bitrate_bps, fec_parity)`) so LAN/WAN direct
/// links stay crisp at 60fps while high-RTT overseas relays never collapse under 16 Mbps bursts.
pub(crate) fn recommended_stream_params(
    lan_or_tun_direct: bool,
    snap: Option<&PathSnapshot>,
    is_phone: bool,
) -> (u32, u8) {
    if lan_or_tun_direct {
        return if is_phone {
            (14_000_000, 6)
        } else {
            (20_000_000, 6)
        };
    }
    match snap {
        Some(s) if s.kind == PeerPathKind::Direct => {
            if s.rtt_ms <= 30 {
                if is_phone {
                    (10_000_000, 8)
                } else {
                    (12_000_000, 8)
                }
            } else if is_phone {
                (8_000_000, 8)
            } else {
                (10_000_000, 8)
            }
        }
        Some(s) => {
            // Relay path: cap initial bitrate to prevent overseas queue bloat & IDR death spirals;
            // host ABR will adapt further if needed.
            if s.rtt_ms <= 120 {
                (6_000_000, 8)
            } else {
                (4_500_000, 8)
            }
        }
        None => {
            if is_phone {
                (10_000_000, 8)
            } else {
                (12_000_000, 8)
            }
        }
    }
}

pub(crate) fn build_bridge_target(
    udp_addr: SocketAddr,
    query: &HashMap<String, String>,
    is_self: bool,
) -> BridgeTarget {
    let fps = query
        .get("fps")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(60)
        .clamp(15, 120);
    let bitrate_mbps = query
        .get("bitrate_mbps")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(12)
        .clamp(2, 80);
    let audio_mode = match query.get("audio_mode").map(String::as_str) {
        Some("host") => control::AudioMode::Host,
        Some("both") => control::AudioMode::Both,
        _ => control::AudioMode::Viewer,
    };
    let virtual_display_mode = match query.get("virtual_display_mode").map(String::as_str) {
        Some("exclusive") => control::VirtualDisplayMode::Exclusive,
        Some("extend") => control::VirtualDisplayMode::Extend,
        _ => control::VirtualDisplayMode::Off,
    };
    let auto_resolution = query
        .get("auto_resolution")
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"));
    let init_width = if auto_resolution {
        query
            .get("window_w")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&w| w >= 640)
    } else {
        None
    };
    let init_height = if auto_resolution {
        query
            .get("window_h")
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&h| h >= 480)
    } else {
        None
    };

    let is_android_hint = match query.get("is_android").map(String::as_str) {
        Some("1" | "true" | "yes") => true,
        Some("0" | "false" | "no") => false,
        _ => (16891..=16898).contains(&udp_addr.port()),
    };

    BridgeTarget {
        udp_addr,
        display_addr: udp_addr.to_string(),
        host_key: udp_addr.ip().to_string(),
        is_self,
        is_android_hint,
        fps,
        bitrate: bitrate_mbps.saturating_mul(1_000_000),
        parity: 8,
        audio_mode,
        display: query
            .get("display")
            .filter(|s| !s.trim().is_empty())
            .cloned(),
        virtual_display_mode,
        virtual_displays: query
            .get("virtual_displays")
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|&n| (1..=4).contains(&n)),
        init_width,
        init_height,
        adaptive_summary: None,
        need_start_self_host: false,
    }
}

pub(crate) fn internal_ws_stream_with(
    stream_port: Option<u16>,
    ws_sessions: Arc<WebSessionRegistry>,
    query: HashMap<String, String>,
    ws: WebSocketUpgrade,
) -> Response {
    let Some(base_stream_port) = stream_port else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "this node has built-in streaming host disabled",
        )
            .into_response();
    };
    let stream_port = query_stream_port_override(&query, base_stream_port);
    let target = build_bridge_target(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), stream_port),
        &query,
        true,
    );
    ws.on_upgrade(move |socket| async move {
        handle_ws_stream(socket, target, ws_sessions, None, None).await;
    })
}

pub(crate) async fn send_ws_fatal_error(ws: &mut WebSocket, message: &str) {
    let _ = ws
        .send(AxumWsMsg::Text(
            json!({ "t": "error", "fatal": true, "message": message })
                .to_string()
                .into(),
        ))
        .await;
    let _ = ws.close().await;
}

pub(crate) async fn bridge_ws_streams<S>(
    client_ws: WebSocket,
    upstream_ws: tokio_tungstenite::WebSocketStream<S>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut c_tx, mut c_rx) = client_ws.split();
    let (mut u_tx, mut u_rx) = upstream_ws.split();

    // Priority-separated, drop-stale-video queues so browser TCP congestion never backs up
    // upstream KCP/WS streams or starves mouse/keyboard/control frames.
    let (c_ctrl_tx, mut c_ctrl_rx) = tokio::sync::mpsc::channel::<AxumWsMsg>(64);
    let (c_audio_tx, mut c_audio_rx) = tokio::sync::mpsc::channel::<AxumWsMsg>(8);
    let (c_video_tx, mut c_video_rx) = tokio::sync::mpsc::channel::<AxumWsMsg>(8);
    let (u_ctrl_tx, mut u_ctrl_rx) = tokio::sync::mpsc::channel::<TungMsg>(16);

    let c_to_u = async move {
        loop {
            let next_msg = tokio::select! {
                biased;
                Some(m) = u_ctrl_rx.recv() => Some(m),
                incoming = c_rx.next() => {
                    match incoming {
                        Some(Ok(AxumWsMsg::Text(t))) => Some(TungMsg::Text(t.to_string())),
                        Some(Ok(AxumWsMsg::Binary(b))) => Some(TungMsg::Binary(b.to_vec())),
                        Some(Ok(AxumWsMsg::Ping(p))) => Some(TungMsg::Ping(p.to_vec())),
                        Some(Ok(AxumWsMsg::Pong(p))) => Some(TungMsg::Pong(p.to_vec())),
                        Some(Ok(AxumWsMsg::Close(_))) => {
                            let _ = u_tx.send(TungMsg::Close(None)).await;
                            None
                        }
                        _ => None,
                    }
                }
            };
            let Some(mapped) = next_msg else { break };
            if u_tx.send(mapped).await.is_err() {
                break;
            }
        }
    };

    let u_reader = async move {
        let mut wait_idr = false;
        let mut last_refresh: Option<Instant> = None;
        while let Some(Ok(msg)) = u_rx.next().await {
            match msg {
                TungMsg::Binary(b) if b.len() >= 2 && b[0] == crate::ws_bridge::WS_BIN_VIDEO => {
                    let is_idr = (b[1] & 0x01) != 0;
                    if wait_idr && !is_idr {
                        if last_refresh.is_none_or(|t| t.elapsed() >= Duration::from_millis(650)) {
                            last_refresh = Some(Instant::now());
                            let _ = u_ctrl_tx.try_send(TungMsg::Text(r#"{"t":"refresh"}"#.into()));
                        }
                        continue;
                    }
                    match c_video_tx.try_send(AxumWsMsg::Binary(b.into())) {
                        Ok(()) => wait_idr = false,
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                            wait_idr = true;
                            if last_refresh.is_none_or(|t| t.elapsed() >= Duration::from_millis(650))
                            {
                                last_refresh = Some(Instant::now());
                                let _ =
                                    u_ctrl_tx.try_send(TungMsg::Text(r#"{"t":"refresh"}"#.into()));
                            }
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
                TungMsg::Binary(b) if b.first() == Some(&crate::ws_bridge::WS_BIN_AUDIO) => {
                    if matches!(
                        c_audio_tx.try_send(AxumWsMsg::Binary(b.into())),
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_))
                    ) {
                        break;
                    }
                }
                TungMsg::Binary(b) => {
                    if c_ctrl_tx.send(AxumWsMsg::Binary(b.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Text(t) => {
                    if c_ctrl_tx.send(AxumWsMsg::Text(t.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Ping(p) => {
                    if c_ctrl_tx.send(AxumWsMsg::Ping(p.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Pong(p) => {
                    if c_ctrl_tx.send(AxumWsMsg::Pong(p.into())).await.is_err() {
                        break;
                    }
                }
                TungMsg::Close(_) => {
                    let _ = c_ctrl_tx.send(AxumWsMsg::Close(None)).await;
                    break;
                }
                TungMsg::Frame(_) => continue,
            }
        }
    };

    let c_writer = async move {
        loop {
            let first = tokio::select! {
                biased;
                Some(m) = c_ctrl_rx.recv() => m,
                Some(a) = c_audio_rx.recv() => a,
                Some(v) = c_video_rx.recv() => v,
                else => break,
            };
            if c_tx.feed(first).await.is_err() {
                break;
            }
            let mut fed = 0usize;
            while fed < 8 {
                let next = if let Ok(m) = c_ctrl_rx.try_recv() {
                    Some(m)
                } else if let Ok(a) = c_audio_rx.try_recv() {
                    Some(a)
                } else {
                    None
                };
                let Some(m) = next else { break };
                if c_tx.feed(m).await.is_err() {
                    return;
                }
                fed += 1;
            }
            if c_tx.flush().await.is_err() {
                break;
            }
        }
    };

    tokio::select! {
        _ = c_to_u => {}
        _ = async {
            tokio::select! {
                _ = u_reader => {}
                _ = c_writer => {}
            }
        } => {}
    }
}

/// Fetches `/api/v1/topology` from the control plane when configured & authenticated, and enriches
/// it with the `"local"` metadata block. Falls back to `{ "ok": true, "local": local_meta }`.
pub(crate) async fn enrich_topology_response(
    http_client: &reqwest::Client,
    server_url: Option<&str>,
    control_key: Option<&str>,
    local_meta: Value,
) -> Response {
    if let (Some(srv), Some(key)) = (server_url, control_key)
        && !srv.trim().is_empty()
        && !key.trim().is_empty()
    {
        let topo_url = format!("{}/api/v1/topology", srv.trim_end_matches('/'));
        if let Ok(resp) = http_client
            .get(&topo_url)
            .bearer_auth(key)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(mut body) = resp.json::<Value>().await
            && let Some(obj) = body.as_object_mut()
        {
            obj.insert("local".into(), local_meta);
            return Json(body).into_response();
        }
    }

    Json(json!({
        "ok": true,
        "local": local_meta,
    }))
    .into_response()
}

// ── Shared AI Skill API Handlers ──────────────────────────────────────────────

pub(crate) fn handle_skills_get(headers: &HeaderMap, expected_token: &str) -> Response {
    if !check_bearer(headers, expected_token) {
        return unauthorized_response();
    }
    Json(crate::skill_installer::build_skill_status_snapshot()).into_response()
}

pub(crate) fn handle_skills_install(
    headers: &HeaderMap,
    expected_token: &str,
    body: Option<Json<SkillManageBody>>,
    fallback_server_url: Option<String>,
    fallback_access_key: Option<String>,
) -> Response {
    if !check_bearer(headers, expected_token) {
        return unauthorized_response();
    }
    let req = body.map(|b| b.0).unwrap_or_default();
    let eff_key = req
        .access_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_access_key);
    let eff_srv = req
        .server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_server_url);
    if let (Some(srv), Some(key)) = (eff_srv, eff_key) {
        let _ = crate::skill_installer::write_global_ctl_profile(&srv, &key);
    }
    let ids = if req.agents.is_empty() {
        None
    } else {
        Some(req.agents.as_slice())
    };
    let results = crate::skill_installer::install_moralink_skills(ids, None, req.all);
    let ok = results.iter().all(|r| r.ok);
    let status = crate::skill_installer::build_skill_status_snapshot();
    Json(json!({ "ok": ok, "results": results, "status": status })).into_response()
}

pub(crate) fn handle_skills_uninstall(
    headers: &HeaderMap,
    expected_token: &str,
    body: Option<Json<SkillManageBody>>,
) -> Response {
    if !check_bearer(headers, expected_token) {
        return unauthorized_response();
    }
    let req = body.map(|b| b.0).unwrap_or_default();
    let ids = if req.agents.is_empty() {
        None
    } else {
        Some(req.agents.as_slice())
    };
    let results = crate::skill_installer::uninstall_moralink_skills(ids, None);
    let ok = results.iter().all(|r| r.ok);
    let status = crate::skill_installer::build_skill_status_snapshot();
    Json(json!({ "ok": ok, "results": results, "status": status })).into_response()
}

pub(crate) fn handle_skills_sync_profile(
    headers: &HeaderMap,
    expected_token: &str,
    req: SkillManageBody,
    fallback_server_url: Option<String>,
    fallback_access_key: Option<String>,
) -> Response {
    if !check_bearer(headers, expected_token) {
        return unauthorized_response();
    }
    let Some(srv) = req
        .server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_server_url)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺少服务端地址 server_url" })),
        )
            .into_response();
    };
    let Some(key) = req
        .access_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fallback_access_key)
    else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺少访问密钥 access_key" })),
        )
            .into_response();
    };
    match crate::skill_installer::write_global_ctl_profile(&srv, &key) {
        Ok(written) => Json(json!({
            "ok": true,
            "written": written,
            "status": crate::skill_installer::build_skill_status_snapshot(),
        }))
        .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

// ── Shared Android Shell Boost Helpers ────────────────────────────────────────

pub(crate) async fn boost_android_phone_before_stream(
    cache_key: String,
    ips: Vec<String>,
    name_hint: Option<String>,
) {
    let _ = maybe_boost_android_shell_host_async(
        cache_key,
        ips,
        name_hint,
        false,
        Duration::from_millis(2200),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn execute_android_boost(
    http_client: &reqwest::Client,
    server_url: Option<&str>,
    asset_id: Option<&str>,
    control_access_key: Option<&str>,
    cache_key: String,
    ips: Vec<String>,
    name_hint: Option<String>,
    force: bool,
) -> Response {
    let adb_report = maybe_boost_android_shell_host_async(
        cache_key,
        ips,
        name_hint,
        force,
        Duration::from_millis(3200),
    )
    .await;

    // Also try on-device Shizuku/Root self-boost over control plane if ADB wasn't enough.
    let mut remote_result: Option<Value> = None;
    if !adb_report.is_ready()
        && let Some(srv) = server_url.map(str::trim).filter(|s| !s.is_empty())
        && let Some(aid) = asset_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(ctl_key) = control_access_key.map(str::trim).filter(|s| !s.is_empty())
    {
        let url = format!(
            "{}/api/v1/assets/{}/invoke",
            srv.trim_end_matches('/'),
            url_encode_simple(aid)
        );
        if let Ok(resp) = http_client
            .post(&url)
            .bearer_auth(ctl_key)
            .timeout(Duration::from_secs(8))
            .json(&json!({ "action": "android.shell.boost", "params": {} }))
            .send()
            .await
            && let Ok(v) = resp.json::<Value>().await
        {
            remote_result = Some(v);
        }
    }

    let remote_ready = remote_result.as_ref().is_some_and(|v| {
        v.get("ok").and_then(Value::as_bool) == Some(true)
            && v.pointer("/result/running")
                .and_then(Value::as_bool)
                .unwrap_or(false)
    });
    let ready = adb_report.is_ready() || remote_ready;
    Json(json!({
        "ok": ready,
        "running": ready,
        "adb": adb_report,
        "remote": remote_result,
        "detail": if adb_report.is_ready() {
            adb_report.detail.clone()
        } else if remote_ready {
            remote_result
                .as_ref()
                .and_then(|v| v.pointer("/result/message").and_then(Value::as_str))
                .unwrap_or("手机端已通过 Shizuku / Root 自动唤醒免弹窗特权引擎")
                .to_string()
        } else {
            let remote_err = remote_result
                .as_ref()
                .and_then(|v| {
                    v.pointer("/result/error")
                        .or_else(|| v.get("error"))
                        .and_then(Value::as_str)
                })
                .unwrap_or("");
            if !remote_err.is_empty() {
                format!("{}；手机端：{}", adb_report.detail, remote_err)
            } else {
                adb_report.detail.clone()
            }
        }
    }))
    .into_response()
}

pub(crate) fn extract_asset_invoke_id(path: &str) -> Option<&str> {
    validate_proxy_subpath(path).ok()?;
    let rest = path.strip_prefix("assets/")?;
    let asset_id = rest.strip_suffix("/invoke")?;
    if asset_id.is_empty() || asset_id.contains('/') {
        None
    } else {
        Some(asset_id)
    }
}

pub(crate) fn extract_android_invoke_asset_id(path: &str, body_bytes: &[u8]) -> Option<String> {
    let asset_id = extract_asset_invoke_id(path)?;
    let body: Value = serde_json::from_slice(body_bytes).ok()?;
    let action = body.get("action").and_then(Value::as_str)?;
    if action.starts_with("android.") {
        Some(asset_id.to_string())
    } else {
        None
    }
}

pub(crate) fn response_needs_android_shell_boost(bytes: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    if v.get("ok").and_then(Value::as_bool) != Some(false) {
        return false;
    }
    let Some(err) = v.get("error").and_then(Value::as_str) else {
        return false;
    };
    err.contains("免弹窗特权引擎")
        || err.contains("android-shell-host")
        || err.contains("ShellHostMain")
}

// ── Unified Self-Connect Guard ────────────────────────────────────────────────

pub(crate) struct SelfNodeIdentity<'a> {
    pub(crate) node_id: NodeId,
    pub(crate) virtual_ip: Option<&'a str>,
    pub(crate) primary_asset_id: Option<&'a str>,
}

/// Returns `true` if the requested remote target resolves to THIS local desktop node,
/// blocking recursive hall-of-mirrors self-control loops across BOTH node and controller-only modes.
pub(crate) fn is_self_remote_target(
    identity: &SelfNodeIdentity<'_>,
    req_asset_id: Option<&str>,
    req_dst_node_id: Option<&str>,
    req_virtual_ip: Option<&str>,
    resolved_asset_host_node_id: Option<NodeId>,
) -> bool {
    let self_nid_str = identity.node_id.to_string();
    if req_dst_node_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|id| id == self_nid_str)
    {
        return true;
    }
    if resolved_asset_host_node_id.is_some_and(|nid| nid == identity.node_id) {
        return true;
    }
    if let (Some(rvip), Some(svip)) = (
        req_virtual_ip.map(str::trim).filter(|s| !s.is_empty()),
        identity.virtual_ip.map(str::trim).filter(|s| !s.is_empty()),
    ) && rvip == svip
    {
        return true;
    }
    if let Some(aid) = req_asset_id.map(str::trim).filter(|s| !s.is_empty()) {
        if aid == crate::lan_web::LAN_SELF_SYNTHETIC_ASSET_ID {
            return true;
        }
        if let Some(primary) = identity
            .primary_asset_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && aid == primary
        {
            return true;
        }
    }
    false
}

pub(crate) fn self_loop_open_error_response() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "ok": false,
            "code": "self_loop",
            "error": "禁止原生远控当前本机节点（避免递归套娃死循环），请选择其他设备或改用 Web 预览"
        })),
    )
        .into_response()
}

pub(crate) fn self_invoke_forbidden_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "ok": false,
            "error": "为防止本机控制本机陷入死循环，已禁止在本机桌面控制台远控当前本机；请从局域网其他电脑或手机控制本机"
        })),
    )
        .into_response()
}

// ── Unified Native Viewer Process Management & Launcher ───────────────────────

pub(crate) fn resolve_remote_mode(
    requested_mode: Option<&str>,
    native_viewer_supported: bool,
) -> &'static str {
    let mode = requested_mode
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();
    match mode.as_str() {
        "moralink" | "native" | "stream" => "moralink",
        "rdp" => "rdp",
        _ => {
            if native_viewer_supported {
                "moralink"
            } else {
                "rdp"
            }
        }
    }
}

pub(crate) fn build_remote_window_title(req: &OpenNativeRemoteRequest, fallback: &str) -> String {
    let label = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.virtual_ip
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            req.asset_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback);
    format!("MoraLink · {label}")
}

pub(crate) fn viewer_keys_for_port(
    asset_id: Option<&str>,
    dst_node_id: Option<NodeId>,
    virtual_ip: Option<&str>,
    target: Option<&str>,
    port: u16,
) -> Vec<String> {
    let mut keys = Vec::with_capacity(4);
    let mut push_unique = |k: String| {
        if !k.is_empty() && !keys.iter().any(|x| x == &k) {
            keys.push(k);
        }
    };
    if let Some(aid) = asset_id.map(str::trim).filter(|s| !s.is_empty()) {
        push_unique(format!("{aid}:{port}"));
    }
    if let Some(nid) = dst_node_id {
        push_unique(format!("{nid}:{port}"));
    }
    if let Some(vip) = virtual_ip.map(str::trim).filter(|s| !s.is_empty()) {
        push_unique(format!("{vip}:{port}"));
    }
    if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) {
        push_unique(t.to_string());
    }
    keys
}

static EXITED_VIEWER_PIDS: std::sync::OnceLock<std::sync::Mutex<HashSet<u32>>> =
    std::sync::OnceLock::new();

fn exited_viewer_pids() -> &'static std::sync::Mutex<HashSet<u32>> {
    EXITED_VIEWER_PIDS.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

fn mark_viewer_pid_exited(pid: u32) {
    if let Ok(mut set) = exited_viewer_pids().lock() {
        if set.len() >= 1024 {
            set.clear();
        }
        set.insert(pid);
    }
}

fn prune_exited_viewers(map: &mut HashMap<String, u32>) {
    if let Ok(mut exited) = exited_viewer_pids().lock()
        && !exited.is_empty()
    {
        let mut removed = Vec::new();
        map.retain(|_, pid| {
            if exited.contains(pid) {
                removed.push(*pid);
                false
            } else {
                true
            }
        });
        for pid in removed {
            exited.remove(&pid);
        }
    }
}

/// Terminates any tracked native viewer matching any of `keys` (deduplicating PIDs so each process
/// is signaled at most once) and removes all alias keys pointing to those killed PIDs.
/// Any viewer PIDs that have already exited are pruned first without sending signals to recycled PIDs.
pub(crate) fn terminate_previous_viewers(
    active_viewers: &std::sync::Mutex<HashMap<String, u32>>,
    keys: &[String],
) -> bool {
    let mut pids = HashSet::new();
    if let Ok(mut map) = active_viewers.lock() {
        prune_exited_viewers(&mut map);
        for key in keys {
            if let Some(pid) = map.remove(key) {
                pids.insert(pid);
            }
        }
        if !pids.is_empty() {
            map.retain(|_, pid| !pids.contains(pid));
        }
    }
    for &pid in &pids {
        kill_pid_gracefully(pid);
    }
    !pids.is_empty()
}

pub(crate) fn record_active_viewer(
    active_viewers: &std::sync::Mutex<HashMap<String, u32>>,
    keys: &[String],
    pid: u32,
) {
    if let Ok(mut exited) = exited_viewer_pids().lock() {
        exited.remove(&pid);
    }
    if let Ok(mut map) = active_viewers.lock() {
        prune_exited_viewers(&mut map);
        for key in keys {
            map.insert(key.clone(), pid);
        }
    }
}

pub(crate) fn kill_pid_gracefully(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

const VIEWER_LOG_MAX_BYTES: u64 = 512 * 1024;

fn format_utc_iso8601_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (UTC proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Appends one timestamped diagnostic line to `<state_dir>/viewer.log`, rotating to
/// `<state_dir>/viewer.log.1` when the file exceeds 512 KiB.
pub fn append_viewer_diagnostic_log(state_dir: &FsPath, line: &str) -> PathBuf {
    let path = state_dir.join("viewer.log");
    let _ = std::fs::create_dir_all(state_dir);
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > VIEWER_LOG_MAX_BYTES
    {
        let backup = state_dir.join("viewer.log.1");
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(&path, &backup);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        use std::io::Write;
        let ts = format_utc_iso8601_now();
        let _ = writeln!(file, "[{ts}] {line}");
    }
    path
}

/// Spawns a GUI viewer process, verifies it does not crash immediately (within 350ms),
/// returns real stderr output on early exit, and reaps the child in a background thread
/// so no `<defunct>` zombie processes ever accumulate.
#[allow(dead_code)]
pub(crate) async fn spawn_and_verify_gui_child(cmd: Command, label: &str) -> Result<u32, String> {
    spawn_and_verify_gui_child_with_exit(cmd, label)
        .await
        .map(|(pid, _)| pid)
}

/// Spawns a GUI viewer process, verifies it does not crash within 350ms, reaps it in a background
/// thread, and signals `exit_rx` as soon as the child process terminates so associated tunnels or
/// temporary files can be reclaimed immediately instead of leaking.
pub(crate) async fn spawn_and_verify_gui_child_with_exit(
    mut cmd: Command,
    label: &str,
) -> Result<(u32, oneshot::Receiver<()>), String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // Prevent any transient blank console window flash when spawning child GUI viewers.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Detach from controlling tty so GUI clients (notably FreeRDP) never block on /dev/tty.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }

    let mut child: Child = cmd
        .spawn()
        .map_err(|e| format!("无法启动 {label}: {e}"))?;
    let pid = child.id();

    // Check up to 350ms whether the viewer crashed immediately (e.g., bad display/args).
    let deadline = Instant::now() + Duration::from_millis(350);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut err_buf = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err_buf);
                }
                let detail = err_buf
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("进程立即退出")
                    .trim();
                return Err(format!("{label} 启动失败 ({status}): {detail}"));
            }
            Ok(None) => {
                tokio::time::sleep(Duration::from_millis(35)).await;
            }
            Err(e) => {
                return Err(format!("检测 {label} 进程状态失败: {e}"));
            }
        }
    }

    let (exit_tx, exit_rx) = oneshot::channel();
    let label_owned = label.to_string();
    // Still alive -> spawn a lightweight background reaper thread to drain stderr and reap child.
    let _ = std::thread::Builder::new()
        .name(format!("viewer-reap-{pid}"))
        .spawn(move || {
            let mut tail = std::collections::VecDeque::<String>::with_capacity(16);
            if let Some(stderr) = child.stderr.take() {
                use std::io::BufRead;
                let reader = std::io::BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if tail.len() == 16 {
                        tail.pop_front();
                    }
                    tail.push_back(trimmed.chars().take(240).collect());
                }
            }
            match child.wait() {
                Ok(status) => {
                    let summary = tail.into_iter().collect::<Vec<_>>().join(" | ");
                    let has_diag_stderr = summary.contains("远端结束会话")
                        || summary.contains("失败")
                        || summary.contains("错误");
                    if !status.success() || has_diag_stderr {
                        append_viewer_diagnostic_log(
                            &crate::desktop_console::default_unified_state_dir(),
                            &format!(
                                "[REAPER] pid={pid} label={label_owned} status={status} stderr={summary}"
                            ),
                        );
                    }
                    if !status.success() {
                        warn!(
                            pid,
                            label = %label_owned,
                            %status,
                            stderr = %summary,
                            "GUI viewer exited with non-zero status"
                        );
                    }
                }
                Err(e) => {
                    append_viewer_diagnostic_log(
                        &crate::desktop_console::default_unified_state_dir(),
                        &format!("[REAPER] pid={pid} label={label_owned} wait_err={e}"),
                    );
                }
            }
            let _ = exit_tx.send(());
        });

    Ok((pid, exit_rx))
}

pub(crate) async fn probe_udp_stream_reachable(addr: SocketAddr, timeout: Duration) -> bool {
    let Ok(sock) = tokio::net::UdpSocket::bind("0.0.0.0:0").await else {
        return false;
    };
    let mut sealer = wire::Sealer::plain();
    let ping = control::Msg::Ping { v: 1 };
    let mut pkt = Vec::with_capacity(64);
    sealer.seal(wire::Kind::Control, &control::encode(&ping), &mut pkt);
    if sock.send_to(&pkt, addr).await.is_err() {
        return false;
    }
    let mut buf = [0u8; 1024];
    let mut opener = wire::Opener::plain();
    let started = Instant::now();
    let deadline = started + timeout;
    let retry_at = started + (timeout / 2).max(Duration::from_millis(120));
    let mut retried = false;
    while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
        let step = if !retried {
            retry_at
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO)
                .min(rem)
        } else {
            rem
        };
        match tokio::time::timeout(step, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) if from == addr => {
                if let Ok((kind, body)) = opener.open(&buf[..n])
                    && kind == wire::Kind::Control
                    && matches!(control::decode(&body), Some(control::Msg::Pong { .. }))
                {
                    return true;
                }
            }
            Ok(Ok(_)) => continue,
            Ok(Err(_)) => continue,
            Err(_) if !retried => {
                retried = true;
                let _ = sock.send_to(&pkt, addr).await;
            }
            _ => break,
        }
    }
    false
}

pub(crate) struct ResolvedUdpStreamTarget {
    pub(crate) target: String,
    pub(crate) lan_direct: bool,
    pub(crate) transport: &'static str,
    pub(crate) path_snap: Option<PathSnapshot>,
    pub(crate) ch1_tunnel: Option<LocalCh1UdpTunnel>,
}

fn prefer_linux_gpu_decode() -> bool {
    if !cfg!(target_os = "linux") {
        return false;
    }
    !std::env::var("MORADESK_VIEWER_SW")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_native_viewer_command_with_decode_mode(
    exe: &FsPath,
    target: &str,
    chosen_bitrate_bps: u32,
    rec_parity: u8,
    window_title: &str,
    req: &OpenNativeRemoteRequest,
    is_phone: bool,
    multi_screen_count: u8,
    display_slot: Option<u8>,
    secondary: bool,
    gpu_decode: bool,
) -> Command {
    let chosen_fps = req
        .fps
        .filter(|fps| (15..=240).contains(fps))
        .unwrap_or(60);
    let mut cmd = Command::new(exe);
    cmd.arg("viewer")
        .arg(target)
        .arg(if gpu_decode { "--gpu-decode" } else { "--sw" })
        .arg("--fps")
        .arg(chosen_fps.to_string())
        .arg("--bitrate")
        .arg(chosen_bitrate_bps.to_string())
        .arg("--parity")
        .arg(rec_parity.to_string())
        .arg("--window-title")
        .arg(window_title);

    if let Some(slot) = display_slot {
        cmd.arg("--display").arg(format!("@{slot}"));
    }
    if !is_phone && req.auto_resolution.unwrap_or(false) {
        cmd.arg("--auto-resolution");
    }
    if !is_phone
        && let Some(vmode) = req.virtual_display_mode.as_deref()
        && matches!(vmode, "exclusive" | "extend")
    {
        cmd.arg("--virtual-display-mode").arg(vmode);
        if secondary {
            cmd.arg("--virtual-displays")
                .arg(multi_screen_count.to_string());
        } else if let Some(vc) = req.virtual_displays
            && (1..=4).contains(&vc)
        {
            cmd.arg("--virtual-displays").arg(vc.to_string());
        }
    }
    if secondary {
        cmd.arg("--audio-mode").arg("host");
    } else if let Some(amode) = req.audio_mode.as_deref()
        && matches!(amode, "viewer" | "host" | "both")
    {
        cmd.arg("--audio-mode").arg(amode);
    }
    if !secondary && req.fullscreen.unwrap_or(false) {
        cmd.arg("--fullscreen");
    }
    cmd
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_native_viewer_command(
    exe: &FsPath,
    target: &str,
    chosen_bitrate_bps: u32,
    rec_parity: u8,
    window_title: &str,
    req: &OpenNativeRemoteRequest,
    is_phone: bool,
    multi_screen_count: u8,
    display_slot: Option<u8>,
    secondary: bool,
) -> Command {
    build_native_viewer_command_with_decode_mode(
        exe,
        target,
        chosen_bitrate_bps,
        rec_parity,
        window_title,
        req,
        is_phone,
        multi_screen_count,
        display_slot,
        secondary,
        prefer_linux_gpu_decode(),
    )
}

/// Unified native MoraLink GPU viewer launcher used by BOTH `local_console` (node mode)
/// and `desktop_console` (controller-only mode). Guarantees identical fullscreen flags,
/// bitrate/FEC selection, multi-screen support, and previous-viewer preemption!
#[allow(clippy::too_many_arguments)]
pub(crate) async fn launch_native_moralink_viewer<F, Fut>(
    req: &OpenNativeRemoteRequest,
    title: &str,
    port: u16,
    is_phone: bool,
    dst_node_id: Option<NodeId>,
    active_viewers: &std::sync::Mutex<HashMap<String, u32>>,
    extra_viewers: Option<&std::sync::Mutex<HashMap<String, u32>>>,
    primary: ResolvedUdpStreamTarget,
    resolve_secondary: F,
) -> Response
where
    F: Fn(u16) -> Fut,
    Fut: Future<Output = Option<(String, Option<LocalCh1UdpTunnel>)>>,
{
    let ResolvedUdpStreamTarget {
        target,
        lan_direct,
        transport,
        path_snap,
        ch1_tunnel,
    } = primary;

    let path_kind = match (&path_snap, transport) {
        (Some(s), _) => Some(match s.kind {
            PeerPathKind::Direct => "direct",
            PeerPathKind::Relay => "relay",
        }),
        (None, "tun_direct" | "lan_direct") => Some("direct"),
        _ => None,
    };
    let rtt_ms = path_snap.as_ref().map(|s| s.rtt_ms);
    let (rec_bitrate_bps, rec_parity) = recommended_stream_params(
        lan_direct || transport == "tun_direct",
        path_snap.as_ref(),
        is_phone,
    );

    let exe = match find_native_viewer_executable(false).or_else(|| std::env::current_exe().ok()) {
        Some(p) => p,
        None => {
            if let Some(t) = ch1_tunnel {
                t.stop().await;
            }
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "未找到 moralink-console 原生窗口程序，请安装 moralink-console" })),
            )
                .into_response();
        }
    };

    let chosen_bitrate_bps = req
        .bitrate_mbps
        .filter(|mbps| (2..=80).contains(mbps))
        .map(|mbps| mbps * 1_000_000)
        .unwrap_or(rec_bitrate_bps);

    let multi_screen_count: u8 = if !is_phone
        && req.port.is_none()
        && req
            .virtual_display_mode
            .as_deref()
            .is_some_and(|m| matches!(m, "exclusive" | "extend"))
    {
        req.virtual_displays.unwrap_or(1).clamp(1, 4)
    } else {
        1
    };
    let primary_title = if multi_screen_count > 1 {
        format!("{title} · 屏 1/{multi_screen_count}")
    } else {
        title.to_string()
    };

    let mut use_gpu_decode = prefer_linux_gpu_decode();
    let primary_slot = if multi_screen_count > 1 { Some(1) } else { None };
    let cmd = build_native_viewer_command_with_decode_mode(
        &exe,
        &target,
        chosen_bitrate_bps,
        rec_parity,
        &primary_title,
        req,
        is_phone,
        multi_screen_count,
        primary_slot,
        false,
        use_gpu_decode,
    );

    let req_aid = req.asset_id.as_deref();
    let req_vip = req.virtual_ip.as_deref();

    // Replace any previously opened local native viewer for this target so two viewer
    // windows never fight in a preemption loop on the remote host.
    let primary_keys = viewer_keys_for_port(req_aid, dst_node_id, req_vip, Some(&target), port);
    let mut keys_to_kill = primary_keys.clone();
    if multi_screen_count > 1 {
        for slot in 2u8..=4u8 {
            let sp = port.saturating_add(u16::from(slot - 1));
            keys_to_kill.extend(viewer_keys_for_port(req_aid, dst_node_id, req_vip, None, sp));
        }
    }
    let mut replaced = terminate_previous_viewers(active_viewers, &keys_to_kill);
    if let Some(extra) = extra_viewers {
        replaced |= terminate_previous_viewers(extra, &keys_to_kill);
    }
    if replaced {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    let spawn_res = match spawn_and_verify_gui_child_with_exit(cmd, "MoraLink 原生窗口").await {
        Ok(res) => Ok(res),
        Err(err) if use_gpu_decode => {
            warn!(
                %target,
                %err,
                "Linux DMA-BUF --gpu-decode viewer failed startup; retrying with --sw"
            );
            use_gpu_decode = false;
            let sw_cmd = build_native_viewer_command_with_decode_mode(
                &exe,
                &target,
                chosen_bitrate_bps,
                rec_parity,
                &primary_title,
                req,
                is_phone,
                multi_screen_count,
                primary_slot,
                false,
                false,
            );
            spawn_and_verify_gui_child_with_exit(sw_cmd, "MoraLink 原生窗口").await
        }
        Err(err) => Err(err),
    };

    match spawn_res {
        Ok((pid, exit_rx)) => {
            if let Some(t) = ch1_tunnel {
                let _ = t.detach();
            }
            record_active_viewer(active_viewers, &primary_keys, pid);
            tokio::spawn(async move {
                let _ = exit_rx.await;
                mark_viewer_pid_exited(pid);
            });

            let mut secondary_pids: Vec<u32> = Vec::new();
            if multi_screen_count > 1 {
                for slot in 2u8..=multi_screen_count {
                    let Some(sec_port) = port.checked_add(u16::from(slot - 1)) else {
                        break;
                    };
                    let Some((sec_addr, sec_tunnel)) = resolve_secondary(sec_port).await else {
                        warn!(sec_port, slot, "secondary native screen tunnel unavailable");
                        continue;
                    };
                    let sec_title = format!("{title} · 屏 {slot}/{multi_screen_count}");
                    let sec_cmd = build_native_viewer_command_with_decode_mode(
                        &exe,
                        &sec_addr,
                        chosen_bitrate_bps,
                        rec_parity,
                        &sec_title,
                        req,
                        false,
                        multi_screen_count,
                        Some(slot),
                        true,
                        use_gpu_decode,
                    );
                    match spawn_and_verify_gui_child_with_exit(sec_cmd, "MoraLink 原生副屏窗口")
                        .await
                    {
                        Ok((spid, sec_exit_rx)) => {
                            if let Some(t) = sec_tunnel {
                                let _ = t.detach();
                            }
                            let skeys = viewer_keys_for_port(
                                req_aid,
                                dst_node_id,
                                req_vip,
                                Some(&sec_addr),
                                sec_port,
                            );
                            record_active_viewer(active_viewers, &skeys, spid);
                            tokio::spawn(async move {
                                let _ = sec_exit_rx.await;
                                mark_viewer_pid_exited(spid);
                            });
                            secondary_pids.push(spid);
                        }
                        Err(e) => {
                            if let Some(t) = sec_tunnel {
                                t.stop().await;
                            }
                            warn!(sec_port, slot, "secondary native viewer failed: {e}");
                        }
                    }
                }
            }

            info!(
                %target,
                pid,
                ?secondary_pids,
                transport,
                ?path_kind,
                ?rtt_ms,
                viewer = %exe.display(),
                "launched built-in MoraLink native viewer"
            );
            Json(json!({
                "ok": true,
                "mode": "moralink",
                "viewer": "astmora-node",
                "target": target,
                "transport": transport,
                "path_kind": path_kind,
                "rtt_ms": rtt_ms,
                "lan_direct": lan_direct,
                "bitrate_bps": chosen_bitrate_bps,
                "parity": rec_parity,
                "pid": pid,
                "secondary_pids": secondary_pids,
            }))
            .into_response()
        }
        Err(msg) => {
            if let Some(t) = ch1_tunnel {
                t.stop().await;
            }
            warn!(%target, %msg, "built-in MoraLink native viewer failed to start");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response()
        }
    }
}

// ── Unified RDP Launcher & Ephemeral TCP Tunnel Lifecycle ─────────────────────

/// Locates a native GPU viewer binary (`moralink-console` / `moralink-console.exe`, or the current
/// binary when `builtin_viewer_supported` is true).
pub fn find_native_viewer_executable(builtin_viewer_supported: bool) -> Option<PathBuf> {
    let console_name = if cfg!(windows) {
        "moralink-console.exe"
    } else {
        "moralink-console"
    };
    if let Ok(cur) = std::env::current_exe() {
        let cur_clean = cur
            .to_str()
            .and_then(|s| s.strip_suffix(" (deleted)"))
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .unwrap_or(cur);
        let cur_is_console = cur_clean
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("moralink-console"));
        if cur_is_console && cur_clean.is_file() {
            return Some(cur_clean);
        }
        if let Some(dir) = cur_clean.parent() {
            let sibling = dir.join(console_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
        if builtin_viewer_supported && cur_clean.is_file() {
            return Some(cur_clean);
        }
    }
    #[cfg(not(windows))]
    if let Ok(home) = std::env::var("HOME") {
        let local_bin = PathBuf::from(home).join(".local/bin").join(console_name);
        if local_bin.is_file() {
            return Some(local_bin);
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let cand = dir.join(console_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn detect_native_viewers(builtin_viewer_supported: bool) -> Vec<String> {
    let mut out = Vec::new();
    if find_native_viewer_executable(builtin_viewer_supported).is_some() {
        out.push("moralink".to_string());
    }
    if find_rdp_viewer().is_some() {
        out.push("rdp".to_string());
    }
    out
}

pub(crate) fn find_rdp_viewer() -> Option<(PathBuf, &'static str)> {
    #[cfg(target_os = "windows")]
    {
        if let Some(p) = find_executable("mstsc.exe") {
            return Some((p, "mstsc"));
        }
        let sys = PathBuf::from(r"C:\Windows\System32\mstsc.exe");
        if sys.is_file() {
            return Some((sys, "mstsc"));
        }
        None
    }
    #[cfg(not(target_os = "windows"))]
    {
        for (bin, kind) in [
            ("xfreerdp3", "xfreerdp"),
            ("xfreerdp", "xfreerdp"),
            ("wlfreerdp", "xfreerdp"),
            ("remmina", "remmina"),
        ] {
            if let Some(p) = find_executable(bin) {
                return Some((p, kind));
            }
        }
        None
    }
}

fn find_executable(name: &str) -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    #[cfg(unix)]
    for fallback in ["/usr/local/bin", "/usr/bin"] {
        let cand = PathBuf::from(fallback).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Returns the loopback bind address for ephemeral local RDP tunnels.
/// Windows `mstsc.exe` explicitly blocks connecting to `127.0.0.1:<port>` ("another console
/// session is in progress"), whereas `127.0.0.2:<port>` is a valid loopback address accepted
/// natively by `mstsc.exe` with zero TUN/VPN required.
pub(crate) fn rdp_loopback_bind_addr() -> SocketAddr {
    #[cfg(target_os = "windows")]
    {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)), 0)
    }
    #[cfg(not(target_os = "windows"))]
    {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
    }
}

fn sanitize_rdp_field(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_control()).collect()
}

pub(crate) fn write_temp_rdp_file(
    target: &str,
    username: Option<&str>,
    domain: Option<&str>,
    fullscreen: bool,
    seeded_password: bool,
) -> std::io::Result<PathBuf> {
    let clean_target = sanitize_rdp_field(target.trim());
    if clean_target.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty RDP target",
        ));
    }
    let mut lines = vec![
        format!("full address:s:{clean_target}"),
        format!(
            "prompt for credentials:i:{}",
            if seeded_password { 0 } else { 1 }
        ),
        "administrative session:i:0".to_string(),
        format!("screen mode id:i:{}", if fullscreen { 2 } else { 1 }),
        "desktopwidth:i:1440".to_string(),
        "desktopheight:i:900".to_string(),
        "dynamic resolution:i:1".to_string(),
        "smart sizing:i:1".to_string(),
        "audiomode:i:0".to_string(),
        "redirectclipboard:i:1".to_string(),
        "authentication level:i:2".to_string(),
        "negotiate security layer:i:1".to_string(),
        "enablecredsspsupport:i:1".to_string(),
    ];
    if let Some(user) = username {
        let clean_user = sanitize_rdp_field(user.trim());
        if !clean_user.is_empty() {
            let clean_dom = domain
                .map(|d| sanitize_rdp_field(d.trim()))
                .filter(|d| !d.is_empty());
            let full_user = match clean_dom {
                Some(dom) if !clean_user.contains('\\') && !clean_user.contains('@') => {
                    format!("{dom}\\{clean_user}")
                }
                _ => clean_user,
            };
            lines.push(format!("username:s:{full_user}"));
        }
    }
    let path = std::env::temp_dir().join(format!(
        "moralink-rdp-{}.rdp",
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::write(&path, format!("{}\r\n", lines.join("\r\n")))?;
    Ok(path)
}

/// On Windows, seeds a short-lived `TERMSRV/<host>` entry via `cmdkey.exe` when a saved RDP
/// password is available so `mstsc.exe` authenticates automatically without prompting, then
/// removes the entry after 45s.
pub(crate) fn seed_windows_rdp_cmdkey(
    target: &str,
    username: Option<&str>,
    domain: Option<&str>,
    password: Option<&str>,
) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let (Some(user), Some(pass)) = (
            username.map(str::trim).filter(|s| !s.is_empty()),
            password.filter(|s| !s.is_empty()),
        ) else {
            return false;
        };
        let host = target
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(target)
            .trim_matches(['[', ']']);
        if host.is_empty() {
            return false;
        }
        let full_user = match domain.map(str::trim).filter(|s| !s.is_empty()) {
            Some(dom) if !user.contains('\\') && !user.contains('@') => format!("{dom}\\{user}"),
            _ => user.to_string(),
        };
        let term_target = format!("TERMSRV/{host}");
        let ok = Command::new("cmdkey.exe")
            .args([
                &format!("/generic:{term_target}"),
                &format!("/user:{full_user}"),
                &format!("/pass:{pass}"),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            let cleanup_target = term_target;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(45)).await;
                let _ = Command::new("cmdkey.exe")
                    .arg(format!("/delete:{cleanup_target}"))
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            });
        }
        ok
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target, username, domain, password);
        false
    }
}

/// Resolves RDP username/password/domain from request fields and optional vault `credential_id`.
/// When `credential_id` is present, fetches secrets directly server-to-node so plaintext passwords
/// are never returned to the browser.
pub(crate) async fn resolve_rdp_credential_fields(
    http_client: &reqwest::Client,
    server_url: &str,
    req: &OpenNativeRemoteRequest,
    fallback_access_key: Option<&str>,
) -> Result<(Option<String>, Option<String>, Option<String>), Response> {
    let mut resolved_user = req
        .username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut resolved_pass = req
        .password
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut resolved_domain = req
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    if let Some(cid) = req
        .credential_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Some(ctl_key) = req
            .control_access_key
            .as_deref()
            .or(fallback_access_key)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": "解析已保存的 RDP 账号凭据需要登录会话密钥"
                })),
            )
                .into_response());
        };
        let url = format!(
            "{}/api/v1/ops/credentials/{}/resolve-rdp",
            server_url.trim_end_matches('/'),
            url_encode_simple(cid)
        );
        // Always send `Connection: close` + explicit `Content-Length: 0` so an idle NAT-dropped
        // HTTP/1.1 keep-alive socket never fails a non-idempotent POST, and fall back once to a
        // fresh `.no_proxy()` direct client in case a Windows system proxy intercepts the LAN/WAN IP.
        let mut req_res = http_client
            .post(&url)
            .bearer_auth(ctl_key)
            .header(header::CONNECTION, "close")
            .header(header::CONTENT_LENGTH, "0")
            .timeout(Duration::from_secs(15))
            .send()
            .await;
        if let Err(ref first_err) = req_res {
            warn!(%url, err = %format_reqwest_error(first_err), "resolve-rdp primary request failed; retrying direct without proxy");
            if let Ok(direct_client) = reqwest::Client::builder()
                .no_proxy()
                .connect_timeout(Duration::from_secs(12))
                .timeout(Duration::from_secs(15))
                .build()
            {
                req_res = direct_client
                    .post(&url)
                    .bearer_auth(ctl_key)
                    .header(header::CONNECTION, "close")
                    .header(header::CONTENT_LENGTH, "0")
                    .send()
                    .await;
            }
        }
        match req_res {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(val) = resp.json::<Value>().await {
                    if resolved_user.is_none()
                        && let Some(u) = val
                            .get("username")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        resolved_user = Some(u.to_owned());
                    }
                    if resolved_pass.is_none()
                        && let Some(p) = val
                            .get("password")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                    {
                        resolved_pass = Some(p.to_owned());
                    }
                    if resolved_domain.is_none()
                        && let Some(d) = val
                            .get("domain")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        resolved_domain = Some(d.to_owned());
                    }
                }
            }
            Ok(resp) => {
                let status = resp.status();
                let msg = resp.text().await.unwrap_or_default();
                return Err((
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "error": format!("解析 RDP 账号凭据失败 ({status}): {msg}")
                    })),
                )
                    .into_response());
            }
            Err(err) => {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "ok": false,
                        "error": format!(
                            "联系控制面解析 RDP 账号凭据失败: {}",
                            format_reqwest_error(&err)
                        )
                    })),
                )
                    .into_response());
            }
        }
    }

    Ok((resolved_user, resolved_pass, resolved_domain))
}

/// Handle to a loopback ephemeral TCP tunnel (e.g., PeerLink Ch2 RDP forwarder).
///
/// Tracks active TCP connections with an `AtomicUsize`:
/// - NEVER drops an active RDP session regardless of how long passes with no new `accept()`.
/// - NEVER leaks a tunnel for 12 hours after RDP disconnects: closes cleanly as soon as
///   `active == 0` AND either the spawned RDP GUI child has exited OR `idle_timeout` elapses.
pub(crate) struct EphemeralTcpTunnel {
    local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    child_exited_tx: Option<oneshot::Sender<()>>,
    #[cfg(test)]
    active_conns: Arc<AtomicUsize>,
}

impl EphemeralTcpTunnel {
    pub(crate) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    #[cfg(test)]
    pub(crate) fn active_connections(&self) -> usize {
        self.active_conns.load(Ordering::Acquire)
    }

    /// Immediately shuts down the tunnel listener and closes the underlying PeerLink.
    pub(crate) fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }

    /// Notifies the tunnel that the spawned native RDP GUI client has exited.
    /// If `active_conns == 0`, closes immediately; otherwise waits for active TCP connections
    /// to finish and closes as soon as `active_conns` reaches 0.
    pub(crate) fn notify_child_exited(mut self) {
        if let Some(tx) = self.child_exited_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub(crate) async fn spawn_ephemeral_tcp_tunnel(
    link: Arc<PeerLink>,
    remote_port: u16,
) -> Result<EphemeralTcpTunnel, String> {
    let listener = match TcpListener::bind(rdp_loopback_bind_addr()).await {
        Ok(l) => l,
        Err(_) => TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| e.to_string())?,
    };
    let link_open = link.clone();
    let link_close = link;
    spawn_ephemeral_tcp_tunnel_core(
        listener,
        DEFAULT_EPHEMERAL_TCP_IDLE_TIMEOUT,
        DEFAULT_EPHEMERAL_TCP_POLL_INTERVAL,
        move || {
            let l = link_open.clone();
            async move {
                let hdr = StreamHeader {
                    stream: StreamKind::PortForward {
                        host: "127.0.0.1".into(),
                        proto: PortProtocol::Tcp,
                        port: remote_port,
                    },
                };
                l.open_stream(hdr).await.ok()
            }
        },
        move || async move {
            link_close.close().await;
        },
    )
}

fn spawn_ephemeral_tcp_tunnel_core<S, FOpen, FutOpen, FClose, FutClose>(
    listener: TcpListener,
    idle_timeout: Duration,
    poll_interval: Duration,
    open_upstream: FOpen,
    on_close: FClose,
) -> Result<EphemeralTcpTunnel, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    FOpen: Fn() -> FutOpen + Send + Sync + 'static,
    FutOpen: Future<Output = Option<S>> + Send + 'static,
    FClose: FnOnce() -> FutClose + Send + 'static,
    FutClose: Future<Output = ()> + Send + 'static,
{
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
    let active_conns = Arc::new(AtomicUsize::new(0));
    let conn_closed_notify = Arc::new(Notify::new());
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let (child_exited_tx, mut child_exited_rx) = oneshot::channel::<()>();

    let active_loop = active_conns.clone();
    let open_upstream = Arc::new(open_upstream);

    tokio::spawn(async move {
        let mut last_idle_since = Instant::now();
        let mut child_exited = false;
        let mut child_exit_pending = true;
        let mut shutdown_pending = true;
        let mut tick = tokio::time::interval(poll_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;

        loop {
            tokio::select! {
                res = &mut shutdown_rx, if shutdown_pending => {
                    shutdown_pending = false;
                    if res.is_ok() {
                        break;
                    }
                }
                res = &mut child_exited_rx, if child_exit_pending => {
                    child_exit_pending = false;
                    if res.is_ok() {
                        child_exited = true;
                        if active_loop.load(Ordering::Acquire) == 0 {
                            break;
                        }
                    }
                }
                _ = conn_closed_notify.notified() => {
                    last_idle_since = Instant::now();
                    if child_exited && active_loop.load(Ordering::Acquire) == 0 {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((mut tcp, _)) => {
                            let _ = tcp.set_nodelay(true);
                            let open_c = open_upstream.clone();
                            let active_c = active_loop.clone();
                            let notify_c = conn_closed_notify.clone();
                            active_c.fetch_add(1, Ordering::AcqRel);
                            tokio::spawn(async move {
                                if let Some(mut upstream) = (open_c)().await {
                                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut upstream).await;
                                }
                                active_c.fetch_sub(1, Ordering::AcqRel);
                                notify_c.notify_one();
                            });
                            last_idle_since = Instant::now();
                        }
                        Err(_) => break,
                    }
                }
                _ = tick.tick() => {
                    if active_loop.load(Ordering::Acquire) > 0 {
                        last_idle_since = Instant::now();
                    } else if child_exited || last_idle_since.elapsed() >= idle_timeout {
                        break;
                    }
                }
            }
        }

        drop(listener);
        on_close().await;
    });

    Ok(EphemeralTcpTunnel {
        local_addr,
        shutdown_tx: Some(shutdown_tx),
        child_exited_tx: Some(child_exited_tx),
        #[cfg(test)]
        active_conns,
    })
}

// ── Shared Port-Forward CRUD Response Helpers ─────────────────────────────────

pub(crate) async fn forwards_list_response(mgr: &PortForwardManager) -> Response {
    let forwards = mgr.list().await;
    Json(json!({ "ok": true, "forwards": forwards })).into_response()
}

pub(crate) async fn forwards_create_response(
    mgr: &PortForwardManager,
    req: CreatePortForwardRequest,
) -> Response {
    match mgr.create(req).await {
        Ok(forward) => Json(json!({ "ok": true, "forward": forward })).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

pub(crate) async fn forwards_toggle_response(
    mgr: &PortForwardManager,
    id: &str,
    body: Option<Json<TogglePortForwardRequest>>,
) -> Response {
    let enabled = body.and_then(|b| b.0.enabled);
    match mgr.toggle(id, enabled).await {
        Ok(forward) => Json(json!({ "ok": true, "forward": forward })).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

pub(crate) async fn forwards_delete_response(mgr: &PortForwardManager, id: String) -> Response {
    match mgr.remove(&id).await {
        Ok(()) => Json(json!({ "ok": true, "id": id })).into_response(),
        Err(error) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": error })),
        )
            .into_response(),
    }
}

pub(crate) struct RdpLaunchPlan {
    pub(crate) rdp_bin: PathBuf,
    pub(crate) rdp_kind: &'static str,
    pub(crate) user: Option<String>,
    pub(crate) pass: Option<String>,
    pub(crate) domain: Option<String>,
    pub(crate) fullscreen: bool,
}

/// Validates local RDP viewer availability, resolves optional vault credentials, and validates
/// FreeRDP username requirements BEFORE spending time dialing a PeerLink tunnel.
pub(crate) async fn prepare_rdp_launch(
    http_client: &reqwest::Client,
    server_url: &str,
    req: &OpenNativeRemoteRequest,
    fallback_access_key: Option<&str>,
) -> Result<RdpLaunchPlan, Response> {
    let Some((rdp_bin, rdp_kind)) = find_rdp_viewer() else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "rdp_viewer_missing",
                "error": "本机未检测到原生 RDP 客户端（xfreerdp3 / xfreerdp / wlfreerdp / mstsc）"
            })),
        )
            .into_response());
    };

    let (user, pass, domain) =
        resolve_rdp_credential_fields(http_client, server_url, req, fallback_access_key).await?;

    if !matches!(rdp_kind, "mstsc" | "remmina")
        && user
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "need_credentials",
                "error": "FreeRDP 原生客户端需要 Windows 登录用户名（请在弹窗中填写用户名或选择已保存的凭据）"
            })),
        )
            .into_response());
    }

    Ok(RdpLaunchPlan {
        rdp_bin,
        rdp_kind,
        user,
        pass,
        domain,
        fullscreen: req.fullscreen.unwrap_or(false),
    })
}

/// Launches the native RDP client against `target`, wiring unified temp `.rdp` file cleanup
/// and `EphemeralTcpTunnel` lifecycle notifications for BOTH node and controller-only modes.
pub(crate) async fn execute_rdp_launch(
    plan: RdpLaunchPlan,
    target: String,
    title: &str,
    tunnel: Option<EphemeralTcpTunnel>,
) -> Response {
    let rdp_user = plan.user.as_deref();
    let rdp_pass = plan.pass.as_deref();
    let rdp_domain = plan.domain.as_deref();
    let fullscreen = plan.fullscreen;
    let tun_less_tunnel = tunnel.is_some();

    let mut temp_rdp_cleanup: Option<PathBuf> = None;
    let mut cmd = Command::new(&plan.rdp_bin);
    match plan.rdp_kind {
        "mstsc" => {
            let seeded = seed_windows_rdp_cmdkey(&target, rdp_user, rdp_domain, rdp_pass);
            if let Ok(rdp_file) =
                write_temp_rdp_file(&target, rdp_user, rdp_domain, fullscreen, seeded)
            {
                cmd.arg(&rdp_file);
                temp_rdp_cleanup = Some(rdp_file);
            } else {
                cmd.arg(format!("/v:{target}"));
                if fullscreen {
                    cmd.arg("/f");
                }
            }
        }
        "remmina" => {
            cmd.arg("-c").arg(format!("rdp://{target}"));
        }
        _ => {
            cmd.arg(format!("/v:{target}"))
                .arg(format!("/u:{}", rdp_user.unwrap_or_default()));
            if let Some(pass) = rdp_pass.filter(|s| !s.is_empty()) {
                cmd.arg(format!("/p:{pass}"));
            }
            if let Some(dom) = rdp_domain.filter(|s| !s.is_empty()) {
                cmd.arg(format!("/d:{dom}"));
            }
            cmd.arg("/dynamic-resolution")
                .arg("/cert:ignore")
                .arg("+clipboard");
            #[cfg(target_os = "linux")]
            cmd.arg("/sound:sys:pulse");
            cmd.arg(format!("/t:{title}"));
            if fullscreen {
                cmd.arg("/f");
            }
        }
    }

    match spawn_and_verify_gui_child_with_exit(cmd, "原生 RDP").await {
        Ok((pid, exit_rx)) => {
            // Reclaim temp `.rdp` file and notify the ephemeral TCP tunnel immediately when the
            // native RDP client exits (the tunnel also enforces `active == 0 && idle_timeout`
            // independently so it never drops an active session and never leaks for 12h).
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(12 * 3600), exit_rx).await;
                if let Some(t) = tunnel {
                    t.notify_child_exited();
                }
                if let Some(path) = temp_rdp_cleanup {
                    let _ = std::fs::remove_file(path);
                }
            });
            info!(
                %target,
                pid,
                tun_less_tunnel,
                viewer = %plan.rdp_bin.display(),
                "launched native RDP viewer"
            );
            Json(json!({
                "ok": true,
                "mode": "rdp",
                "viewer": plan.rdp_bin.to_string_lossy(),
                "target": target,
                "tun_less_tunnel": tun_less_tunnel,
                "pid": pid,
            }))
            .into_response()
        }
        Err(msg) => {
            if let Some(t) = tunnel {
                t.stop();
            }
            if let Some(path) = temp_rdp_cleanup {
                let _ = std::fs::remove_file(path);
            }
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response()
        }
    }
}

// ── Shared Control-Plane HTTP & WebSocket Reverse Proxy ───────────────────────

fn copy_proxied_response_headers(
    upstream: &reqwest::header::HeaderMap,
    mut rb: axum::http::response::Builder,
    status: StatusCode,
    include_content_length: bool,
) -> axum::http::response::Builder {
    let mut has_content_type = false;
    for name in [
        header::CONTENT_TYPE,
        header::CONTENT_ENCODING,
        header::ETAG,
        header::CACHE_CONTROL,
        header::CONTENT_DISPOSITION,
        header::LAST_MODIFIED,
        header::VARY,
        header::ACCEPT_RANGES,
        header::CONTENT_RANGE,
    ] {
        if let Some(val) = upstream.get(&name)
            && let Ok(hv) = HeaderValue::from_bytes(val.as_bytes())
        {
            if name == header::CONTENT_TYPE {
                has_content_type = true;
            }
            rb = rb.header(name, hv);
        }
    }
    if include_content_length
        && let Some(val) = upstream.get(header::CONTENT_LENGTH)
        && let Ok(hv) = HeaderValue::from_bytes(val.as_bytes())
    {
        rb = rb.header(header::CONTENT_LENGTH, hv);
    }
    if !has_content_type
        && status != StatusCode::NO_CONTENT
        && status != StatusCode::NOT_MODIFIED
    {
        rb = rb.header(header::CONTENT_TYPE, "application/json");
    }
    rb
}

fn stream_reqwest_response(resp: reqwest::Response) -> Response {
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let rb = copy_proxied_response_headers(
        resp.headers(),
        Response::builder().status(status),
        status,
        true,
    );
    let stream = futures_util::stream::unfold(resp, |mut r| async move {
        match r.chunk().await {
            Ok(Some(chunk)) => Some((Ok::<axum::body::Bytes, std::io::Error>(chunk), r)),
            Ok(None) => None,
            Err(e) => Some((Err(std::io::Error::other(e)), r)),
        }
    });
    rb.body(Body::from_stream(stream))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// Proxies `/api/v1/*` requests to `astmora-server` without desktop ADB boost hooks.
pub async fn proxy_control_plane_api_simple(
    http_client: &reqwest::Client,
    server_url: &str,
    path: &str,
    req: Request,
) -> Response {
    proxy_control_plane_api_core(http_client, server_url, path, req, None, |_| async {
        AndroidBoostReport {
            adb_found: false,
            serial: None,
            already_running: false,
            boosted: false,
            cached: false,
            detail: String::new(),
        }
    })
    .await
}

/// Proxies `/api/v1/*` requests to `astmora-server` with streaming GET responses, clean header
/// preservation, and automatic Android ShellHostMain ADB boost & single retry on `android.*` invokes.
pub(crate) async fn proxy_control_plane_api_with_boost<F, Fut>(
    http_client: &reqwest::Client,
    server_url: &str,
    path: &str,
    req: Request,
    boost_android: F,
) -> Response
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = AndroidBoostReport>,
{
    proxy_control_plane_api_core(http_client, server_url, path, req, None, boost_android).await
}

/// Core control-plane reverse proxy supporting optional server-side Bearer injection (without ever
/// leaking plaintext `access_key` back into client responses) and zero-buffering streaming for
/// GET downloads and non-`android.*` responses.
pub(crate) async fn proxy_control_plane_api_core<F, Fut>(
    http_client: &reqwest::Client,
    server_url: &str,
    path: &str,
    req: Request,
    fallback_bearer: Option<&str>,
    boost_android: F,
) -> Response
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = AndroidBoostReport>,
{
    if let Err(reason) = validate_proxy_subpath(path) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }
    if let Some(raw_subpath) = req.uri().path().strip_prefix("/api/v1/")
        && let Err(reason) = validate_proxy_subpath(raw_subpath)
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": reason })),
        )
            .into_response();
    }
    let method = req.method().clone();
    let query = req
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let base = server_url.trim_end_matches('/');
    let upstream_url = format!("{base}/api/v1/{path}{query}");

    let auth_str = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            fallback_bearer
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|tok| format!("Bearer {tok}"))
        });
    let ct_str = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let if_none_match = req
        .headers()
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let range_hdr = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let moralink_client_hdr = req
        .headers()
        .get("x-moralink-client")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let moralink_ai_hdr = req
        .headers()
        .get("x-moralink-ai")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let content_length_hdr = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let is_streaming_upload = (path.contains("ops/ssh/") && path.ends_with("/sftp/upload"))
        || (path.contains("ops/s3/")
            && path.ends_with("/object")
            && matches!(method, axum::http::Method::POST | axum::http::Method::PUT));
    let is_streaming_download = (path.contains("ops/ssh/")
        && (path.ends_with("/sftp/download") || path.ends_with("/sftp/archive")))
        || (path.contains("ops/s3/")
            && path.ends_with("/object")
            && method == axum::http::Method::GET);

    let streaming_proxy_client = |target_url: &str| -> &'static reqwest::Client {
        static DIRECT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        static DEFAULT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
        let lower = target_url.to_ascii_lowercase();
        let is_loopback = lower.starts_with("http://127.0.0.1")
            || lower.starts_with("http://localhost")
            || lower.starts_with("http://[::1]")
            || lower.starts_with("https://127.0.0.1")
            || lower.starts_with("https://localhost")
            || lower.starts_with("https://[::1]");
        let build = |no_proxy: bool| {
            let mut b = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .pool_idle_timeout(Duration::from_secs(30))
                .tcp_keepalive(Duration::from_secs(15));
            if no_proxy {
                b = b.no_proxy();
            }
            b.build().unwrap_or_else(|_| reqwest::Client::new())
        };
        if is_loopback {
            DIRECT.get_or_init(|| build(true))
        } else {
            DEFAULT.get_or_init(|| build(false))
        }
    };

    if is_streaming_upload {
        let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
            .unwrap_or(reqwest::Method::POST);
        let mut b = streaming_proxy_client(&upstream_url).request(req_method, &upstream_url);
        if let Some(ref s) = auth_str {
            b = b.header(header::AUTHORIZATION, s.as_str());
        }
        if let Some(ref s) = ct_str {
            b = b.header(header::CONTENT_TYPE, s.as_str());
        }
        if let Some(ref s) = content_length_hdr {
            b = b.header(header::CONTENT_LENGTH, s.as_str());
        }
        if let Some(ref s) = moralink_client_hdr {
            b = b.header("x-moralink-client", s.as_str());
        }
        if let Some(ref s) = moralink_ai_hdr {
            b = b.header("x-moralink-ai", s.as_str());
        }
        if content_length_hdr.as_deref() != Some("0") {
            b = b.body(reqwest::Body::wrap_stream(req.into_body().into_data_stream()));
        }
        return match b.send().await {
            Ok(resp) => stream_reqwest_response(resp),
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "error": format!(
                        "无法连接控制面服务端 {server_url}: {}",
                        format_reqwest_error(&e)
                    )
                })),
            )
                .into_response(),
        };
    }

    // Avoid unnecessary 64 MiB request-body buffering on bodyless GET / HEAD downloads.
    let body_bytes = if matches!(method, axum::http::Method::GET | axum::http::Method::HEAD) {
        axum::body::Bytes::new()
    } else {
        match axum::body::to_bytes(req.into_body(), 64 * 1024 * 1024).await {
            Ok(b) => b,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": format!("request body error: {e}") })),
                )
                    .into_response();
            }
        }
    };

    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let build_req = |client: &reqwest::Client, force_close: bool| {
        let mut b = client.request(req_method.clone(), &upstream_url);
        if let Some(ref s) = auth_str {
            b = b.header(header::AUTHORIZATION, s.as_str());
        }
        if let Some(ref s) = ct_str {
            b = b.header(header::CONTENT_TYPE, s.as_str());
        }
        if let Some(ref s) = if_none_match {
            b = b.header(header::IF_NONE_MATCH, s.as_str());
        }
        if let Some(ref s) = range_hdr {
            b = b.header(header::RANGE, s.as_str());
        }
        if let Some(ref s) = moralink_client_hdr {
            b = b.header("x-moralink-client", s.as_str());
        }
        if let Some(ref s) = moralink_ai_hdr {
            b = b.header("x-moralink-ai", s.as_str());
        }
        if force_close {
            b = b.header(header::CONNECTION, "close");
        }
        if !body_bytes.is_empty() {
            b = b.body(body_bytes.clone());
        }
        b
    };

    let android_invoke_asset = if req_method == reqwest::Method::POST {
        extract_android_invoke_asset_id(path, &body_bytes)
    } else {
        None
    };

    let active_client = if is_streaming_download {
        streaming_proxy_client(&upstream_url)
    } else {
        http_client
    };
    let mut send_res = build_req(active_client, false).send().await;
    if send_res.is_err() && matches!(req_method, reqwest::Method::GET | reqwest::Method::HEAD) {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(10));
        if !is_streaming_download {
            builder = builder.timeout(Duration::from_secs(30));
        }
        if let Ok(direct_client) = builder.build() {
            send_res = build_req(&direct_client, true).send().await;
        }
    }

    match send_res {
        Ok(resp) => {
            // Only buffer the response body when inspecting `android.*` invoke results for
            // automatic ADB shell-host recovery; stream everything else (especially GET downloads).
            if let Some(asset_id) = android_invoke_asset {
                let mut status =
                    StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                let mut resp_headers = resp.headers().clone();
                match resp.bytes().await {
                    Ok(mut bytes) => {
                        if response_needs_android_shell_boost(&bytes) {
                            let report = boost_android(asset_id).await;
                            if report.is_ready()
                                && let Ok(retry_resp) = build_req(http_client, false).send().await
                            {
                                let retry_status =
                                    StatusCode::from_u16(retry_resp.status().as_u16())
                                        .unwrap_or(StatusCode::BAD_GATEWAY);
                                let retry_headers = retry_resp.headers().clone();
                                if let Ok(retry_bytes) = retry_resp.bytes().await {
                                    status = retry_status;
                                    resp_headers = retry_headers;
                                    bytes = retry_bytes;
                                }
                            }
                        }
                        let rb = copy_proxied_response_headers(
                            &resp_headers,
                            Response::builder().status(status),
                            status,
                            false,
                        );
                        rb.body(Body::from(bytes))
                            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
                    }
                    Err(e) => (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({
                            "ok": false,
                            "error": format!("upstream read failed: {}", format_reqwest_error(&e))
                        })),
                    )
                        .into_response(),
                }
            } else {
                stream_reqwest_response(resp)
            }
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "ok": false,
                "error": format!(
                    "无法连接控制面服务端 {server_url}: {}",
                    format_reqwest_error(&e)
                )
            })),
        )
            .into_response(),
    }
}

/// Public wrapper over [`local_ws_ops_proxy_to`] for downstream crates such as `mobile-bridge`.
pub fn proxy_ws_ops_to(
    server_url: String,
    path: String,
    query: HashMap<String, String>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    local_ws_ops_proxy_to(server_url, path, query, ws)
}

/// Public wrapper over [`local_ws_asset_acp_proxy_to`] for downstream crates such as `mobile-bridge`.
pub fn proxy_ws_asset_acp_to(
    server_url: String,
    asset_id: String,
    query: HashMap<String, String>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    local_ws_asset_acp_proxy_to(server_url, asset_id, query, ws)
}

/// Transparently proxies `/ws/v1/ops/*` WebSocket sessions (e.g. interactive SSH PTY) to `astmora-server`.
pub(crate) fn local_ws_ops_proxy_to(
    server_url: String,
    path: String,
    query: HashMap<String, String>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    if let Err(reason) = validate_proxy_subpath(&path) {
        return (StatusCode::BAD_REQUEST, reason).into_response();
    }
    local_ws_control_plane_proxy_to(
        server_url,
        format!("/ws/v1/ops/{path}"),
        query,
        ws,
        "SSH WebSocket 通道",
    )
}

/// Transparently proxies `/ws/v1/assets/{asset_id}/acp` WebSocket sessions to `astmora-server`.
pub(crate) fn local_ws_asset_acp_proxy_to(
    server_url: String,
    asset_id: String,
    query: HashMap<String, String>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
) -> Response {
    local_ws_control_plane_proxy_to(
        server_url,
        format!("/ws/v1/assets/{}/acp", url_encode_simple(&asset_id)),
        query,
        ws,
        "远端 ACP WebSocket 通道",
    )
}

fn local_ws_control_plane_proxy_to(
    server_url: String,
    upstream_path: String,
    query: HashMap<String, String>,
    ws: Result<WebSocketUpgrade, axum::extract::ws::rejection::WebSocketUpgradeRejection>,
    channel_label: &'static str,
) -> Response {
    let ws = match ws {
        Ok(w) => w,
        Err(e) => return e.into_response(),
    };
    let ws_base = http_url_to_ws_base(&server_url);
    let qs = if query.is_empty() {
        String::new()
    } else {
        let parts: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode_simple(k), url_encode_simple(v)))
            .collect();
        format!("?{}", parts.join("&"))
    };
    let upstream_url = format!("{ws_base}{upstream_path}{qs}");

    ws.on_upgrade(move |mut client_ws| async move {
        match tokio_tungstenite::connect_async_with_config(&upstream_url, None, true).await {
            Ok((upstream_ws, _)) => {
                bridge_ws_streams(client_ws, upstream_ws).await;
            }
            Err(e) => {
                let err_msg = json!({
                    "type": "error",
                    "message": format!("无法代理至控制面{channel_label}: {e}"),
                    "error": format!("无法代理至控制面{channel_label}: {e}"),
                })
                .to_string();
                let _ = client_ws.send(AxumWsMsg::Text(err_msg.into())).await;
                let _ = client_ws.close().await;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_identity::NodeKeypair;
    use axum::Router;
    use axum::routing::get;
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn loopback_host_and_origin_block_dns_rebinding_and_cswsh() {
        assert!(is_loopback_host("127.0.0.1:16889"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost:16889"));
        assert!(is_loopback_host("[::1]:16889"));
        assert!(!is_loopback_host("evil.com:16889"));
        assert!(!is_loopback_host("127.0.0.1.evil.com:16889"));
        assert!(!is_loopback_host("localhost.attacker.io"));
        assert!(!is_loopback_host(""));

        assert!(is_loopback_origin("http://127.0.0.1:16889"));
        assert!(is_loopback_origin("http://localhost:16882"));
        assert!(is_loopback_origin("https://[::1]:16889"));
        assert!(!is_loopback_origin("https://evil.com"));
        assert!(!is_loopback_origin("http://192.168.1.50:16889"));
        assert!(!is_loopback_origin("null"));
    }

    #[test]
    fn local_token_has_256bit_entropy_and_constant_time_check() {
        let t1 = generate_local_token();
        let t2 = generate_local_token();
        assert!(t1.starts_with("loc_"));
        assert_eq!(t1.len(), 68);
        assert_ne!(t1, t2);
        assert!(constant_time_eq(t1.as_bytes(), t1.as_bytes()));
        assert!(!constant_time_eq(t1.as_bytes(), t2.as_bytes()));
    }

    #[test]
    fn self_remote_target_guard_matches_all_identifiers() {
        let self_id = NodeKeypair::generate().node_id();
        let other_id = NodeKeypair::generate().node_id();
        let identity = SelfNodeIdentity {
            node_id: self_id,
            virtual_ip: Some("10.123.45.2"),
            primary_asset_id: Some("asset_self_1"),
        };

        assert!(is_self_remote_target(
            &identity,
            None,
            Some(&self_id.to_string()),
            None,
            None,
        ));
        assert!(is_self_remote_target(
            &identity,
            Some("asset_any"),
            None,
            None,
            Some(self_id),
        ));
        assert!(is_self_remote_target(
            &identity,
            None,
            None,
            Some("10.123.45.2"),
            None,
        ));
        assert!(is_self_remote_target(
            &identity,
            Some("asset_self_1"),
            None,
            None,
            None,
        ));
        assert!(is_self_remote_target(
            &identity,
            Some(crate::lan_web::LAN_SELF_SYNTHETIC_ASSET_ID),
            None,
            None,
            None,
        ));
        assert!(!is_self_remote_target(
            &identity,
            Some("asset_other"),
            Some(&other_id.to_string()),
            Some("10.123.45.9"),
            Some(other_id),
        ));
    }

    #[test]
    fn native_viewer_command_respects_fullscreen_and_flags() {
        let req = OpenNativeRemoteRequest {
            asset_id: Some("a1".into()),
            dst_node_id: None,
            name: Some("WinHost".into()),
            virtual_ip: None,
            mode: Some("moralink".into()),
            port: None,
            fps: Some(120),
            bitrate_mbps: Some(25),
            auto_resolution: Some(true),
            virtual_display_mode: Some("exclusive".into()),
            virtual_displays: Some(2),
            audio_mode: Some("both".into()),
            username: None,
            password: None,
            domain: None,
            credential_id: None,
            control_access_key: None,
            fullscreen: Some(true),
        };
        let cmd = build_native_viewer_command(
            FsPath::new("/usr/bin/astmora-node"),
            "127.0.0.1:45678",
            25_000_000,
            6,
            "MoraLink · WinHost",
            &req,
            false,
            2,
            Some(1),
            false,
        );
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"--fps".to_string()));
        assert!(args.contains(&"120".to_string()));
        assert!(args.contains(&"--fullscreen".to_string()));
        assert!(args.contains(&"--auto-resolution".to_string()));
        assert!(args.contains(&"--virtual-display-mode".to_string()));
        assert!(args.contains(&"exclusive".to_string()));
        assert!(args.contains(&"--audio-mode".to_string()));
        assert!(args.contains(&"both".to_string()));
        assert!(args.contains(&"--display".to_string()));
        assert!(args.contains(&"@1".to_string()));
    }

    #[tokio::test]
    async fn ephemeral_tcp_tunnel_preserves_active_session_and_closes_when_idle() {
        // Real loopback echo server standing in for PeerLink Ch2 PortForward target.
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo_listener.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            while let Ok((mut s, _)) = echo_listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if s.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let tunnel_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let closed_c = closed.clone();

        let tunnel = spawn_ephemeral_tcp_tunnel_core(
            tunnel_listener,
            Duration::from_millis(120),
            Duration::from_millis(25),
            move || async move { tokio::net::TcpStream::connect(echo_addr).await.ok() },
            move || async move {
                closed_c.store(true, Ordering::Release);
            },
        )
        .unwrap();

        let mut client = tokio::net::TcpStream::connect(tunnel.local_addr())
            .await
            .unwrap();
        client.write_all(b"rdp-hello").await.unwrap();
        let mut resp = [0u8; 9];
        client.read_exact(&mut resp).await.unwrap();
        assert_eq!(&resp, b"rdp-hello");
        assert_eq!(tunnel.active_connections(), 1);

        // Hold active session open well past idle_timeout (120ms): tunnel MUST stay alive!
        tokio::time::sleep(Duration::from_millis(280)).await;
        assert!(
            !closed.load(Ordering::Acquire),
            "active TCP session must never be dropped by idle timeout"
        );
        client.write_all(b"still-live").await.unwrap();
        let mut resp2 = [0u8; 10];
        client.read_exact(&mut resp2).await.unwrap();
        assert_eq!(&resp2, b"still-live");

        // Close client -> active drops to 0 -> tunnel MUST close cleanly after idle timeout!
        drop(client);
        tokio::time::sleep(Duration::from_millis(260)).await;
        assert_eq!(tunnel.active_connections(), 0);
        assert!(
            closed.load(Ordering::Acquire),
            "idle tunnel with active==0 must close cleanly without leaking"
        );

        echo_task.abort();
    }

    #[tokio::test]
    async fn streaming_proxy_preserves_headers_and_injects_bearer_without_leaking() {
        let secret_key = "amk_super_secret_proxy_key_12345";
        let expected_auth = format!("Bearer {secret_key}");
        let expected_auth_c = expected_auth.clone();

        let upstream_router = Router::new().route(
            "/api/v1/downloads/sample",
            get(move |headers: HeaderMap| {
                let exp = expected_auth_c.clone();
                async move {
                    let got = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    assert_eq!(got, exp, "proxy must inject Bearer token upstream");
                    (
                        [
                            (header::CONTENT_TYPE, "application/octet-stream"),
                            (header::CONTENT_ENCODING, "identity"),
                            (header::ETAG, "\"etag-abc-123\""),
                            (header::CACHE_CONTROL, "private, max-age=60"),
                            (
                                header::CONTENT_DISPOSITION,
                                "attachment; filename=\"report.bin\"",
                            ),
                        ],
                        "streamed-payload-body",
                    )
                }
            }),
        );

        let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up_listener.local_addr().unwrap();
        let up_task = tokio::spawn(async move {
            let _ = axum::serve(up_listener, upstream_router).await;
        });

        let http_client = reqwest::Client::new();
        let proxy_server_url = format!("http://{up_addr}");
        let proxy_router = Router::new().route(
            "/api/v1/{*path}",
            axum::routing::any(move |Path(path): Path<String>, req: Request| {
                let hc = http_client.clone();
                let srv = proxy_server_url.clone();
                async move {
                    proxy_control_plane_api_core(
                        &hc,
                        &srv,
                        &path,
                        req,
                        Some(secret_key),
                        |_| async {
                            AndroidBoostReport {
                                adb_found: false,
                                serial: None,
                                already_running: false,
                                boosted: false,
                                cached: false,
                                detail: String::new(),
                            }
                        },
                    )
                    .await
                }
            }),
        );

        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let proxy_task = tokio::spawn(async move {
            let _ = axum::serve(proxy_listener, proxy_router).await;
        });

        let resp = reqwest::Client::new()
            .get(format!("http://{proxy_addr}/api/v1/downloads/sample"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            resp.headers().get(header::CONTENT_ENCODING).unwrap(),
            "identity"
        );
        assert_eq!(
            resp.headers().get(header::ETAG).unwrap(),
            "\"etag-abc-123\""
        );
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, max-age=60"
        );
        assert_eq!(
            resp.headers().get(header::CONTENT_DISPOSITION).unwrap(),
            "attachment; filename=\"report.bin\""
        );
        // Plaintext access_key must NEVER appear in response headers or body!
        for (_, v) in resp.headers() {
            assert!(!v.to_str().unwrap_or("").contains(secret_key));
        }
        let body = resp.text().await.unwrap();
        assert_eq!(body, "streamed-payload-body");
        assert!(!body.contains(secret_key));

        proxy_task.abort();
        up_task.abort();
    }

    #[tokio::test]
    async fn ephemeral_tcp_tunnel_child_exit_waits_for_active_conn_then_closes_immediately() {
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo_listener.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            while let Ok((mut s, _)) = echo_listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let tunnel_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let closed_c = closed.clone();

        // Long idle timeout (60s) so closure MUST come from `notify_child_exited`, not idle timer.
        let tunnel = spawn_ephemeral_tcp_tunnel_core(
            tunnel_listener,
            Duration::from_secs(60),
            Duration::from_secs(10),
            move || async move { tokio::net::TcpStream::connect(echo_addr).await.ok() },
            move || async move {
                closed_c.store(true, Ordering::Release);
            },
        )
        .unwrap();

        let mut client = tokio::net::TcpStream::connect(tunnel.local_addr())
            .await
            .unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");

        // Notify child exited while connection is still active -> MUST NOT drop active session!
        tunnel.notify_child_exited();
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!closed.load(Ordering::Acquire));

        client.write_all(b"pong").await.unwrap();
        client.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"pong");

        // Once active connection closes -> tunnel MUST close immediately (<100ms, not 60s)!
        drop(client);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            closed.load(Ordering::Acquire),
            "tunnel must close immediately once child exited and active==0"
        );

        echo_task.abort();
    }

    #[test]
    fn viewer_tracking_records_and_cleans_all_alias_keys() {
        let nid = NodeKeypair::generate().node_id();
        let keys = viewer_keys_for_port(
            Some("asset-42"),
            Some(nid),
            Some("10.123.45.7"),
            Some("127.0.0.1:55555"),
            16890,
        );
        assert_eq!(keys.len(), 4);
        let map = std::sync::Mutex::new(HashMap::new());
        record_active_viewer(&map, &keys, 999_999_999);
        assert_eq!(map.lock().unwrap().len(), 4);

        // Removing via just the asset_id alias cleans all 4 alias entries for the same PID.
        let by_asset = viewer_keys_for_port(Some("asset-42"), None, None, None, 16890);
        // Directly inspect map removal behavior without sending SIGTERM to an arbitrary PID:
        {
            let mut m = map.lock().unwrap();
            let pid = m.remove(&by_asset[0]).unwrap();
            m.retain(|_, v| *v != pid);
        }
        assert!(map.lock().unwrap().is_empty());

        // Exited PIDs are pruned by `terminate_previous_viewers` without signaling recycled PIDs.
        let dead_pid = 888_888_888;
        record_active_viewer(&map, &keys, dead_pid);
        mark_viewer_pid_exited(dead_pid);
        let replaced = terminate_previous_viewers(&map, &by_asset);
        assert!(!replaced);
        assert!(map.lock().unwrap().is_empty());
    }

    #[test]
    fn validate_proxy_subpath_blocks_traversal_and_encoded_smuggling() {
        for ok in [
            "health",
            "assets",
            "assets/ast_123/invoke",
            "ops/ssh/ast_1/exec",
            "releases/summary",
            "ops/ssh/my%20server/exec",
        ] {
            assert!(validate_proxy_subpath(ok).is_ok(), "expected valid path: {ok}");
        }
        for bad in [
            "",
            "/keys",
            "keys/",
            "assets//keys",
            ".",
            "..",
            "assets/../keys",
            "assets/./keys",
            "assets\\keys",
            "keys?foo=bar",
            "keys#frag",
            "assets/%2e%2e/keys",
            "assets/%2E%2E/keys",
            "assets/foo%2fbar",
            "assets/foo%2Fbar",
            "assets/foo%5cbar",
            "assets/foo%5Cbar",
            "assets/a\nb",
        ] {
            assert!(
                validate_proxy_subpath(bad).is_err(),
                "expected invalid path to be rejected: {bad:?}"
            );
        }
        assert_eq!(extract_asset_invoke_id("assets/ast_1/invoke"), Some("ast_1"));
        assert_eq!(extract_asset_invoke_id("assets/../invoke"), None);
        assert_eq!(extract_asset_invoke_id("assets/%2e%2e/invoke"), None);
        assert_eq!(extract_asset_invoke_id("/assets/ast_1/invoke"), None);
    }

    #[test]
    fn strict_loopback_host_and_origin_reject_smuggled_authorities() {
        for bad_host in [
            "[::1]evil.com",
            "[::1]:notaport",
            "[::1]:99999",
            "127.0.0.1:evil",
            "127.0.0.1:80:80",
            "127.0.0.1:99999",
            "127.0.0.1@evil.com",
            "localhost@evil.com:16889",
            "::1",
            "[::1",
        ] {
            assert!(!is_loopback_host(bad_host), "must reject host {bad_host:?}");
        }
        for bad_origin in [
            "http://127.0.0.1:80@evil.com",
            "http://[::1].evil.com",
            "http://[::1]evil.com:16889",
            "http://127.0.0.1:16889/path",
            "https://localhost:badport",
        ] {
            assert!(
                !is_loopback_origin(bad_origin),
                "must reject origin {bad_origin:?}"
            );
        }
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("[::1]:16889"));
        assert!(is_loopback_origin("http://[::1]"));
    }

    #[tokio::test]
    async fn enforce_loopback_guard_blocks_non_utf8_and_cross_origin_on_all_routes() {
        let app = Router::new()
            .route("/api/local/status", get(|| async { "ok" }))
            .route("/internal/ws/stream", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(enforce_loopback_guard));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        async fn send_raw(addr: SocketAddr, req_bytes: &[u8]) -> String {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(req_bytes).await.unwrap();
            let mut buf = vec![0u8; 512];
            let n = s.read(&mut buf).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        }

        // Legitimate loopback Host + loopback Origin -> 200 OK.
        let ok_resp = send_raw(
            addr,
            format!(
                "GET /api/local/status HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert!(ok_resp.starts_with("HTTP/1.1 200"), "got {ok_resp:?}");

        // Cross-origin Origin on a non-/ws HTTP route -> MUST be 403 Forbidden!
        let cross_resp = send_raw(
            addr,
            format!(
                "GET /api/local/status HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await;
        assert!(cross_resp.starts_with("HTTP/1.1 403"), "got {cross_resp:?}");

        // Non-UTF-8 Host -> MUST be 403 Forbidden (or 400 Bad Request)!
        let mut bad_host = b"GET /api/local/status HTTP/1.1\r\nHost: 127.0.0.1".to_vec();
        bad_host.push(0xff);
        bad_host.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
        let bad_host_resp = send_raw(addr, &bad_host).await;
        assert!(
            bad_host_resp.starts_with("HTTP/1.1 403") || bad_host_resp.starts_with("HTTP/1.1 400"),
            "got {bad_host_resp:?}"
        );

        // Non-UTF-8 Origin -> MUST be 403 Forbidden!
        let mut bad_origin = format!("GET /api/local/status HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://127.0.0.1").into_bytes();
        bad_origin.push(0xff);
        bad_origin.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
        let bad_origin_resp = send_raw(addr, &bad_origin).await;
        assert!(
            bad_origin_resp.starts_with("HTTP/1.1 403"),
            "got {bad_origin_resp:?}"
        );

        srv.abort();
    }

    #[test]
    fn write_temp_rdp_file_sanitizes_control_characters() {
        let p = write_temp_rdp_file(
            "127.0.0.2:3389\r\nalternate shell:s:calc.exe",
            Some("alice\r\nredirectdrives:i:1"),
            Some("CORP\n\0"),
            false,
            false,
        )
        .unwrap();
        let content = std::fs::read_to_string(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert!(!content.contains("\nalternate shell:s:"));
        assert!(!content.contains("\nredirectdrives:i:"));
        assert!(!content.contains('\0'));
        assert!(content.contains("full address:s:127.0.0.2:3389alternate shell:s:calc.exe\r\n"));
        assert!(content.contains("username:s:CORP\\aliceredirectdrives:i:1\r\n"));
    }

    #[test]
    fn viewer_diagnostic_log_appends_and_rotates() {
        let dir = std::env::temp_dir().join(format!("moralink_viewer_log_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log_path = append_viewer_diagnostic_log(&dir, "first line");
        assert!(log_path.ends_with("viewer.log"));
        let first = std::fs::read_to_string(&log_path).unwrap();
        assert!(first.contains("first line\n"));
        assert!(first.starts_with('[') && first.contains("Z] "));

        // Exceed 512 KiB and confirm rotation into viewer.log.1
        let big = "x".repeat(513 * 1024);
        std::fs::write(&log_path, &big).unwrap();
        let rotated_path = append_viewer_diagnostic_log(&dir, "after rotation");
        let after = std::fs::read_to_string(&rotated_path).unwrap();
        let backup = dir.join("viewer.log.1");
        assert!(after.contains("after rotation\n"));
        assert!(!after.contains(&big));
        assert!(backup.is_file());
        assert_eq!(std::fs::metadata(&backup).unwrap().len(), big.len() as u64);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

use std::{str::FromStr, sync::Arc, time::{Duration, Instant}};

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chrono::Utc;
use http::{HeaderMap, HeaderName, HeaderValue, Method};

use crate::{
    error::{NetcapError, NetcapResult},
    models::{
        CaptureKind, CaptureSource, CapturedEntry, CapturedHeader, ReplayRequestOverride,
    },
    store::{CaptureStore, decode_body_preview},
};

const REPLAY_STRIP_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "proxy-connection",
    "keep-alive",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
];

pub async fn replay_entry(
    store: &Arc<CaptureStore>,
    id: u64,
    override_req: ReplayRequestOverride,
    insecure_upstream: bool,
    max_body_bytes: usize,
) -> NetcapResult<CapturedEntry> {
    let orig = store.get(id, false).ok_or(NetcapError::NotFound(id))?;
    if !matches!(
        orig.kind,
        CaptureKind::Http | CaptureKind::Https | CaptureKind::WebSocket
    ) {
        return Err(NetcapError::Replay(
            "only HTTP/HTTPS entries can be replayed".into(),
        ));
    }

    let method_str = override_req
        .method
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&orig.method)
        .to_ascii_uppercase();
    let method = Method::from_str(&method_str)
        .map_err(|e| NetcapError::Invalid(format!("invalid HTTP method: {e}")))?;

    let url = override_req
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&orig.url)
        .to_string();

    let headers_list = override_req
        .headers
        .unwrap_or_else(|| orig.request_headers.clone());

    let body_bytes: Vec<u8> = if let Some(ref b64) = override_req.body_b64 {
        B64.decode(b64.trim())
            .map_err(|e| NetcapError::Invalid(format!("invalid body_b64: {e}")))?
    } else if let Some(ref txt) = override_req.body_text {
        txt.as_bytes().to_vec()
    } else if let Some(ref b64) = orig.request_body_b64 {
        B64.decode(b64).unwrap_or_default()
    } else if let Some(ref txt) = orig.request_body_text {
        txt.as_bytes().to_vec()
    } else {
        Vec::new()
    };

    let mut header_map = HeaderMap::new();
    let mut recorded_req_headers = Vec::new();
    for h in &headers_list {
        let lower = h.name.trim().to_ascii_lowercase();
        if REPLAY_STRIP_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        // If replaying decompressed text, do not keep stale content-encoding.
        if lower == "content-encoding" && override_req.body_b64.is_none() {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(h.name.trim().as_bytes()),
            HeaderValue::from_str(h.value.trim()),
        ) {
            header_map.append(hn, hv);
            recorded_req_headers.push(h.clone());
        }
    }

    let client = reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(insecure_upstream)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| NetcapError::Replay(format!("build replay HTTP client failed: {e}")))?;

    let started_at_ms = Utc::now().timestamp_millis();
    let t0 = Instant::now();
    let mut req_builder = client.request(method.clone(), &url).headers(header_map);
    if !body_bytes.is_empty() {
        req_builder = req_builder.body(body_bytes.clone());
    }

    let parsed_uri: http::Uri = url
        .parse()
        .map_err(|e| NetcapError::Invalid(format!("invalid replay URL: {e}")))?;
    let scheme = parsed_uri.scheme_str().unwrap_or("http").to_string();
    let host = parsed_uri.host().unwrap_or(&orig.host).to_string();
    let port = parsed_uri
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    let path = parsed_uri
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());

    let req_preview = decode_body_preview(&body_bytes, &recorded_req_headers, max_body_bytes);

    let (status, status_text, resp_headers, resp_bytes, err_msg) = match req_builder.send().await {
        Ok(resp) => {
            let status_code = resp.status();
            let st_num = status_code.as_u16();
            let st_text = status_code.canonical_reason().map(str::to_string);
            let rh: Vec<CapturedHeader> = resp
                .headers()
                .iter()
                .map(|(k, v)| CapturedHeader {
                    name: k.to_string(),
                    value: v.to_str().unwrap_or("<binary>").to_string(),
                })
                .collect();
            let bytes = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
            (Some(st_num), st_text, rh, bytes, None)
        }
        Err(e) => (None, None, Vec::new(), Vec::new(), Some(e.to_string())),
    };

    let duration_ms = t0.elapsed().as_millis() as u64;
    let resp_preview = decode_body_preview(&resp_bytes, &resp_headers, max_body_bytes);
    let kind = if scheme.eq_ignore_ascii_case("https") {
        CaptureKind::Https
    } else {
        CaptureKind::Http
    };

    let entry = CapturedEntry {
        id: store.alloc_id(),
        kind,
        source: CaptureSource::Replay,
        route_via: "replay".to_string(),
        client_addr: "127.0.0.1".to_string(),
        started_at_ms,
        duration_ms,
        scheme,
        method: method.to_string(),
        host,
        port,
        path,
        url,
        http_version: "HTTP/1.1".to_string(),
        sni: None,
        status,
        status_text,
        request_headers: recorded_req_headers,
        request_body_size: body_bytes.len(),
        request_body_truncated: body_bytes.len() > max_body_bytes,
        request_body_text: req_preview.text,
        request_body_b64: req_preview.b64,
        request_content_type: req_preview.content_type,
        response_headers: resp_headers,
        response_body_size: resp_bytes.len(),
        response_body_truncated: resp_bytes.len() > max_body_bytes,
        response_body_text: resp_preview.text,
        response_body_b64: resp_preview.b64,
        response_content_type: resp_preview.content_type,
        tx_bytes: body_bytes.len() as u64,
        rx_bytes: resp_bytes.len() as u64,
        error: err_msg,
        ws_frames: Vec::new(),
        ws_open: false,
    };

    let saved_id = store.insert(entry.clone());
    Ok(store.get(saved_id, false).unwrap_or(entry))
}

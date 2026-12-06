use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::{
    models::{CaptureKind, CapturedEntry, CapturedHeader},
    store::redact_headers,
};

/// Serializes captured entries into a standard HAR 1.2 JSON document.
pub fn build_har_json(entries: &[CapturedEntry], redact: bool) -> Value {
    let har_entries: Vec<Value> = entries
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                CaptureKind::Http | CaptureKind::Https | CaptureKind::WebSocket
            )
        })
        .map(|entry| entry_to_har(entry, redact))
        .collect();

    json!({
        "log": {
            "version": "1.2",
            "creator": {
                "name": "MoraLink Netcap",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "pages": [],
            "entries": har_entries,
        }
    })
}

fn entry_to_har(entry: &CapturedEntry, redact: bool) -> Value {
    let started = DateTime::<Utc>::from_timestamp_millis(entry.started_at_ms)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let mut req_headers = entry.request_headers.clone();
    let mut resp_headers = entry.response_headers.clone();
    if redact {
        redact_headers(&mut req_headers);
        redact_headers(&mut resp_headers);
    }

    let req_headers_json = headers_to_har(&req_headers);
    let resp_headers_json = headers_to_har(&resp_headers);
    let query_string = parse_query_string(&entry.url);

    let mut req_obj = json!({
        "method": entry.method,
        "url": entry.url,
        "httpVersion": entry.http_version,
        "headers": req_headers_json,
        "queryString": query_string,
        "cookies": [],
        "headersSize": -1,
        "bodySize": entry.request_body_size,
    });
    if let Some(ref txt) = entry.request_body_text {
        req_obj["postData"] = json!({
            "mimeType": entry.request_content_type.as_deref().unwrap_or("application/octet-stream"),
            "text": txt,
        });
    } else if let Some(ref b64) = entry.request_body_b64 {
        req_obj["postData"] = json!({
            "mimeType": entry.request_content_type.as_deref().unwrap_or("application/octet-stream"),
            "text": b64,
            "encoding": "base64",
        });
    }

    let mut content_obj = json!({
        "size": entry.response_body_size,
        "mimeType": entry.response_content_type.as_deref().unwrap_or("application/octet-stream"),
    });
    if let Some(ref txt) = entry.response_body_text {
        content_obj["text"] = Value::String(txt.clone());
    } else if let Some(ref b64) = entry.response_body_b64 {
        content_obj["text"] = Value::String(b64.clone());
        content_obj["encoding"] = Value::String("base64".to_string());
    }

    let status = entry.status.unwrap_or(0);
    let status_text = entry.status_text.as_deref().unwrap_or("");
    let resp_obj = json!({
        "status": status,
        "statusText": status_text,
        "httpVersion": entry.http_version,
        "headers": resp_headers_json,
        "cookies": [],
        "content": content_obj,
        "redirectURL": "",
        "headersSize": -1,
        "bodySize": entry.response_body_size,
    });

    json!({
        "startedDateTime": started,
        "time": entry.duration_ms,
        "request": req_obj,
        "response": resp_obj,
        "cache": {},
        "timings": {
            "send": 0,
            "wait": entry.duration_ms,
            "receive": 0,
        },
        "_moralink": {
            "id": entry.id,
            "source": entry.source,
            "route_via": entry.route_via,
            "sni": entry.sni,
            "error": entry.error,
        }
    })
}

fn headers_to_har(headers: &[CapturedHeader]) -> Vec<Value> {
    headers
        .iter()
        .map(|h| json!({ "name": h.name, "value": h.value }))
        .collect()
}

fn parse_query_string(url: &str) -> Vec<Value> {
    let Some((_, qs)) = url.split_once('?') else {
        return Vec::new();
    };
    let qs = qs.split('#').next().unwrap_or(qs);
    qs.split('&')
        .filter(|part| !part.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            json!({ "name": k, "value": v })
        })
        .collect()
}

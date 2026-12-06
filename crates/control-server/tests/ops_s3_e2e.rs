//! End-to-end HTTP integration test for the pure-Rust S3-compatible Object Storage Ops Driver:
//! - Spins up a real local mock S3 HTTP server verifying AWS SigV4 Authorization headers & presigned URLs
//! - Descriptor registry includes `s3` (`category: "storage"`)
//! - Asset config & secret redaction + `POST /api/v1/ops/assets/{id}/test`
//! - REST routes: buckets, upload object, list objects (with prefix/delimiter/pagination), download, presign, delete
//! - Unified `/api/v1/ops/exec` under `--ai` (read-only `ls`/`stat`/`cat` passes, `rm *` hard-blocked,
//!   `rm <bucket>/<key>` returns `needs_authorization` then succeeds after adding `Allow` policy rule)
//! - Audit logs recorded & zero secret leakage in errors/responses.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::TcpListener,
    sync::{Arc, Mutex},
};

use astmora_control_proto::AssetKind;
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::PortProtocol;
use axum::{
    Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use uuid::Uuid;

const TEST_ACCESS_KEY_ID: &str = "AKIATESTMOCK0001";
const TEST_SECRET_KEY: &str = "MockSecretKey_NEVER_LEAK_987654321";

#[derive(Clone)]
struct MockS3Object {
    bytes: Vec<u8>,
    content_type: String,
    etag: String,
    last_modified: String,
}

#[derive(Clone, Default)]
struct MockS3State {
    /// bucket -> (key -> object)
    buckets: Arc<Mutex<BTreeMap<String, BTreeMap<String, MockS3Object>>>>,
    /// Recorded AWS4-HMAC-SHA256 Authorization headers seen by the mock server
    seen_auth_headers: Arc<Mutex<Vec<String>>>,
}

fn verify_sigv4_headers(
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    state: &MockS3State,
) -> Result<(), Response> {
    // Allow SigV4 presigned URL GET queries
    if query.get("X-Amz-Algorithm").map(String::as_str) == Some("AWS4-HMAC-SHA256") {
        let has_cred = query
            .get("X-Amz-Credential")
            .is_some_and(|c| c.starts_with(&format!("{TEST_ACCESS_KEY_ID}/")) && c.contains("/s3/aws4_request"));
        let has_sig = query
            .get("X-Amz-Signature")
            .is_some_and(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()));
        let has_exp = query.get("X-Amz-Expires").is_some();
        if has_cred && has_sig && has_exp {
            return Ok(());
        }
        return Err((
            StatusCode::FORBIDDEN,
            "<Error><Code>SignatureDoesNotMatch</Code><Message>Invalid presigned query</Message></Error>",
        )
            .into_response());
    }

    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let amz_date = headers
        .get("x-amz-date")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let payload_hash = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let valid = auth.starts_with("AWS4-HMAC-SHA256 ")
        && auth.contains(&format!("Credential={TEST_ACCESS_KEY_ID}/"))
        && auth.contains("/us-east-1/s3/aws4_request")
        && auth.contains("SignedHeaders=")
        && auth.contains("Signature=")
        && amz_date.len() == 16
        && payload_hash.len() == 64;

    if !valid {
        return Err((
            StatusCode::FORBIDDEN,
            format!(
                "<Error><Code>AccessDenied</Code><Message>Missing or invalid AWS4-HMAC-SHA256 header: {auth}</Message></Error>"
            ),
        )
            .into_response());
    }
    state.seen_auth_headers.lock().unwrap().push(auth.to_owned());
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn mock_list_buckets(
    State(st): State<MockS3State>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_sigv4_headers(&headers, &query, &st) {
        return resp;
    }
    let guard = st.buckets.lock().unwrap();
    let mut items = String::new();
    for name in guard.keys() {
        items.push_str(&format!(
            "<Bucket><Name>{}</Name><CreationDate>2026-01-01T00:00:00.000Z</CreationDate></Bucket>",
            xml_escape(name)
        ));
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListAllMyBucketsResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Buckets>{items}</Buckets></ListAllMyBucketsResult>"
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"))],
        xml,
    )
        .into_response()
}

async fn mock_head_bucket(
    State(st): State<MockS3State>,
    headers: HeaderMap,
    Path(bucket): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_sigv4_headers(&headers, &query, &st) {
        return resp;
    }
    let guard = st.buckets.lock().unwrap();
    if guard.contains_key(&bucket) {
        StatusCode::OK.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

async fn mock_list_objects_v2(
    State(st): State<MockS3State>,
    headers: HeaderMap,
    Path(bucket): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_sigv4_headers(&headers, &query, &st) {
        return resp;
    }
    let guard = st.buckets.lock().unwrap();
    let Some(objs) = guard.get(&bucket) else {
        return (
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchBucket</Code><Message>Bucket not found</Message></Error>",
        )
            .into_response();
    };

    let prefix = query.get("prefix").cloned().unwrap_or_default();
    let delimiter = query.get("delimiter").cloned().unwrap_or_default();
    let max_keys = query
        .get("max-keys")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1000)
        .max(1);
    let offset = query
        .get("continuation-token")
        .and_then(|s| s.strip_prefix("page_"))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    let mut common_prefixes = BTreeSet::new();
    let mut matched_objects = Vec::new();
    for (k, v) in objs {
        if !k.starts_with(&prefix) {
            continue;
        }
        let rest = &k[prefix.len()..];
        if !delimiter.is_empty()
            && let Some(pos) = rest.find(&delimiter)
        {
            common_prefixes.insert(format!("{prefix}{}{delimiter}", &rest[..pos]));
            continue;
        }
        matched_objects.push((k.clone(), v.clone()));
    }

    let total = matched_objects.len();
    let page_objs: Vec<_> = matched_objects
        .into_iter()
        .skip(offset)
        .take(max_keys)
        .collect();
    let is_truncated = offset + page_objs.len() < total;
    let next_tok = if is_truncated {
        Some(format!("page_{}", offset + page_objs.len()))
    } else {
        None
    };

    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>{}</Name><Prefix>{}</Prefix><Delimiter>{}</Delimiter><IsTruncated>{}</IsTruncated>",
        xml_escape(&bucket),
        xml_escape(&prefix),
        xml_escape(&delimiter),
        if is_truncated { "true" } else { "false" }
    );
    if let Some(nt) = next_tok {
        xml.push_str(&format!("<NextContinuationToken>{nt}</NextContinuationToken>"));
    }
    for cp in common_prefixes {
        xml.push_str(&format!(
            "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
            xml_escape(&cp)
        ));
    }
    for (k, obj) in page_objs {
        xml.push_str(&format!(
            "<Contents><Key>{}</Key><LastModified>{}</LastModified><ETag>&quot;{}&quot;</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
            xml_escape(&k),
            obj.last_modified,
            obj.etag,
            obj.bytes.len()
        ));
    }
    xml.push_str("</ListBucketResult>");

    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static("application/xml"))],
        xml,
    )
        .into_response()
}

async fn mock_put_object(
    State(st): State<MockS3State>,
    headers: HeaderMap,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    if let Err(resp) = verify_sigv4_headers(&headers, &query, &st) {
        return resp;
    }
    let mut guard = st.buckets.lock().unwrap();
    let Some(objs) = guard.get_mut(&bucket) else {
        return (
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchBucket</Code><Message>Bucket not found</Message></Error>",
        )
            .into_response();
    };
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let etag = blake3::hash(&body).to_hex()[..32].to_owned();
    objs.insert(
        key,
        MockS3Object {
            bytes: body.to_vec(),
            content_type: ct,
            etag: etag.clone(),
            last_modified: "2026-06-01T12:00:00.000Z".to_owned(),
        },
    );
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(header::ETAG, HeaderValue::from_str(&format!("\"{etag}\"")).unwrap());
    (StatusCode::OK, resp_headers).into_response()
}

async fn mock_get_object(
    State(st): State<MockS3State>,
    headers: HeaderMap,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_sigv4_headers(&headers, &query, &st) {
        return resp;
    }
    if key == "trigger-secret-leak-check" {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "<Error><Code>InternalError</Code><Message>Upstream echoed secret {TEST_SECRET_KEY}</Message></Error>"
            ),
        )
            .into_response();
    }
    let guard = st.buckets.lock().unwrap();
    let Some(obj) = guard.get(&bucket).and_then(|b| b.get(&key)) else {
        return (
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>",
        )
            .into_response();
    };
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&obj.content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    resp_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", obj.etag)).unwrap(),
    );
    resp_headers.insert(
        header::LAST_MODIFIED,
        HeaderValue::from_str(&obj.last_modified).unwrap(),
    );
    (StatusCode::OK, resp_headers, obj.bytes.clone()).into_response()
}

async fn mock_head_object(
    State(st): State<MockS3State>,
    headers: HeaderMap,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_sigv4_headers(&headers, &query, &st) {
        return resp;
    }
    let guard = st.buckets.lock().unwrap();
    let Some(obj) = guard.get(&bucket).and_then(|b| b.get(&key)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&obj.content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    resp_headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&obj.bytes.len().to_string()).unwrap(),
    );
    resp_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", obj.etag)).unwrap(),
    );
    resp_headers.insert(
        header::LAST_MODIFIED,
        HeaderValue::from_str(&obj.last_modified).unwrap(),
    );
    (StatusCode::OK, resp_headers).into_response()
}

async fn mock_delete_object(
    State(st): State<MockS3State>,
    headers: HeaderMap,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_sigv4_headers(&headers, &query, &st) {
        return resp;
    }
    let mut guard = st.buckets.lock().unwrap();
    let Some(objs) = guard.get_mut(&bucket) else {
        return (
            StatusCode::NOT_FOUND,
            "<Error><Code>NoSuchBucket</Code><Message>Bucket not found</Message></Error>",
        )
            .into_response();
    };
    objs.remove(&key);
    StatusCode::NO_CONTENT.into_response()
}

async fn start_mock_s3_server() -> (String, MockS3State) {
    let state = MockS3State::default();
    {
        let mut g = state.buckets.lock().unwrap();
        g.insert("app-backups".to_owned(), BTreeMap::new());
        g.insert("media-cdn".to_owned(), BTreeMap::new());
    }

    let app = Router::new()
        .route("/", get(mock_list_buckets))
        .route("/{bucket}", get(mock_list_objects_v2).head(mock_head_bucket))
        .route(
            "/{bucket}/{*key}",
            get(mock_get_object)
                .head(mock_head_object)
                .put(mock_put_object)
                .delete(mock_delete_object),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://127.0.0.1:{}", addr.port()), state)
}

fn reserve_free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    l.local_addr().unwrap().port()
}

#[tokio::test]
async fn s3_ops_driver_rest_unified_policy_and_audit_e2e() {
    let (mock_s3_endpoint, mock_state) = start_mock_s3_server().await;

    let dir = std::env::temp_dir().join(format!(
        "astmora-ops-s3-e2e-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let control_db = dir.join("control.db");

    let (access_key, s3_asset_id) = {
        let store = ControlStore::open(&control_db, "ops-s3.local").unwrap();
        let eng = ControlEngine::new(store);
        let (account, login) = eng
            .bootstrap_owner("admin", "secret123", 1_700_000_000)
            .unwrap();
        let asset = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::S3,
                "minio-prod",
                "s3-storage",
                Some(&mock_s3_endpoint),
                None,
                PortProtocol::Tcp,
                &[],
                &["storage".to_owned()],
                1_700_000_001,
            )
            .unwrap();
        (login.access_key, asset.id)
    };

    let port = reserve_free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let _server = RunningServer::start_with_cluster(
        format!("127.0.0.1:{port}").parse().unwrap(),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&control_db, "ops-s3.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Driver Descriptor Registry includes `s3` under `storage`
    let drivers: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/drivers"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s3_desc = drivers
        .iter()
        .find(|d| d["id"] == "s3")
        .expect("missing s3 driver descriptor");
    assert_eq!(s3_desc["category"], "storage");
    assert_eq!(s3_desc["capabilities"]["supportsTunnel"], true);
    assert_eq!(s3_desc["capabilities"]["supportsCredentialRef"], true);

    // 2. Configure S3 asset & verify secrets are never echoed back in config view
    let cfg_resp: Value = http
        .put(format!("{base_url}/api/v1/ops/assets/{s3_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({
            "s3": {
                "endpoint": mock_s3_endpoint,
                "region": "us-east-1",
                "bucket": "app-backups",
                "accessKeyId": TEST_ACCESS_KEY_ID,
                "secretAccessKey": TEST_SECRET_KEY,
                "pathStyle": true,
                "tlsSkipVerify": false,
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_resp["s3"]["configured"], true);
    assert_eq!(cfg_resp["s3"]["hasSecretAccessKey"], true);
    assert_eq!(cfg_resp["s3"]["accessKeyId"], TEST_ACCESS_KEY_ID);
    assert!(
        !cfg_resp.to_string().contains(TEST_SECRET_KEY),
        "secret_access_key leaked in config view!"
    );

    // 3. Test S3 connection (`POST /api/v1/ops/assets/{id}/test`)
    let test_resp: Value = http
        .post(format!("{base_url}/api/v1/ops/assets/{s3_asset_id}/test"))
        .bearer_auth(&access_key)
        .json(&json!({ "kind": "s3" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_resp["ok"], true, "s3 test failed: {test_resp}");

    // 4. REST routes: list buckets, upload objects, list objects (with prefix), download, presign, delete
    let buckets: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/s3/{s3_asset_id}/buckets"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bucket_names: Vec<&str> = buckets.iter().filter_map(|b| b["name"].as_str()).collect();
    assert_eq!(bucket_names, vec!["app-backups", "media-cdn"]);

    let json_payload = br#"{"service":"api","healthy":true}"#;
    let put1: Value = http
        .post(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/object?bucket=app-backups&key=logs/2026/app.json"
        ))
        .bearer_auth(&access_key)
        .header("content-type", "application/json")
        .body(json_payload.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(put1["bucket"], "app-backups");
    assert_eq!(put1["key"], "logs/2026/app.json");
    assert_eq!(put1["size"], json_payload.len());

    let txt_payload = b"temporary backup note";
    let put2 = http
        .post(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/object?bucket=app-backups&key=notes/readme.txt"
        ))
        .bearer_auth(&access_key)
        .header("content-type", "text/plain")
        .body(txt_payload.to_vec())
        .send()
        .await
        .unwrap();
    assert!(put2.status().is_success());

    // List root with delimiter="/" returns folders `logs/` and `notes/`
    let root_listing: Value = http
        .get(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/objects?bucket=app-backups&prefix=&delimiter=/"
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        root_listing["commonPrefixes"],
        json!(["logs/", "notes/"])
    );

    // List under prefix `logs/2026/` returns `logs/2026/app.json`
    let sub_listing: Value = http
        .get(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/objects?bucket=app-backups&prefix=logs/2026/&delimiter=/"
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sub_listing["objects"].as_array().unwrap().len(), 1);
    assert_eq!(sub_listing["objects"][0]["key"], "logs/2026/app.json");
    assert_eq!(sub_listing["objects"][0]["size"], json_payload.len());

    // Download object via Bearer header and verify exact bytes + Content-Disposition
    let dl_resp = http
        .get(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/object?bucket=app-backups&key=logs/2026/app.json"
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    let cd = dl_resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cd.contains("app.json"), "unexpected content-disposition: {cd}");
    let dl_bytes = dl_resp.bytes().await.unwrap();
    assert_eq!(dl_bytes.as_ref(), json_payload);

    // Presign URL & verify fetching presigned URL directly against mock S3 works without secret leak
    let presign: Value = http
        .post(format!("{base_url}/api/v1/ops/s3/{s3_asset_id}/presign"))
        .bearer_auth(&access_key)
        .json(&json!({
            "bucket": "app-backups",
            "key": "logs/2026/app.json",
            "expiresSecs": 600,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let presigned_url = presign["url"].as_str().unwrap();
    assert!(presigned_url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
    assert!(presigned_url.contains("X-Amz-Expires=600"));
    assert!(presigned_url.contains("X-Amz-Signature="));
    assert!(!presigned_url.contains(TEST_SECRET_KEY));
    let presigned_fetch = http.get(presigned_url).send().await.unwrap();
    assert_eq!(presigned_fetch.status(), StatusCode::OK);
    assert_eq!(presigned_fetch.bytes().await.unwrap().as_ref(), json_payload);

    // Delete `notes/readme.txt` via REST and confirm 404 afterwards
    let del_resp: Value = http
        .delete(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/object?bucket=app-backups&key=notes/readme.txt"
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_resp["ok"], true);
    let gone_resp = http
        .get(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/object?bucket=app-backups&key=notes/readme.txt"
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap();
    assert_eq!(gone_resp.status(), StatusCode::NOT_FOUND);

    // 5. Unified `POST /api/v1/ops/exec` with `--ai`
    let ls_exec: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "minio-prod",
            "type": "s3",
            "command": "ls app-backups/logs/2026/",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ls_exec["status"], "executed", "ls failed: {ls_exec}");
    assert!(ls_exec["stdout"].as_str().unwrap().contains("logs/2026/app.json"));

    let cat_exec: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "minio-prod",
            "type": "s3",
            "command": "cat app-backups/logs/2026/app.json",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cat_exec["status"], "executed");
    assert_eq!(
        cat_exec["stdout"].as_str().unwrap(),
        std::str::from_utf8(json_payload).unwrap()
    );

    let stat_exec: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "minio-prod",
            "type": "s3",
            "command": "stat app-backups/logs/2026/app.json",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stat_exec["status"], "executed");
    assert_eq!(stat_exec["data"]["size"], json_payload.len());

    // Hard guard blocks catastrophic `rm *`
    let rm_star: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "minio-prod",
            "type": "s3",
            "command": "rm *",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rm_star["status"], "policy_blocked");

    // Single-object `rm` requires authorization under `--ai`
    let rm_need: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "minio-prod",
            "type": "s3",
            "command": "rm app-backups/logs/2026/app.json",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rm_need["status"], "needs_authorization");
    let auth_cmd = rm_need["authCommand"].as_str().unwrap();
    assert!(auth_cmd.contains("--type s3"), "unexpected authCommand: {auth_cmd}");
    assert!(
        auth_cmd.contains("rm app-backups/*"),
        "expected bucket-scoped suggestion in {auth_cmd}"
    );

    // Grant Allow rule for `rm app-backups/*`
    let pol_create = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "minio-prod",
            "type": "s3",
            "effect": "allow",
            "pattern": "rm app-backups/*",
            "note": "allow cleanup in app-backups"
        }))
        .send()
        .await
        .unwrap();
    assert!(pol_create.status().is_success());

    // Retry `rm` with `--ai` -> succeeds!
    let rm_ok: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "minio-prod",
            "type": "s3",
            "command": "rm app-backups/logs/2026/app.json",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rm_ok["status"], "executed", "rm after allow failed: {rm_ok}");
    assert!(rm_ok["stdout"].as_str().unwrap().contains("deleted s3://app-backups/logs/2026/app.json"));

    // 6. Zero secret leakage even if upstream S3 error body reflects the secret!
    let leak_resp = http
        .get(format!(
            "{base_url}/api/v1/ops/s3/{s3_asset_id}/object?bucket=app-backups&key=trigger-secret-leak-check"
        ))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap();
    assert!(!leak_resp.status().is_success());
    let leak_body = leak_resp.text().await.unwrap();
    assert!(
        !leak_body.contains(TEST_SECRET_KEY),
        "secret_access_key leaked in error response: {leak_body}"
    );
    assert!(leak_body.contains("[REDACTED]"), "expected [REDACTED] in {leak_body}");

    // 7. Verify mock S3 server received valid SigV4 Authorization headers
    let auth_count = mock_state.seen_auth_headers.lock().unwrap().len();
    assert!(
        auth_count >= 8,
        "expected >= 8 signed AWS4-HMAC-SHA256 requests, saw {auth_count}"
    );

    // 8. Verify help endpoint & audit logs
    let help_s3: Value = http
        .get(format!("{base_url}/api/v1/ops/help/s3"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(help_s3["ok"], true);
    assert_eq!(help_s3["type"], "s3");

    let audit_exec: Vec<Value> = http
        .get(format!("{base_url}/api/v1/audit?event=ops.exec.s3&limit=20"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        audit_exec.len() >= 4,
        "expected >= 4 ops.exec.s3 audit rows, got {}",
        audit_exec.len()
    );

    let audit_put: Vec<Value> = http
        .get(format!("{base_url}/api/v1/audit?event=ops.s3.put&limit=10"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audit_put.len() >= 2, "expected >= 2 ops.s3.put audit rows");

    let _ = std::fs::remove_dir_all(&dir);
}

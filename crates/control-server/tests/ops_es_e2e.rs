//! End-to-end HTTP integration test for the pure-Rust Elasticsearch / OpenSearch Ops Driver:
//! - Spins up an in-process Axum mock Elasticsearch server verifying Basic Authorization headers
//! - Verifies Driver Descriptor Registry includes `elasticsearch` (`category: "search"`)
//! - Asset config & secret redaction (`hasPassword: true`, zero plaintext leak) + `/test`
//! - Dedicated ES workbench routes: `/overview`, `/nodes`, `/indices` (list/create/detail/action/delete),
//!   `/aliases`, `/shards`, `/search`, `/doc` (index/get/update/delete), `/analyze`, `/cat/{endpoint}`, `/request`
//! - Read-only mode (`readOnly: true`): allows reads, rejects writes with HTTP 403
//! - Unified `/api/v1/ops/exec` under `--ai` (read-only shorthands & `_search` pass,
//!   `DELETE /*` / `DELETE /logs-*` / `POST /_all/_delete_by_query` hard-blocked,
//!   `PUT /new-orders` returns `needs_authorization` then succeeds after `Allow` rule `PUT /new-orders*`)
//! - Audit logs & zero secret leakage in errors.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::TcpListener,
    sync::{Arc, Mutex},
};

use astmora_control_proto::AssetKind;
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::PortProtocol;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use base64::Engine as _;
use serde_json::{Value, json};
use uuid::Uuid;

const TEST_ES_USER: &str = "elastic";
const TEST_ES_PASS: &str = "MockEsSecretPass_NEVER_LEAK_42!";

#[derive(Clone)]
struct MockIndex {
    status: String,
    settings: Value,
    mappings: Value,
    aliases: BTreeSet<String>,
    docs: BTreeMap<String, Value>,
}

#[derive(Clone, Default)]
struct MockEsState {
    indices: Arc<Mutex<BTreeMap<String, MockIndex>>>,
    seen_auth_headers: Arc<Mutex<Vec<String>>>,
}

fn verify_basic_auth(headers: &HeaderMap, state: &MockEsState) -> Result<(), Response> {
    let expected_raw = format!("{TEST_ES_USER}:{TEST_ES_PASS}");
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(expected_raw.as_bytes());
    let expected = format!("Basic {expected_b64}");

    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != expected {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "error": {
                    "type": "security_exception",
                    "reason": format!("missing or invalid authentication header (got `{auth}`)")
                },
                "status": 401
            })),
        )
            .into_response());
    }
    state.seen_auth_headers.lock().unwrap().push(auth.to_owned());
    Ok(())
}

async fn mock_root(State(st): State<MockEsState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    Json(json!({
        "name": "es-node-1",
        "cluster_name": "prod-es",
        "cluster_uuid": "uuid-prod-es-01",
        "version": {
            "number": "8.15.0",
            "distribution": "elasticsearch",
            "build_flavor": "default"
        },
        "tagline": "You Know, for Search"
    }))
    .into_response()
}

async fn mock_cluster_health(State(st): State<MockEsState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    Json(json!({
        "cluster_name": "prod-es",
        "status": "green",
        "timed_out": false,
        "number_of_nodes": 2,
        "number_of_data_nodes": 2,
        "active_primary_shards": 4,
        "active_shards": 8,
        "relocating_shards": 0,
        "initializing_shards": 0,
        "unassigned_shards": 0
    }))
    .into_response()
}

async fn mock_cluster_stats(State(st): State<MockEsState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let indices = st.indices.lock().unwrap();
    let total_docs: usize = indices.values().map(|i| i.docs.len()).sum();
    Json(json!({
        "cluster_name": "prod-es",
        "indices": {
            "count": indices.len(),
            "docs": { "count": total_docs },
            "store": { "size_in_bytes": (total_docs as u64 + 1) * 1024 }
        }
    }))
    .into_response()
}

async fn mock_cat_nodes(State(st): State<MockEsState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    Json(json!([
        {
            "id": "node1",
            "name": "es-node-1",
            "ip": "127.0.0.1",
            "node.role": "cdfhilmrstw",
            "master": "*",
            "heap.percent": "42",
            "heap.current": "1073741824",
            "heap.max": "2147483648",
            "ram.percent": "55",
            "ram.current": "4294967296",
            "ram.max": "8589934592",
            "cpu": "12",
            "load_1m": "0.35",
            "disk.used_percent": "38.5",
            "disk.used": "40000000000",
            "disk.total": "100000000000",
            "disk.avail": "60000000000",
            "uptime": "4d",
            "version": "8.15.0"
        }
    ]))
    .into_response()
}

async fn mock_cat_indices(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    query: Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let indices = st.indices.lock().unwrap();
    if query.get("format").map(String::as_str) == Some("json") {
        let rows: Vec<Value> = indices
            .iter()
            .map(|(name, idx)| {
                json!({
                    "health": "green",
                    "status": idx.status,
                    "index": name,
                    "uuid": format!("uuid-{name}"),
                    "pri": "1",
                    "rep": "1",
                    "docs.count": idx.docs.len().to_string(),
                    "docs.deleted": "0",
                    "store.size": ((idx.docs.len() + 1) * 512).to_string(),
                    "pri.store.size": ((idx.docs.len() + 1) * 512).to_string(),
                    "creation.date.string": "2026-12-01T00:00:00Z"
                })
            })
            .collect();
        Json(Value::Array(rows)).into_response()
    } else {
        let mut lines = vec!["health status index docs.count".to_owned()];
        for (name, idx) in indices.iter() {
            lines.push(format!("green  {}   {} {}", idx.status, name, idx.docs.len()));
        }
        lines.join("\n").into_response()
    }
}

async fn mock_aliases_get(State(st): State<MockEsState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let indices = st.indices.lock().unwrap();
    let mut map = serde_json::Map::new();
    for (name, idx) in indices.iter() {
        let mut a_map = serde_json::Map::new();
        for a in &idx.aliases {
            a_map.insert(a.clone(), json!({}));
        }
        map.insert(name.clone(), json!({ "aliases": a_map }));
    }
    Json(Value::Object(map)).into_response()
}

async fn mock_aliases_post(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let mut indices = st.indices.lock().unwrap();
    if let Some(actions) = body.get("actions").and_then(Value::as_array) {
        for act in actions {
            if let Some(add) = act.get("add") {
                if let (Some(idx), Some(alias)) = (
                    add.get("index").and_then(Value::as_str),
                    add.get("alias").and_then(Value::as_str),
                ) && let Some(entry) = indices.get_mut(idx)
                {
                    entry.aliases.insert(alias.to_owned());
                }
            } else if let Some(rem) = act.get("remove")
                && let (Some(idx), Some(alias)) = (
                    rem.get("index").and_then(Value::as_str),
                    rem.get("alias").and_then(Value::as_str),
                )
                && let Some(entry) = indices.get_mut(idx)
            {
                entry.aliases.remove(alias);
            }
        }
    }
    Json(json!({ "acknowledged": true })).into_response()
}

async fn mock_cat_shards(State(st): State<MockEsState>, headers: HeaderMap) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let indices = st.indices.lock().unwrap();
    let rows: Vec<Value> = indices
        .iter()
        .map(|(name, idx)| {
            json!({
                "index": name,
                "shard": "0",
                "prirep": "p",
                "state": "STARTED",
                "docs": idx.docs.len().to_string(),
                "store": "1024",
                "ip": "127.0.0.1",
                "node": "es-node-1"
            })
        })
        .collect();
    Json(Value::Array(rows)).into_response()
}

async fn mock_get_index(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path(index): Path<String>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let indices = st.indices.lock().unwrap();
    let Some(idx) = indices.get(&index) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "type": "index_not_found_exception", "reason": "no such index" } })),
        )
            .into_response();
    };
    let mut a_map = serde_json::Map::new();
    for a in &idx.aliases {
        a_map.insert(a.clone(), json!({}));
    }
    Json(json!({
        index: {
            "aliases": a_map,
            "mappings": idx.mappings,
            "settings": idx.settings,
        }
    }))
    .into_response()
}

async fn mock_put_index(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path(index): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let parsed = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&body).unwrap_or_else(|_| json!({}))
    };
    let mut indices = st.indices.lock().unwrap();
    indices.insert(
        index.clone(),
        MockIndex {
            status: "open".into(),
            settings: parsed.get("settings").cloned().unwrap_or_else(|| json!({})),
            mappings: parsed.get("mappings").cloned().unwrap_or_else(|| json!({})),
            aliases: BTreeSet::new(),
            docs: BTreeMap::new(),
        },
    );
    Json(json!({ "acknowledged": true, "shards_acknowledged": true, "index": index }))
        .into_response()
}

async fn mock_delete_index(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path(index): Path<String>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let mut indices = st.indices.lock().unwrap();
    if indices.remove(&index).is_some() {
        Json(json!({ "acknowledged": true })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "type": "index_not_found_exception", "reason": "no such index" } })),
        )
            .into_response()
    }
}

async fn mock_index_stats(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path(index): Path<String>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let indices = st.indices.lock().unwrap();
    let count = indices.get(&index).map(|i| i.docs.len()).unwrap_or(0);
    Json(json!({
        "_all": {
            "primaries": {
                "docs": { "count": count },
                "store": { "size_in_bytes": count * 256 }
            }
        }
    }))
    .into_response()
}

async fn mock_index_action(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path((index, action)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let mut indices = st.indices.lock().unwrap();
    let Some(idx) = indices.get_mut(&index) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "type": "index_not_found_exception", "reason": "no such index" } })),
        )
            .into_response();
    };
    match action.as_str() {
        "_close" => idx.status = "close".into(),
        "_open" => idx.status = "open".into(),
        _ => {}
    }
    Json(json!({ "acknowledged": true })).into_response()
}

async fn mock_search(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    index_opt: Option<Path<String>>,
    body: Bytes,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let req_index = index_opt.map(|Path(s)| s);
    if req_index.as_deref() == Some("trigger-secret-leak-check") {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": {
                    "type": "mock_leak_error",
                    "reason": format!("upstream failed using secret {TEST_ES_PASS}")
                }
            })),
        )
            .into_response();
    }

    let req_body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let with_profile = req_body
        .get("profile")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let indices = st.indices.lock().unwrap();
    let mut hits = Vec::new();
    for (idx_name, idx) in indices.iter() {
        if let Some(ref target) = req_index
            && target != "_all"
            && idx_name != target
        {
            continue;
        }
        for (doc_id, src) in &idx.docs {
            hits.push(json!({
                "_index": idx_name,
                "_id": doc_id,
                "_score": 1.0,
                "_source": src
            }));
        }
    }
    let total = hits.len();
    let mut out = json!({
        "took": 4,
        "timed_out": false,
        "hits": {
            "total": { "value": total, "relation": "eq" },
            "max_score": 1.0,
            "hits": hits
        }
    });
    if with_profile {
        out.as_object_mut()
            .unwrap()
            .insert("profile".into(), json!({ "shards": [] }));
    }
    Json(out).into_response()
}

async fn mock_put_doc(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path((index, doc_id)): Path<(String, String)>,
    Json(source): Json<Value>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let mut indices = st.indices.lock().unwrap();
    let entry = indices.entry(index.clone()).or_insert_with(|| MockIndex {
        status: "open".into(),
        settings: json!({}),
        mappings: json!({}),
        aliases: BTreeSet::new(),
        docs: BTreeMap::new(),
    });
    let created = entry.docs.insert(doc_id.clone(), source).is_none();
    Json(json!({
        "_index": index,
        "_id": doc_id,
        "_version": 1,
        "result": if created { "created" } else { "updated" }
    }))
    .into_response()
}

async fn mock_get_doc(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path((index, doc_id)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let indices = st.indices.lock().unwrap();
    if let Some(src) = indices.get(&index).and_then(|i| i.docs.get(&doc_id)) {
        Json(json!({
            "_index": index,
            "_id": doc_id,
            "found": true,
            "_source": src
        }))
        .into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "_index": index, "_id": doc_id, "found": false })),
        )
            .into_response()
    }
}

async fn mock_update_doc(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path((index, doc_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let mut indices = st.indices.lock().unwrap();
    let Some(doc) = indices.get_mut(&index).and_then(|i| i.docs.get_mut(&doc_id)) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": { "type": "document_missing_exception", "reason": "document missing" } })),
        )
            .into_response();
    };
    if let (Some(dst_obj), Some(patch_obj)) = (
        doc.as_object_mut(),
        body.get("doc").and_then(Value::as_object),
    ) {
        for (k, v) in patch_obj {
            dst_obj.insert(k.clone(), v.clone());
        }
    }
    Json(json!({ "_index": index, "_id": doc_id, "result": "updated" })).into_response()
}

async fn mock_delete_doc(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Path((index, doc_id)): Path<(String, String)>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let mut indices = st.indices.lock().unwrap();
    if indices
        .get_mut(&index)
        .and_then(|i| i.docs.remove(&doc_id))
        .is_some()
    {
        Json(json!({ "_index": index, "_id": doc_id, "result": "deleted" })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "_index": index, "_id": doc_id, "result": "not_found" })),
        )
            .into_response()
    }
}

async fn mock_analyze(
    State(st): State<MockEsState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(resp) = verify_basic_auth(&headers, &st) {
        return resp;
    }
    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
    let mut pos = 0u64;
    let mut offset = 0u64;
    let tokens: Vec<Value> = text
        .split_whitespace()
        .map(|w| {
            let start = offset;
            let end = offset + w.len() as u64;
            offset = end + 1;
            let p = pos;
            pos += 1;
            json!({
                "token": w.to_ascii_lowercase(),
                "start_offset": start,
                "end_offset": end,
                "type": "<ALPHANUM>",
                "position": p
            })
        })
        .collect();
    Json(json!({ "tokens": tokens })).into_response()
}

async fn start_mock_es_server() -> (String, MockEsState) {
    let state = MockEsState::default();
    {
        let mut indices = state.indices.lock().unwrap();
        let mut docs = BTreeMap::new();
        docs.insert(
            "ord-1".into(),
            json!({ "orderId": "ord-1", "status": "paid", "amount": 99 }),
        );
        indices.insert(
            "orders".into(),
            MockIndex {
                status: "open".into(),
                settings: json!({ "index": { "number_of_shards": "1", "number_of_replicas": "1" } }),
                mappings: json!({
                    "properties": {
                        "orderId": { "type": "keyword" },
                        "status": { "type": "keyword" },
                        "amount": { "type": "integer" }
                    }
                }),
                aliases: ["orders-active".into()].into_iter().collect(),
                docs,
            },
        );
    }

    let app = Router::new()
        .route("/", get(mock_root))
        .route("/_cluster/health", get(mock_cluster_health))
        .route("/_cluster/stats", get(mock_cluster_stats))
        .route("/_cat/nodes", get(mock_cat_nodes))
        .route("/_cat/indices", get(mock_cat_indices))
        .route("/_cat/shards", get(mock_cat_shards))
        .route("/_aliases", get(mock_aliases_get).post(mock_aliases_post))
        .route("/_search", post(mock_search))
        .route("/_analyze", post(mock_analyze))
        .route(
            "/{index}",
            get(mock_get_index).put(mock_put_index).delete(mock_delete_index),
        )
        .route("/{index}/_stats/{_metrics}", get(mock_index_stats))
        .route("/{index}/_search", post(mock_search))
        .route("/{index}/_analyze", post(mock_analyze))
        .route("/{index}/_doc/{doc_id}", put(mock_put_doc).get(mock_get_doc).delete(mock_delete_doc))
        .route("/{index}/_update/{doc_id}", post(mock_update_doc))
        .route("/{index}/{action}", post(mock_index_action))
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
async fn elasticsearch_ops_driver_rest_readonly_unified_policy_and_audit_e2e() {
    let (mock_es_endpoint, mock_state) = start_mock_es_server().await;

    let dir = std::env::temp_dir().join(format!(
        "astmora-ops-es-e2e-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let control_db = dir.join("control.db");

    let (access_key, es_asset_id) = {
        let store = ControlStore::open(&control_db, "ops-es.local").unwrap();
        let eng = ControlEngine::new(store);
        let (account, login) = eng
            .bootstrap_owner("admin", "secret123", 1_700_000_000)
            .unwrap();
        let asset = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Elasticsearch,
                "prod-es",
                "search-cluster",
                Some(&mock_es_endpoint),
                Some(9200),
                PortProtocol::Tcp,
                &[],
                &["search".to_owned()],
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
        ControlEngine::new(ControlStore::open(&control_db, "ops-es.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Driver Descriptor Registry includes `elasticsearch` under `search`
    let drivers: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/drivers"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let es_desc = drivers
        .iter()
        .find(|d| d["id"] == "elasticsearch")
        .expect("missing elasticsearch driver descriptor");
    assert_eq!(es_desc["category"], "search");
    assert_eq!(es_desc["defaultPort"], 9200);
    assert_eq!(es_desc["capabilities"]["supportsTunnel"], true);
    assert_eq!(es_desc["capabilities"]["supportsCredentialRef"], true);

    // 2. Configure ES asset & verify secrets are redacted in config view
    let cfg_resp: Value = http
        .put(format!("{base_url}/api/v1/ops/assets/{es_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({
            "elasticsearch": {
                "endpoint": mock_es_endpoint,
                "authType": "basic",
                "username": TEST_ES_USER,
                "password": TEST_ES_PASS,
                "defaultIndex": "orders",
                "tlsSkipVerify": true,
                "readOnly": false,
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_resp["elasticsearch"]["configured"], true);
    assert_eq!(cfg_resp["elasticsearch"]["hasPassword"], true);
    assert_eq!(cfg_resp["elasticsearch"]["username"], TEST_ES_USER);
    assert!(!cfg_resp.to_string().contains(TEST_ES_PASS));

    // 3. Test ES connection
    let test_resp: Value = http
        .post(format!("{base_url}/api/v1/ops/assets/{es_asset_id}/test"))
        .bearer_auth(&access_key)
        .json(&json!({ "kind": "elasticsearch" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_resp["ok"], true, "es test failed: {test_resp}");
    assert!(
        test_resp["version"]
            .as_str()
            .unwrap()
            .contains("Elasticsearch 8.15.0")
    );

    // 4. Workbench REST routes: overview, nodes, indices, shards, search, doc CRUD, analyze, cat, request
    let overview: Value = http
        .get(format!("{base_url}/api/v1/ops/es/{es_asset_id}/overview"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(overview["clusterName"], "prod-es");
    assert_eq!(overview["status"], "green");
    assert_eq!(overview["numberOfNodes"], 2);

    let nodes: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/es/{es_asset_id}/nodes"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["name"], "es-node-1");

    let indices: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/es/{es_asset_id}/indices"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(indices[0]["index"], "orders");
    assert_eq!(indices[0]["aliases"], json!(["orders-active"]));

    // Create index, inspect detail, close/open, alias, then delete
    let created_idx: Value = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/indices"))
        .bearer_auth(&access_key)
        .json(&json!({
            "index": "events-2026",
            "settings": { "number_of_shards": 1 },
            "mappings": { "properties": { "event": { "type": "keyword" } } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created_idx["acknowledged"], true);

    let detail: Value = http
        .get(format!("{base_url}/api/v1/ops/es/{es_asset_id}/indices/events-2026"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["index"], "events-2026");

    let close_res: Value = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/indices/events-2026/action"))
        .bearer_auth(&access_key)
        .json(&json!({ "action": "close" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(close_res["acknowledged"], true);

    let alias_res: Value = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/aliases"))
        .bearer_auth(&access_key)
        .json(&json!({
            "actions": [{ "add": { "index": "events-2026", "alias": "events-live" } }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alias_res["acknowledged"], true);

    let shards: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/es/{es_asset_id}/shards"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!shards.is_empty());

    // Doc CRUD: create -> get -> update -> search -> delete
    let idx_doc: Value = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/doc"))
        .bearer_auth(&access_key)
        .json(&json!({
            "index": "orders",
            "id": "ord-2",
            "source": { "orderId": "ord-2", "status": "pending", "amount": 250 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(idx_doc["result"], "created");

    let got_doc: Value = http
        .get(format!("{base_url}/api/v1/ops/es/{es_asset_id}/doc?index=orders&id=ord-2"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got_doc["_source"]["status"], "pending");

    let upd_doc: Value = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/doc/update"))
        .bearer_auth(&access_key)
        .json(&json!({
            "index": "orders",
            "id": "ord-2",
            "body": { "doc": { "status": "shipped" } }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(upd_doc["result"], "updated");

    let search_res: Value = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/search"))
        .bearer_auth(&access_key)
        .json(&json!({
            "index": "orders",
            "body": { "size": 10 },
            "profile": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_res["total"], 2);
    assert!(search_res.get("profile").is_some());

    let del_doc: Value = http
        .delete(format!("{base_url}/api/v1/ops/es/{es_asset_id}/doc?index=orders&id=ord-2"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_doc["result"], "deleted");

    let del_idx: Value = http
        .delete(format!("{base_url}/api/v1/ops/es/{es_asset_id}/indices/events-2026"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_idx["acknowledged"], true);

    let tokens: Vec<Value> = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/analyze"))
        .bearer_auth(&access_key)
        .json(&json!({ "analyzer": "standard", "text": "MoraLink Search" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[0]["token"], "moralink");

    let cat_indices: Value = http
        .get(format!("{base_url}/api/v1/ops/es/{es_asset_id}/cat/indices"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(cat_indices.is_array());

    let raw_resp: Value = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/request"))
        .bearer_auth(&access_key)
        .json(&json!({
            "method": "GET",
            "path": "/_cluster/health"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(raw_resp["statusCode"], 200);
    assert_eq!(raw_resp["bodyJson"]["cluster_name"], "prod-es");

    // 5. Read-only mode: read queries succeed, writes return 403
    let ro_cfg = http
        .put(format!("{base_url}/api/v1/ops/assets/{es_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({ "elasticsearch": { "readOnly": true } }))
        .send()
        .await
        .unwrap();
    assert!(ro_cfg.status().is_success());

    let ro_search = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/search"))
        .bearer_auth(&access_key)
        .json(&json!({ "index": "orders", "body": { "size": 5 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_search.status(), StatusCode::OK);

    let ro_exec_read: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "prod-es",
            "type": "es",
            "command": r#"POST /orders/_search {"size":5}"#
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ro_exec_read["status"], "executed");

    let ro_write_rest = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/indices"))
        .bearer_auth(&access_key)
        .json(&json!({ "index": "blocked-idx" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_write_rest.status(), StatusCode::FORBIDDEN);

    let ro_write_exec = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "prod-es",
            "type": "es",
            "command": "PUT /blocked-idx"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_write_exec.status(), StatusCode::FORBIDDEN);

    // Disable readOnly for unified exec policy tests
    http.put(format!("{base_url}/api/v1/ops/assets/{es_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({ "elasticsearch": { "readOnly": false } }))
        .send()
        .await
        .unwrap();

    // 6. Unified `/api/v1/ops/exec` under `--ai`
    for ro_cmd in [
        "health",
        "indices",
        r#"POST /orders/_search {"size":5}"#,
    ] {
        let resp: Value = http
            .post(format!("{base_url}/api/v1/ops/exec"))
            .bearer_auth(&access_key)
            .json(&json!({
                "asset": "prod-es",
                "type": "es",
                "command": ro_cmd,
                "ai": true,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["status"], "executed", "expected executed for `{ro_cmd}`: {resp}");
    }

    for bad_cmd in [
        "DELETE /*",
        "DELETE /logs-*",
        "POST /_all/_delete_by_query",
    ] {
        let resp: Value = http
            .post(format!("{base_url}/api/v1/ops/exec"))
            .bearer_auth(&access_key)
            .json(&json!({
                "asset": "prod-es",
                "type": "es",
                "command": bad_cmd,
                "ai": true,
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["status"], "policy_blocked", "expected policy_blocked for `{bad_cmd}`: {resp}");
    }

    let put_need: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "prod-es",
            "type": "es",
            "command": "PUT /new-orders",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(put_need["status"], "needs_authorization");
    let auth_cmd = put_need["authCommand"].as_str().unwrap();
    assert!(auth_cmd.contains("--type elasticsearch"), "unexpected authCommand: {auth_cmd}");

    // Add Allow rule `PUT /new-orders*`
    let pol_create = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "prod-es",
            "type": "elasticsearch",
            "effect": "allow",
            "pattern": "PUT /new-orders*",
            "note": "allow creating new-orders index"
        }))
        .send()
        .await
        .unwrap();
    assert!(pol_create.status().is_success());

    let put_ok: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "prod-es",
            "type": "es",
            "command": "PUT /new-orders",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(put_ok["status"], "executed", "PUT after allow failed: {put_ok}");

    // 7. Zero secret leakage in error responses
    let leak_resp = http
        .post(format!("{base_url}/api/v1/ops/es/{es_asset_id}/search"))
        .bearer_auth(&access_key)
        .json(&json!({
            "index": "trigger-secret-leak-check",
            "body": { "size": 1 }
        }))
        .send()
        .await
        .unwrap();
    assert!(!leak_resp.status().is_success());
    let leak_body = leak_resp.text().await.unwrap();
    assert!(
        !leak_body.contains(TEST_ES_PASS),
        "ES password leaked in error response: {leak_body}"
    );
    assert!(leak_body.contains("[REDACTED]"), "expected [REDACTED] in {leak_body}");

    // 8. Verify mock server received Basic auth, help endpoint, and audit logs
    assert!(mock_state.seen_auth_headers.lock().unwrap().len() >= 10);

    let help_es: Value = http
        .get(format!("{base_url}/api/v1/ops/help/es"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(help_es["ok"], true);
    assert_eq!(help_es["type"], "es");
    assert!(help_es["title"].as_str().unwrap().contains("Elasticsearch"));

    let audit_exec: Vec<Value> = http
        .get(format!("{base_url}/api/v1/audit?event=ops.exec.elasticsearch&limit=20"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        audit_exec.len() >= 4,
        "expected >= 4 ops.exec.elasticsearch audit rows, got {}",
        audit_exec.len()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

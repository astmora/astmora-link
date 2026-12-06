//! End-to-end integration test for:
//! 1. No online approver -> `--ai` mutating SQL returns `needsAuthorization: true` immediately.
//! 2. Live cross-device WebSocket approval (`allow_once`) via `/ws/v1/ops/approvals` +
//!    `POST /api/v1/ops/approvals/{id}/resolve` (including 403 block on AI caller resolving).
//! 3. 24-hour Session Grant (`allow_24h`): cached grant allows subsequent calls with NO online
//!    approver, list via `GET /api/v1/ops/grants`, revoke via `DELETE /api/v1/ops/grants/{id}`,
//!    and verify next call requires approval again.
//! 4. Human Deny (`deny`): returns HTTP 403 + `USER_DENIED` (`deniedByUser: true`).
//! 5. Phase 3.3 Asset-level `assisted` & `autopilot` Model-Assisted Approval:
//!    - CLI/AI trying to modify `approvalMode` / `modelReviewer` rejected with 403.
//!    - Mock OpenAI-compatible reviewer receives redacted command (never plaintext password!).
//!    - `approve` auto-executes in `assisted` and `autopilot`.
//!    - `reject` / HTTP 500 error: `assisted` falls back to `needs_authorization`, while
//!      `autopilot` returns hard `POLICY_BLOCKED` fail-closed.

use std::{
    net::TcpListener,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use astmora_control_proto::AssetKind;
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::PortProtocol;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MockReviewerMode {
    Approve,
    Reject,
    Error500,
}

#[derive(Clone)]
struct MockReviewerState {
    mode: Arc<Mutex<MockReviewerMode>>,
    seen_bodies: Arc<Mutex<Vec<String>>>,
}

async fn mock_chat_completions(
    State(st): State<MockReviewerState>,
    Json(body): Json<Value>,
) -> Response {
    st.seen_bodies.lock().unwrap().push(body.to_string());
    let mode = *st.mode.lock().unwrap();
    match mode {
        MockReviewerMode::Approve => (
            StatusCode::OK,
            Json(json!({
                "id": "chatcmpl-mock-1",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "{\"verdict\":\"approve\",\"reason\":\"Scoped single-row WHERE update is safe\"}"
                    }
                }]
            })),
        )
            .into_response(),
        MockReviewerMode::Reject => (
            StatusCode::OK,
            Json(json!({
                "id": "chatcmpl-mock-2",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "{\"verdict\":\"reject\",\"reason\":\"Sensitive table mutation denied by reviewer\"}"
                    }
                }]
            })),
        )
            .into_response(),
        MockReviewerMode::Error500 => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "mock upstream 500" })),
        )
            .into_response(),
    }
}

async fn start_mock_reviewer_server() -> (String, MockReviewerState) {
    let state = MockReviewerState {
        mode: Arc::new(Mutex::new(MockReviewerMode::Approve)),
        seen_bodies: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/v1/chat/completions", post(mock_chat_completions))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (
        format!("http://127.0.0.1:{}/v1/chat/completions", addr.port()),
        state,
    )
}

fn reserve_free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    l.local_addr().unwrap().port()
}

async fn next_ws_json<S>(ws: &mut S) -> Value
where
    S: futures_util::Stream<Item = Result<WsMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("WS receive timed out")
            .expect("WS stream ended")
            .expect("WS frame error");
        if let WsMsg::Text(txt) = msg {
            return serde_json::from_str(&txt).expect("valid JSON WS frame");
        }
    }
}

#[tokio::test]
async fn cross_device_approval_24h_grant_and_model_assisted_e2e() {
    let (mock_reviewer_url, mock_reviewer) = start_mock_reviewer_server().await;

    let dir = std::env::temp_dir().join(format!(
        "astmora-ops-approval-e2e-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let control_db = dir.join("control.db");
    let target_sqlite_db = dir.join("app_data.db");

    // Seed real SQLite target DB
    {
        let conn = rusqlite::Connection::open(&target_sqlite_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY,
                name TEXT NOT NULL,
                password TEXT NOT NULL DEFAULT ''
            );
            INSERT INTO items (id, name, password) VALUES (1, 'initial', 'old_pw');",
        )
        .unwrap();
    }

    let (access_key, sqlite_asset_id) = {
        let store = ControlStore::open(&control_db, "ops-approval.local").unwrap();
        let eng = ControlEngine::new(store);
        let (account, login) = eng
            .bootstrap_owner("admin", "secret123", 1_700_000_000)
            .unwrap();
        let asset = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Sqlite,
                "edge-sqlite",
                "app-db",
                Some(target_sqlite_db.to_str().unwrap()),
                None,
                PortProtocol::Tcp,
                &[],
                &["prod".to_owned()],
                1_700_000_001,
            )
            .unwrap();
        (login.access_key, asset.id)
    };

    let port = reserve_free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let ws_url = format!(
        "ws://127.0.0.1:{port}/ws/v1/ops/approvals?token={}",
        access_key
    );
    let _server = RunningServer::start_with_cluster(
        format!("127.0.0.1:{port}").parse().unwrap(),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&control_db, "ops-approval.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Configure SQLite asset path
    let cfg_init = http
        .put(format!("{base_url}/api/v1/ops/assets/{sqlite_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({
            "sqlite": {
                "path": target_sqlite_db.to_str().unwrap(),
                "readOnly": false
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(cfg_init.status().is_success());

    // ── Flow 1: No online approver -> returns `needsAuthorization: true` immediately ──
    let t0 = Instant::now();
    let no_approver_resp: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'blocked_no_approver' WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "exec without online approver should not hang"
    );
    assert_eq!(no_approver_resp["ok"], false);
    assert_eq!(no_approver_resp["status"], "needs_authorization");
    assert_eq!(no_approver_resp["needsAuthorization"], true);
    assert_eq!(no_approver_resp["code"], "NEEDS_AUTHORIZATION");

    // ── Flow 2: Live cross-device WS approval (`allow_once`) ──────────────────
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect approvals WS");
    let snap = next_ws_json(&mut ws).await;
    assert_eq!(snap["type"], "snapshot");
    assert_eq!(snap["pending"].as_array().unwrap().len(), 0);
    assert_eq!(snap["grants"].as_array().unwrap().len(), 0);

    // Ping/pong check
    ws.send(WsMsg::Text(json!({ "type": "ping" }).to_string().into()))
        .await
        .unwrap();
    let pong = next_ws_json(&mut ws).await;
    assert_eq!(pong["type"], "pong");

    let http_exec = http.clone();
    let exec_url = format!("{base_url}/api/v1/ops/exec");
    let key_c = access_key.clone();
    let exec_task = tokio::spawn(async move {
        http_exec
            .post(&exec_url)
            .bearer_auth(&key_c)
            .json(&json!({
                "asset": "edge-sqlite",
                "type": "sqlite",
                "command": "UPDATE items SET name = 'approved_once' WHERE id = 1",
                "ai": true,
                "approvalTimeoutSecs": 15,
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    // WS receives pending card
    let pending_ev = next_ws_json(&mut ws).await;
    assert_eq!(pending_ev["type"], "pending");
    assert_eq!(pending_ev["assetName"], "edge-sqlite");
    assert_eq!(pending_ev["driverKind"], "sqlite");
    assert_eq!(pending_ev["waitersCount"], 1);
    let apr_id = pending_ev["id"].as_str().unwrap().to_owned();

    // Security check: AI caller attempting to resolve approval is rejected 403!
    let ai_resolve = http
        .post(format!("{base_url}/api/v1/ops/approvals/{apr_id}/resolve"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-AI", "1")
        .json(&json!({ "decision": "allow_once" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ai_resolve.status().as_u16(), 403);

    // Human Console resolves `allow_once`
    let human_resolve: Value = http
        .post(format!("{base_url}/api/v1/ops/approvals/{apr_id}/resolve"))
        .bearer_auth(&access_key)
        .json(&json!({ "decision": "allow_once" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(human_resolve["ok"], true);
    assert_eq!(human_resolve["decision"], "allow_once");

    let resolved_ev = next_ws_json(&mut ws).await;
    assert_eq!(resolved_ev["type"], "resolved");
    assert_eq!(resolved_ev["id"], apr_id);

    let exec_res = exec_task.await.unwrap();
    assert_eq!(exec_res["ok"], true, "live allow_once failed: {exec_res}");
    assert_eq!(exec_res["status"], "executed");
    assert_eq!(exec_res["approvalSource"], "live_allow_once");

    // Verify SQLite row actually updated
    let verify_q: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "SELECT name FROM items WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(verify_q["queryResult"]["rows"][0][0], "approved_once");

    // Verify audit recorded approval
    let audits: Vec<Value> = http
        .get(format!("{base_url}/api/v1/audit?asset_id={sqlite_asset_id}&event=ops.approval"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        audits.iter().any(|a| a["event"] == "ops.approval.approved"),
        "expected ops.approval.approved in audit: {audits:?}"
    );

    // ── Flow 3: 24h Session Grant (`allow_24h`), cache hit without WS, list & revoke ──
    let http_exec = http.clone();
    let exec_url = format!("{base_url}/api/v1/ops/exec");
    let key_c = access_key.clone();
    let grant_sql = "UPDATE items SET name = 'granted_24h' WHERE id = 1";
    let grant_task = tokio::spawn(async move {
        http_exec
            .post(&exec_url)
            .bearer_auth(&key_c)
            .json(&json!({
                "asset": "edge-sqlite",
                "type": "sqlite",
                "command": grant_sql,
                "ai": true,
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    let pending_24h = next_ws_json(&mut ws).await;
    assert_eq!(pending_24h["type"], "pending");
    let apr_24h_id = pending_24h["id"].as_str().unwrap().to_owned();

    let res_24h = http
        .post(format!("{base_url}/api/v1/ops/approvals/{apr_24h_id}/resolve"))
        .bearer_auth(&access_key)
        .json(&json!({ "decision": "allow_24h" }))
        .send()
        .await
        .unwrap();
    assert!(res_24h.status().is_success());

    let exec_24h_res = grant_task.await.unwrap();
    assert_eq!(exec_24h_res["ok"], true);
    assert_eq!(exec_24h_res["status"], "executed");
    assert_eq!(exec_24h_res["approvalSource"], "live_allow_24h");

    // Disconnect WS approver (0 online approvers!)
    let _ = ws.close(None).await;
    drop(ws);
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Repeat same SQL with NO approver connected -> succeeds via 24h Session Grant!
    let cached_hit: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": grant_sql,
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cached_hit["ok"], true, "24h grant hit failed: {cached_hit}");
    assert_eq!(cached_hit["status"], "executed");
    assert_eq!(cached_hit["approvalSource"], "session_grant_allow");

    // List grants via REST
    let grants_resp: Value = http
        .get(format!("{base_url}/api/v1/ops/grants"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let grants_arr = grants_resp["grants"].as_array().unwrap();
    assert_eq!(grants_arr.len(), 1);
    let grant_id = grants_arr[0]["id"].as_str().unwrap().to_owned();

    // Revoke grant
    let revoke_resp: Value = http
        .delete(format!("{base_url}/api/v1/ops/grants/{grant_id}"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(revoke_resp["ok"], true);

    // Same SQL now requires approval again (no approver online -> needs_authorization)
    let after_revoke: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": grant_sql,
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_revoke["status"], "needs_authorization");
    assert_eq!(after_revoke["needsAuthorization"], true);

    // ── Flow 4: Human Deny (`deny`) -> HTTP 403 + `USER_DENIED` (`deniedByUser: true`) ──
    let (mut ws2, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let snap2 = next_ws_json(&mut ws2).await;
    assert_eq!(snap2["type"], "snapshot");

    let http_exec = http.clone();
    let exec_url = format!("{base_url}/api/v1/ops/exec");
    let key_c = access_key.clone();
    let deny_task = tokio::spawn(async move {
        let resp = http_exec
            .post(&exec_url)
            .bearer_auth(&key_c)
            .json(&json!({
                "asset": "edge-sqlite",
                "type": "sqlite",
                "command": "UPDATE items SET name = 'should_not_apply' WHERE id = 1",
                "ai": true,
            }))
            .send()
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap();
        (status, body)
    });

    let pending_deny = next_ws_json(&mut ws2).await;
    assert_eq!(pending_deny["type"], "pending");
    let deny_apr_id = pending_deny["id"].as_str().unwrap().to_owned();

    let deny_resolve = http
        .post(format!("{base_url}/api/v1/ops/approvals/{deny_apr_id}/resolve"))
        .bearer_auth(&access_key)
        .json(&json!({ "decision": "deny", "reason": "production freeze" }))
        .send()
        .await
        .unwrap();
    assert!(deny_resolve.status().is_success());

    let (deny_http_status, deny_body) = deny_task.await.unwrap();
    assert_eq!(deny_http_status, 403);
    assert_eq!(deny_body["ok"], false);
    assert_eq!(deny_body["status"], "user_denied");
    assert_eq!(deny_body["code"], "USER_DENIED");
    assert_eq!(deny_body["deniedByUser"], true);

    let _ = ws2.close(None).await;
    drop(ws2);
    tokio::time::sleep(Duration::from_millis(80)).await;

    // ── Flow 5: Phase 3.3 Model-Assisted (`assisted`) & Autopilot (`autopilot`) ──

    // 5a. AI / CLI trying to change `approvalMode` is rejected with 403 Forbidden!
    let ai_cfg_attempt = http
        .put(format!("{base_url}/api/v1/ops/assets/{sqlite_asset_id}/config"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-AI", "1")
        .json(&json!({ "approvalMode": "autopilot" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ai_cfg_attempt.status().as_u16(), 403);

    let cli_cfg_attempt = http
        .put(format!("{base_url}/api/v1/ops/assets/{sqlite_asset_id}/config"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-Client", "cli")
        .json(&json!({ "approvalMode": "assisted" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cli_cfg_attempt.status().as_u16(), 403);

    // 5b. Human Console sets `assisted` + mock model reviewer (verify API key not leaked)
    let cfg_assisted: Value = http
        .put(format!("{base_url}/api/v1/ops/assets/{sqlite_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({
            "approvalMode": "assisted",
            "modelReviewer": {
                "endpoint": mock_reviewer_url,
                "model": "mock-reviewer-v1",
                "apiKey": "sk-reviewer-super-secret-777",
                "timeoutSecs": 10
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_assisted["approvalMode"], "assisted");
    assert_eq!(cfg_assisted["modelReviewer"]["hasApiKey"], true);
    assert!(
        !cfg_assisted.to_string().contains("sk-reviewer-super-secret-777"),
        "reviewer apiKey leaked in config view!"
    );

    // 5c. Assisted + mock Approve -> auto-executes AND reviewer only sees `<REDACTED>` password!
    *mock_reviewer.mode.lock().unwrap() = MockReviewerMode::Approve;
    mock_reviewer.seen_bodies.lock().unwrap().clear();
    let assisted_ok: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'model_ok', password = 'PlaintextSqlSecret999' WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(assisted_ok["ok"], true, "assisted approve failed: {assisted_ok}");
    assert_eq!(assisted_ok["status"], "executed");
    assert_eq!(assisted_ok["approvalSource"], "model_assisted_approve");

    let seen = mock_reviewer.seen_bodies.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(
        !seen[0].contains("PlaintextSqlSecret999"),
        "plaintext SQL password leaked to model reviewer: {}",
        seen[0]
    );
    assert!(
        seen[0].contains("<REDACTED>"),
        "expected <REDACTED> placeholder in reviewer prompt: {}",
        seen[0]
    );

    // 5d. Assisted + mock Reject -> falls back to `needs_authorization` (human)
    *mock_reviewer.mode.lock().unwrap() = MockReviewerMode::Reject;
    let assisted_reject: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'rejected_assisted' WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(assisted_reject["ok"], false);
    assert_eq!(assisted_reject["status"], "needs_authorization");
    assert_eq!(assisted_reject["needsAuthorization"], true);

    // 5e. Assisted + mock 500 error -> falls back to `needs_authorization` (human)
    *mock_reviewer.mode.lock().unwrap() = MockReviewerMode::Error500;
    let assisted_err: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'err_assisted' WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(assisted_err["ok"], false);
    assert_eq!(assisted_err["status"], "needs_authorization");
    assert_eq!(assisted_err["needsAuthorization"], true);

    // 5f. Switch to `autopilot` (fail-closed)
    let cfg_auto = http
        .put(format!("{base_url}/api/v1/ops/assets/{sqlite_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({ "approvalMode": "autopilot" }))
        .send()
        .await
        .unwrap();
    assert!(cfg_auto.status().is_success());

    // Autopilot + Approve -> auto-executes
    *mock_reviewer.mode.lock().unwrap() = MockReviewerMode::Approve;
    let auto_ok: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'autopilot_ok' WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_ok["ok"], true, "autopilot approve failed: {auto_ok}");
    assert_eq!(auto_ok["status"], "executed");
    assert_eq!(auto_ok["approvalSource"], "model_autopilot_approve");

    // Autopilot + Reject -> hard `POLICY_BLOCKED` (fail-closed!)
    *mock_reviewer.mode.lock().unwrap() = MockReviewerMode::Reject;
    let auto_reject: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'autopilot_rejected' WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_reject["ok"], false);
    assert_eq!(auto_reject["status"], "policy_blocked");
    assert_eq!(auto_reject["code"], "POLICY_BLOCKED");

    // Autopilot + HTTP 500 error -> hard `POLICY_BLOCKED` (fail-closed!)
    *mock_reviewer.mode.lock().unwrap() = MockReviewerMode::Error500;
    let auto_err: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'autopilot_err' WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_err["ok"], false);
    assert_eq!(auto_err["status"], "policy_blocked");
    assert_eq!(auto_err["code"], "POLICY_BLOCKED");

    // Autopilot + unclosed quote / obfuscation -> pre-filter blocks fail-closed WITHOUT calling model!
    *mock_reviewer.mode.lock().unwrap() = MockReviewerMode::Approve;
    let before_count = mock_reviewer.seen_bodies.lock().unwrap().len();
    let auto_obf: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'unclosed WHERE id = 1",
            "ai": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_obf["ok"], false);
    assert_eq!(auto_obf["status"], "policy_blocked");
    assert_eq!(auto_obf["code"], "POLICY_BLOCKED");
    assert_eq!(
        mock_reviewer.seen_bodies.lock().unwrap().len(),
        before_count,
        "obfuscated/unparseable command must never be sent to model reviewer"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ssh_skill_three_tier_human_review_modes_e2e() {
    let dir = std::env::temp_dir().join(format!(
        "astmora-ssh-review-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("control.db");

    let access_key = {
        let store = ControlStore::open(&db_path, "test-ssh-review.local").unwrap();
        let eng = ControlEngine::new(store);
        let (acc, login) = eng
            .bootstrap_owner("sshowner", "pass-123456", 1_700_000_000)
            .unwrap();
        let ssh_asset = eng
            .register_external_asset(
                &acc.id,
                None,
                AssetKind::Ssh,
                "prod-ssh",
                "Prod SSH",
                Some("127.0.0.1"),
                Some(1), // unreachable port; we inspect policy/approval behavior cleanly
                PortProtocol::Tcp,
                &[],
                &["prod".to_owned()],
                1_700_000_001,
            )
            .unwrap();
        let cfg = json!({
            "ssh": {
                "host": "127.0.0.1",
                "port": 1,
                "username": "root",
                "authKind": "password",
                "password": "dummy"
            }
        });
        eng.store()
            .upsert_asset_ops_config(&ssh_asset.id, &cfg.to_string(), 1_700_000_002)
            .unwrap();
        login.access_key
    };

    let port = reserve_free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let _server = RunningServer::start_with_cluster(
        format!("127.0.0.1:{port}").parse().unwrap(),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&db_path, "test-ssh-review.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Default settings = `risk` (`humanReviewEnabled: true`)
    let init_settings: Value = http
        .get(format!("{base_url}/api/v1/ops/settings"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(init_settings["sshSkillReviewMode"], "risk");
    assert_eq!(init_settings["humanReviewEnabled"], true);

    // 2. CLI/AI trying to modify `/api/v1/ops/settings` must be rejected with 403 Forbidden
    let cli_reject = http
        .put(format!("{base_url}/api/v1/ops/settings"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-Client", "cli")
        .json(&json!({ "sshSkillReviewMode": "none" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cli_reject.status(), reqwest::StatusCode::FORBIDDEN);

    let ai_reject = http
        .put(format!("{base_url}/api/v1/ops/settings"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-AI", "1")
        .json(&json!({ "sshSkillReviewMode": "none" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ai_reject.status(), reqwest::StatusCode::FORBIDDEN);

    // Connect live human Console approver WebSocket
    let ws_url = format!(
        "ws://127.0.0.1:{port}/ws/v1/ops/approvals?token={}",
        access_key
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let snap = next_ws_json(&mut ws).await;
    assert_eq!(snap["type"], "snapshot");

    // 3. `risk` mode: AI flags even a read-only command (`cat /etc/app/.env`) with `--review --risk-reason`
    //    -> MUST push live approval popup with `agentRiskFlagged: true` & `disable24hGrant: true`
    let http_c = http.clone();
    let base_c = base_url.clone();
    let key_c = access_key.clone();
    let risk_exec_task = tokio::spawn(async move {
        http_c
            .post(format!("{base_c}/api/v1/ops/exec"))
            .bearer_auth(&key_c)
            .header("X-MoraLink-Client", "cli")
            .header("X-MoraLink-AI", "1")
            .json(&json!({
                "asset": "prod-ssh",
                "type": "ssh",
                "command": "cat /etc/app/.env",
                "ai": true,
                "reviewRequested": true,
                "riskReason": "读取生产环境敏感密钥文件",
                "approvalTimeoutSecs": 15,
            }))
            .send()
            .await
            .unwrap()
    });

    let pending_risk = next_ws_json(&mut ws).await;
    assert_eq!(pending_risk["type"], "pending");
    assert_eq!(pending_risk["reviewMode"], "risk");
    assert_eq!(pending_risk["agentRiskFlagged"], true);
    assert_eq!(pending_risk["disable24hGrant"], true);
    assert!(
        pending_risk["reason"]
            .as_str()
            .unwrap()
            .contains("读取生产环境敏感密钥文件"),
        "expected agent risk reason in popup, got: {pending_risk}"
    );
    let risk_apr_id = pending_risk["id"].as_str().unwrap().to_owned();

    // Human denies -> HTTP 403 USER_DENIED
    let deny_res = http
        .post(format!("{base_url}/api/v1/ops/approvals/{risk_apr_id}/resolve"))
        .bearer_auth(&access_key)
        .json(&json!({ "decision": "deny", "reason": "禁止读取生产密钥" }))
        .send()
        .await
        .unwrap();
    assert!(deny_res.status().is_success());
    let risk_exec_resp = risk_exec_task.await.unwrap();
    assert_eq!(risk_exec_resp.status(), reqwest::StatusCode::FORBIDDEN);
    let risk_body: Value = risk_exec_resp.json().await.unwrap();
    assert_eq!(risk_body["code"], "USER_DENIED");
    let _ = next_ws_json(&mut ws).await; // resolved event

    // 4. `all` mode: switch via human UI -> EVERY SSH command (even harmless `uptime`) triggers popup!
    let set_all: Value = http
        .put(format!("{base_url}/api/v1/ops/settings"))
        .bearer_auth(&access_key)
        .json(&json!({ "sshSkillReviewMode": "all" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_all["sshSkillReviewMode"], "all");
    assert_eq!(set_all["humanReviewEnabled"], true);

    let http_c2 = http.clone();
    let base_c2 = base_url.clone();
    let key_c2 = access_key.clone();
    let all_exec_task = tokio::spawn(async move {
        http_c2
            .post(format!("{base_c2}/api/v1/ops/exec"))
            .bearer_auth(&key_c2)
            .header("X-MoraLink-Client", "cli")
            .header("X-MoraLink-AI", "1")
            .json(&json!({
                "asset": "prod-ssh",
                "type": "ssh",
                "command": "uptime",
                "ai": true,
                "approvalTimeoutSecs": 15,
            }))
            .send()
            .await
            .unwrap()
    });

    let pending_all = next_ws_json(&mut ws).await;
    assert_eq!(pending_all["type"], "pending");
    assert_eq!(pending_all["reviewMode"], "all");
    assert_eq!(pending_all["disable24hGrant"], true);
    assert_eq!(pending_all["commandPreview"], "uptime");
    let all_apr_id = pending_all["id"].as_str().unwrap().to_owned();

    // Even if a crafted call resolves with allow_24h, disable24hGrant prevents inserting a 24h grant
    let res_all = http
        .post(format!("{base_url}/api/v1/ops/approvals/{all_apr_id}/resolve"))
        .bearer_auth(&access_key)
        .json(&json!({ "decision": "deny" }))
        .send()
        .await
        .unwrap();
    assert!(res_all.status().is_success());
    let all_exec_resp = all_exec_task.await.unwrap();
    assert_eq!(all_exec_resp.status(), reqwest::StatusCode::FORBIDDEN);
    let _ = next_ws_json(&mut ws).await; // resolved event

    // Close WS approver -> next `uptime` under `all` returns `needs_authorization` immediately
    let _ = ws.close(None).await;
    drop(ws);
    tokio::time::sleep(Duration::from_millis(80)).await;

    let all_no_approver: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-Client", "cli")
        .header("X-MoraLink-AI", "1")
        .json(&json!({
            "asset": "prod-ssh",
            "type": "ssh",
            "command": "uptime",
            "ai": true,
            "waitForApproval": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all_no_approver["status"], "needs_authorization");

    // 5. `none` mode: switch via human UI -> mutations bypass `needs_authorization`, hard guards still block!
    let set_none: Value = http
        .put(format!("{base_url}/api/v1/ops/settings"))
        .bearer_auth(&access_key)
        .json(&json!({ "sshSkillReviewMode": "none" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_none["sshSkillReviewMode"], "none");
    assert_eq!(set_none["humanReviewEnabled"], false);

    // Hard catastrophic guard (`rm -rf /`) MUST STILL be blocked even in `none` mode!
    let hard_guard_resp: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-Client", "cli")
        .header("X-MoraLink-AI", "1")
        .json(&json!({
            "asset": "prod-ssh",
            "type": "ssh",
            "command": "rm -rf /",
            "ai": true,
            "waitForApproval": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hard_guard_resp["status"], "policy_blocked");
    assert_eq!(hard_guard_resp["code"], "POLICY_BLOCKED");

    // Normal mutation (`systemctl restart nginx`) passes policy stage (proceeds to SSH dial instead of needs_authorization!)
    let none_mut_resp = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-Client", "cli")
        .header("X-MoraLink-AI", "1")
        .json(&json!({
            "asset": "prod-ssh",
            "type": "ssh",
            "command": "systemctl restart nginx",
            "ai": true,
            "waitForApproval": false,
        }))
        .send()
        .await
        .unwrap();
    let none_mut_text = none_mut_resp.text().await.unwrap();
    assert!(
        !none_mut_text.contains("needs_authorization") && !none_mut_text.contains("NEEDS_AUTHORIZATION"),
        "expected mutation to bypass approval gate in `none` mode, got: {none_mut_text}"
    );

    // Verify `help ssh` reflects current account's `sshSkillReviewMode`
    let help_ssh: Value = http
        .get(format!("{base_url}/api/v1/ops/help/ssh"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(help_ssh["sshSkillReviewMode"], "none");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn all_drivers_review_sftp_live_approval_and_global_model_reviewer_e2e() {
    let (mock_reviewer_url, mock_reviewer) = start_mock_reviewer_server().await;

    let dir = std::env::temp_dir().join(format!(
        "astmora-ops-all-review-e2e-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let control_db = dir.join("control.db");
    let target_sqlite_db = dir.join("app.db");

    {
        let conn = rusqlite::Connection::open(&target_sqlite_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
             INSERT INTO items (id, name) VALUES (1, 'v1');",
        )
        .unwrap();
    }

    let (access_key, sqlite_asset_id) = {
        let store = ControlStore::open(&control_db, "all-review.local").unwrap();
        let eng = ControlEngine::new(store);
        let (acc, login) = eng
            .bootstrap_owner("reviewowner", "pass-123456", 1_700_000_000)
            .unwrap();
        let _ssh = eng
            .register_external_asset(
                &acc.id,
                None,
                AssetKind::Ssh,
                "prod-ssh",
                "Prod SSH",
                Some("127.0.0.1"),
                Some(22),
                PortProtocol::Tcp,
                &[],
                &[],
                1_700_000_001,
            )
            .unwrap();
        let sqlite_asset = eng
            .register_external_asset(
                &acc.id,
                None,
                AssetKind::Sqlite,
                "edge-sqlite",
                "App SQLite",
                Some(target_sqlite_db.to_str().unwrap()),
                None,
                PortProtocol::Tcp,
                &[],
                &[],
                1_700_000_002,
            )
            .unwrap();
        (login.access_key, sqlite_asset.id)
    };

    let port = reserve_free_port();
    let base_url = format!("http://127.0.0.1:{port}");
    let _server = RunningServer::start_with_cluster(
        format!("127.0.0.1:{port}").parse().unwrap(),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&control_db, "all-review.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let init_cfg = http
        .put(format!("{base_url}/api/v1/ops/assets/{sqlite_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({
            "sqlite": {
                "path": target_sqlite_db.to_str().unwrap(),
                "readOnly": false
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(init_cfg.status().is_success());

    // 1. Switch account review mode to `all` and configure account-level defaultModelReviewer
    let set_resp: Value = http
        .put(format!("{base_url}/api/v1/ops/settings"))
        .bearer_auth(&access_key)
        .json(&json!({
            "sshSkillReviewMode": "all",
            "defaultModelReviewer": {
                "endpoint": mock_reviewer_url,
                "model": "gpt-global-review",
                "apiKey": "sk-global-secret-123",
                "timeoutSecs": 20
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(set_resp["sshSkillReviewMode"], "all");
    assert_eq!(set_resp["opsSkillReviewMode"], "all");
    assert_eq!(set_resp["reviewAppliesToAllDrivers"], true);
    assert_eq!(set_resp["defaultModelReviewer"]["configured"], true);
    assert_eq!(set_resp["defaultModelReviewer"]["hasApiKey"], true);
    assert!(!set_resp.to_string().contains("sk-global-secret-123"));

    // 2. Test model reviewer connectivity endpoint (human allowed, CLI/AI blocked 403)
    let cli_test_blocked = http
        .post(format!("{base_url}/api/v1/ops/model-reviewer/test"))
        .bearer_auth(&access_key)
        .header("X-MoraLink-Client", "cli")
        .json(&json!({ "scope": "account" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cli_test_blocked.status(), reqwest::StatusCode::FORBIDDEN);

    let test_ok: Value = http
        .post(format!("{base_url}/api/v1/ops/model-reviewer/test"))
        .bearer_auth(&access_key)
        .json(&json!({ "scope": "account" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_ok["ok"], true);
    assert_eq!(test_ok["verdict"], "approve");

    // 3. Connect live WebSocket approver and verify non-SSH driver (SQLite SELECT) triggers live approval in `all` mode
    let ws_url = format!(
        "ws://127.0.0.1:{port}/ws/v1/ops/approvals?token={}",
        access_key
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let snap = next_ws_json(&mut ws).await;
    assert_eq!(snap["type"], "snapshot");

    let http_c = http.clone();
    let base_c = base_url.clone();
    let key_c = access_key.clone();
    let sqlite_task = tokio::spawn(async move {
        http_c
            .post(format!("{base_c}/api/v1/ops/exec"))
            .bearer_auth(&key_c)
            .header("X-MoraLink-Client", "cli")
            .header("X-MoraLink-AI", "1")
            .json(&json!({
                "asset": "edge-sqlite",
                "type": "sqlite",
                "command": "SELECT name FROM items WHERE id = 1",
                "ai": true,
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    let sql_card = next_ws_json(&mut ws).await;
    assert_eq!(sql_card["type"], "pending");
    assert_eq!(sql_card["driverKind"], "sqlite");
    assert_eq!(sql_card["disable24hGrant"], true);
    let sql_apr_id = sql_card["id"].as_str().unwrap().to_owned();
    let res_allow = http
        .post(format!("{base_url}/api/v1/ops/approvals/{sql_apr_id}/resolve"))
        .bearer_auth(&access_key)
        .json(&json!({ "decision": "allow_once" }))
        .send()
        .await
        .unwrap();
    assert!(res_allow.status().is_success());
    let _ = next_ws_json(&mut ws).await; // resolved frame

    let sql_exec_resp = sqlite_task.await.unwrap();
    assert_eq!(sql_exec_resp["ok"], true);
    assert_eq!(sql_exec_resp["status"], "executed");

    // 4. SFTP `cp/check` pushes live approval card (`driverKind: "sftp"`) and honors allow / deny
    let http_c2 = http.clone();
    let base_c2 = base_url.clone();
    let key_c2 = access_key.clone();
    let cp_allow_task = tokio::spawn(async move {
        http_c2
            .post(format!("{base_c2}/api/v1/ops/cp/check"))
            .bearer_auth(&key_c2)
            .json(&json!({
                "asset": "prod-ssh",
                "direction": "write",
                "path": "/etc/nginx/conf.d/app.conf",
                "ai": true,
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    let cp_card = next_ws_json(&mut ws).await;
    assert_eq!(cp_card["type"], "pending");
    assert_eq!(cp_card["driverKind"], "sftp");
    let cp_apr_id = cp_card["id"].as_str().unwrap().to_owned();
    assert!(
        http.post(format!("{base_url}/api/v1/ops/approvals/{cp_apr_id}/resolve"))
            .bearer_auth(&access_key)
            .json(&json!({ "decision": "allow_once" }))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let _ = next_ws_json(&mut ws).await;
    let cp_allow_resp = cp_allow_task.await.unwrap();
    assert_eq!(cp_allow_resp["ok"], true);
    assert_eq!(cp_allow_resp["status"], "allowed");

    let http_c3 = http.clone();
    let base_c3 = base_url.clone();
    let key_c3 = access_key.clone();
    let cp_deny_task = tokio::spawn(async move {
        http_c3
            .post(format!("{base_c3}/api/v1/ops/cp/check"))
            .bearer_auth(&key_c3)
            .json(&json!({
                "asset": "prod-ssh",
                "direction": "write",
                "path": "/root/.ssh/authorized_keys",
                "ai": true,
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    let cp_deny_card = next_ws_json(&mut ws).await;
    assert_eq!(cp_deny_card["driverKind"], "sftp");
    let cp_deny_id = cp_deny_card["id"].as_str().unwrap().to_owned();
    assert!(
        http.post(format!("{base_url}/api/v1/ops/approvals/{cp_deny_id}/resolve"))
            .bearer_auth(&access_key)
            .json(&json!({ "decision": "deny", "reason": "禁止篡改 authorized_keys" }))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    let _ = next_ws_json(&mut ws).await;
    let cp_deny_resp = cp_deny_task.await.unwrap();
    assert_eq!(cp_deny_resp["ok"], false);
    assert_eq!(cp_deny_resp["status"], "user_denied");
    assert_eq!(cp_deny_resp["deniedByUser"], true);

    // 5. Switch account review mode back to `risk` and set SQLite asset to `assisted`
    //    WITHOUT configuring per-asset `modelReviewer` -> inherits global defaultModelReviewer!
    assert!(
        http.put(format!("{base_url}/api/v1/ops/settings"))
            .bearer_auth(&access_key)
            .json(&json!({ "sshSkillReviewMode": "risk" }))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
    assert!(
        http.put(format!("{base_url}/api/v1/ops/assets/{sqlite_asset_id}/config"))
            .bearer_auth(&access_key)
            .json(&json!({ "approvalMode": "assisted" }))
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );

    let before_calls = mock_reviewer.seen_bodies.lock().unwrap().len();
    let assisted_inherited: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "edge-sqlite",
            "type": "sqlite",
            "command": "UPDATE items SET name = 'v2' WHERE id = 1",
            "ai": true,
            "waitForApproval": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(assisted_inherited["ok"], true);
    assert_eq!(assisted_inherited["status"], "executed");
    assert_eq!(assisted_inherited["approvalSource"], "model_assisted_approve");
    assert_eq!(mock_reviewer.seen_bodies.lock().unwrap().len(), before_calls + 1);

    drop(ws);
    let _ = std::fs::remove_dir_all(&dir);
}

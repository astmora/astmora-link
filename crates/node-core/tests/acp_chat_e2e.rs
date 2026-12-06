//! End-to-End Integration Tests for Local ACP Scanner & Streaming AI Chat Panel Backend.

use astmora_acp::{AcpAgentSpec, AcpCatalog, AcpTransport};
use astmora_identity::NodeKeypair;
use astmora_node_core::{SupervisorCmd, UnifiedDesktopState, build_unified_desktop_router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

#[cfg(unix)]
fn make_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).expect("write script");
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn local_acp_scan_probe_streaming_chat_and_session_lifecycle_e2e() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "moralink-acp-chat-e2e-{}",
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // Create a mock ACP stdio server speaking standard JSON-RPC 2.0 ACP v1.
    let mock_script = tmp_dir.join("mock-acp-agent.py");
    make_executable(
        &mock_script,
        r#"#!/usr/bin/env python3
import json, sys

session_id = "mock-acp-sess-42"
turn = 0

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "promptCapabilities": {"image": False},
                    "sessionCapabilities": {"close": {}}
                }
            }
        })
    elif method == "session/new":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "sessionId": session_id,
                "modes": {
                    "currentModeId": "auto",
                    "availableModes": [
                        {"id": "read-only", "name": "只读"},
                        {"id": "auto", "name": "自动"}
                    ]
                },
                "configOptions": [
                    {
                        "id": "model",
                        "category": "model",
                        "currentValue": "mock-pro",
                        "options": [
                            {"value": "mock-pro", "name": "Mock Pro"},
                            {"value": "mock-fast", "name": "Mock Fast"}
                        ]
                    }
                ]
            }
        })
    elif method == "session/set_mode" or method == "session/set_config_option" or method == "session/close":
        send({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif method == "session/prompt":
        turn += 1
        text = params["prompt"][0]["text"]
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_thought_chunk",
                    "content": {"type": "text", "text": f"plan-turn-{turn}"}
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": f"call-{turn}",
                    "name": "moralink.status",
                    "title": "Check online assets",
                    "rawInput": {"target": "home-server"},
                    "status": "in_progress"
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": f"call-{turn}",
                    "status": "completed",
                    "rawOutput": "9 nodes online"
                }
            }
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"reply#{turn}: {text}"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
    );

    let keys = Arc::new(NodeKeypair::generate());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    let local_base = format!("http://{local_addr}");
    let (sup_tx, _sup_rx) = mpsc::unbounded_channel::<SupervisorCmd>();

    let state = UnifiedDesktopState::new(
        tmp_dir.clone(),
        keys,
        local_addr.port(),
        Some(16890),
        true,
        sup_tx,
        None,
    );
    let local_token = state.token.clone();

    let router = build_unified_desktop_router(state.clone());
    let http_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Unauthorized requests must be rejected with 401.
    let unauth = client
        .get(format!("{local_base}/api/local/acp/agents"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. Status advertises `acp_supported: true` and live scanned count.
    let status: Value = client
        .get(format!("{local_base}/api/local/status"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["acp_supported"], true);
    assert!(status["acp_available_count"].is_number());

    // 3. Real local ACP scan works and returns built-in catalog metadata.
    let scan_resp: Value = client
        .post(format!("{local_base}/api/local/acp/scan"))
        .bearer_auth(&local_token)
        .json(&json!({ "probe": false, "force": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(scan_resp["ok"], true);
    assert!(scan_resp["total_count"].as_u64().unwrap() >= 3);

    // 4. Inject mock ACP agent into runtime catalog and probe live capabilities over HTTP.
    state
        .acp_chat
        .runtime
        .replace_catalog(AcpCatalog::new(vec![AcpAgentSpec {
            id: "mock".into(),
            name: "Mock ACP".into(),
            program: Some(mock_script),
            args: Vec::new(),
            env: HashMap::new(),
            handshake_timeout: Duration::from_secs(10),
            default_modes: Vec::new(),
            transport: AcpTransport::AcpStdio,
            source: "custom_config".into(),
        }]));

    let probed = state
        .acp_chat
        .runtime
        .probe_agent("mock", &tmp_dir)
        .await
        .expect("probe mock agent");
    assert!(probed.available);
    assert!(probed.probed);
    let model_ids: Vec<&str> = probed.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(model_ids, vec!["mock-pro", "mock-fast"]);

    // 5. Connect bidirectional streaming WebSocket `/ws/local/acp/chat` and run 2 turns!
    let ws_url = format!("ws://{local_addr}/ws/local/acp/chat?token={local_token}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();

    // First frame must be `ready`.
    let ready_raw = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ready_val: Value = serde_json::from_str(ready_raw.to_text().unwrap()).unwrap();
    assert_eq!(ready_val["type"], "ready");

    // Send turn 1 with MoraLink assets context summary.
    ws.send(Message::Text(
        json!({
            "type": "send",
            "acp_agent": "mock",
            "prompt": "check fleet",
            "cwd": tmp_dir.to_string_lossy(),
            "model": "mock-pro",
            "context_summary": "home-server online 100.64.0.1"
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let mut session_id = String::new();
    let mut saw_thinking = false;
    let mut saw_tool_start = false;
    let mut saw_tool_finish = false;
    let mut answer_acc = String::new();
    let mut turn1_done = Value::Null;

    for _ in 0..30 {
        let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let val: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        match val["type"].as_str().unwrap_or("") {
            "turn_started" => {
                session_id = val["session_id"].as_str().unwrap().to_string();
            }
            "thinking_delta" => {
                if val["delta"].as_str().unwrap_or("").contains("plan-turn-1") {
                    saw_thinking = true;
                }
            }
            "tool_started" => {
                assert_eq!(val["name"], "moralink.status");
                saw_tool_start = true;
            }
            "tool_finished" => {
                assert_eq!(val["ok"], true);
                assert_eq!(val["output"], "9 nodes online");
                saw_tool_finish = true;
            }
            "answer_delta" => {
                answer_acc.push_str(val["delta"].as_str().unwrap_or(""));
            }
            "turn_done" => {
                turn1_done = val;
                break;
            }
            "turn_error" => panic!("unexpected turn_error: {val}"),
            _ => {}
        }
    }

    assert!(!session_id.is_empty());
    assert!(saw_thinking, "expected thinking_delta");
    assert!(saw_tool_start, "expected tool_started");
    assert!(saw_tool_finish, "expected tool_finished");
    assert!(answer_acc.contains("home-server online 100.64.0.1"));
    assert!(answer_acc.contains("check fleet"));
    assert_eq!(turn1_done["reused_session"], false);
    assert_eq!(turn1_done["acp_session_id"], "mock-acp-sess-42");

    // Turn 2 on same `session_id` must reuse live pooled ACP subprocess without re-sending bootstrap context.
    ws.send(Message::Text(
        json!({
            "type": "send",
            "session_id": session_id,
            "acp_agent": "mock",
            "prompt": "follow up",
            "cwd": tmp_dir.to_string_lossy(),
            "context_summary": "SHOULD_NOT_REPEAT"
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let mut turn2_done = Value::Null;
    for _ in 0..30 {
        let msg = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let val: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if val["type"] == "turn_done" {
            turn2_done = val;
            break;
        }
        if val["type"] == "turn_error" {
            panic!("unexpected turn2 error: {val}");
        }
    }
    assert_eq!(turn2_done["reused_session"], true);
    assert_eq!(turn2_done["content"], "reply#2: follow up");
    assert_eq!(turn2_done["active_pool_count"], 1);

    // 5.5 Release all pooled local ACP processes via POST /api/local/acp/close-all.
    let close_all_resp: Value = client
        .post(format!("{local_base}/api/local/acp/close-all"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(close_all_resp["ok"], true);
    assert_eq!(close_all_resp["released"], 1);
    assert_eq!(close_all_resp["active_pool_count"], 0);

    // 6. Verify persisted session history on disk & HTTP GET/DELETE endpoints.
    let get_sess: Value = client
        .get(format!("{local_base}/api/local/acp/sessions/{session_id}"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(get_sess["ok"], true);
    assert_eq!(get_sess["session"]["messages"].as_array().unwrap().len(), 4);
    assert!(tmp_dir.join("acp-chats.json").is_file());

    let del_sess: Value = client
        .delete(format!("{local_base}/api/local/acp/sessions/{session_id}"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_sess["ok"], true);
    assert_eq!(del_sess["deleted"], true);

    let gone = client
        .get(format!("{local_base}/api/local/acp/sessions/{session_id}"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), reqwest::StatusCode::NOT_FOUND);

    state.acp_chat.shutdown().await;
    http_task.abort();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

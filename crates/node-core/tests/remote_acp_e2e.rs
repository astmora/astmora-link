//! End-to-End Integration Tests for Remote ACP over Link Control Plane (`/api/v1/assets`,
//! `/api/v1/assets/{id}/acp/*`, and `/ws/v1/assets/{id}/acp`) with Dual-Lock policy enforcement.

use astmora_acp::{AcpAgentSpec, AcpCatalog, AcpRuntime, AcpTransport};
use astmora_control_proto::{
    AccessKeyKind, AssetKind, JoinNodeRequest, LoginRequest, Platform,
};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{
    Capability, CapabilitySet, InboundMode, LocalSovereigntyPolicy, NodeKeypair,
};
use astmora_node_core::{
    ActionRegistry, HttpControlClient, NodeConfig, NodeRuntime, SupervisorCmd, UnifiedDesktopState,
    build_unified_desktop_router,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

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
async fn remote_acp_discovery_probe_streaming_turn_close_and_policy_e2e() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "moralink-remote-acp-e2e-{}",
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let mock_script = tmp_dir.join("mock-remote-acp.py");
    make_executable(
        &mock_script,
        r#"#!/usr/bin/env python3
import json, sys

session_id = "remote-acp-sess-7"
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
                    "content": {"type": "text", "text": f"remote-think-{turn}"}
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
                    "toolCallId": f"rcall-{turn}",
                    "name": "bash",
                    "title": "uname -a",
                    "rawInput": {"command": "uname -a"},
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
                    "toolCallId": f"rcall-{turn}",
                    "status": "completed",
                    "rawOutput": "Linux remote-node"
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
                    "content": {"type": "text", "text": f"remote-turn#{turn}: {text}"}
                }
            }
        })
        send({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "end_turn"}})
"#,
    );

    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.remote.acp.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _boot) = engine
        .bootstrap_owner("alice", "pass-remote-acp", now)
        .unwrap();
    let (_, join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &account.id,
            "acp-join",
            None,
            None,
            &Capability::all(),
            Some(10),
            None,
            now,
        )
        .unwrap();
    let (_, observe_only_key) = engine
        .create_access_key(
            AccessKeyKind::Share,
            &account.id,
            "observe-only",
            None,
            None,
            &CapabilitySet::from_iter([Capability::Observe]),
            None,
            None,
            now,
        )
        .unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        None,
        vec![],
        engine,
    )
    .await
    .unwrap();
    let server_url = format!("http://{}", server.http_addr);
    let http = HttpControlClient::new(&server_url);
    let raw_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();

    let login = http
        .login(&LoginRequest {
            username: "alice".into(),
            password: "pass-remote-acp".into(),
            label: "acp-ctl".into(),
        })
        .await
        .unwrap();

    let node_keys = Arc::new(NodeKeypair::generate());
    let actions = ActionRegistry::with_defaults(node_keys.node_id(), "Dev-Workstation".into());
    let joined = http
        .join_node(&JoinNodeRequest {
            join_key,
            ed25519_pub: node_keys.ed25519_public(),
            x25519_pub: node_keys.x25519_public(),
            name: "Dev-Workstation".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Desktop,
            actions: actions.specs(),
        })
        .await
        .unwrap();

    let custom_acp = AcpRuntime::new(AcpCatalog::new(vec![AcpAgentSpec {
        id: "mock".into(),
        name: "Mock Remote ACP".into(),
        program: Some(mock_script),
        args: Vec::new(),
        env: HashMap::new(),
        handshake_timeout: Duration::from_secs(10),
        default_modes: Vec::new(),
        transport: AcpTransport::AcpStdio,
        source: "custom_config".into(),
    }]));

    let node_policy = LocalSovereigntyPolicy {
        inbound_mode: InboundMode::Unattended,
        managed_only: true,
        allow_ai_agent: true,
        agent_virtual_only: false,
        allowed_caps: Capability::all(),
        allowed_targets: None,
        allowed_actions: None,
    };

    let node = NodeRuntime::start_with_servers_and_acp(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "Dev-Workstation".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: None,
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: false,
            policy: node_policy,
            heartbeat_secs: 25,
            udp_socket: None,
            system_dns: false,
        },
        vec![server_url.clone()],
        node_keys,
        actions,
        None,
        None,
        Some(custom_acp.clone()),
    )
    .await
    .unwrap();

    // Wait briefly for initial heartbeat to register live `acp_agents` on the control plane.
    let mut discovered_assets = Vec::new();
    for _ in 0..20 {
        discovered_assets = http.list_assets(&login.access_key).await.unwrap();
        if discovered_assets
            .iter()
            .any(|a| a.id == joined.primary_asset_id && !a.acp_agents.is_empty())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let dev_asset = discovered_assets
        .iter()
        .find(|a| a.id == joined.primary_asset_id)
        .expect("dev workstation asset");
    assert!(dev_asset.online);
    assert_eq!(dev_asset.acp_agents.len(), 1);
    assert_eq!(dev_asset.acp_agents[0]["id"], "mock");
    assert_eq!(dev_asset.acp_agents[0]["available"], true);

    // 1. GET /api/v1/assets/{id}/acp/agents returns live ACP inventory.
    let list_resp: Value = raw_http
        .get(format!(
            "{server_url}/api/v1/assets/{}/acp/agents",
            joined.primary_asset_id
        ))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_resp["ok"], true);
    assert_eq!(list_resp["online"], true);
    assert_eq!(list_resp["agents"][0]["id"], "mock");

    // 2. POST /api/v1/assets/{id}/acp/probe probes live models & modes and updates server cache.
    let probe_resp: Value = raw_http
        .post(format!(
            "{server_url}/api/v1/assets/{}/acp/probe",
            joined.primary_asset_id
        ))
        .bearer_auth(&login.access_key)
        .json(&json!({ "acp_agent": "mock", "refresh": true, "ai": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(probe_resp["ok"], true);
    assert_eq!(probe_resp["agent"]["id"], "mock");
    assert_eq!(probe_resp["agent"]["models"][0]["id"], "mock-pro");
    assert_eq!(probe_resp["agent"]["models"][1]["id"], "mock-fast");

    // Verify /api/v1/assets now also reflects the probed models immediately.
    let refreshed_assets = http.list_assets(&login.access_key).await.unwrap();
    let dev_after_probe = refreshed_assets
        .iter()
        .find(|a| a.id == joined.primary_asset_id)
        .unwrap();
    assert_eq!(
        dev_after_probe.acp_agents[0]["models"][0]["id"],
        "mock-pro"
    );

    // 3. Observe-only key must be denied (403) on /ws/v1/assets/{id}/acp (requires Exec).
    let forbidden_ws = raw_http
        .get(format!(
            "{server_url}/ws/v1/assets/{}/acp",
            joined.primary_asset_id
        ))
        .bearer_auth(&observe_only_key)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_ws.status(), reqwest::StatusCode::FORBIDDEN);

    // 4. Connect authorized WS /ws/v1/assets/{id}/acp?ai=true and stream 2 multi-turn turns.
    let ws_url = format!(
        "ws://{}/ws/v1/assets/{}/acp?ai=true",
        server.http_addr, joined.primary_asset_id
    );
    let mut ws_req = ws_url.into_client_request().unwrap();
    ws_req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", login.access_key)).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();

    let ready_frame = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let ready_json: Value = serde_json::from_str(ready_frame.to_text().unwrap()).unwrap();
    assert_eq!(ready_json["type"], "ready");
    assert_eq!(ready_json["online"], true);

    ws.send(Message::Text(
        json!({
            "type": "acp_turn_start",
            "turnId": "t-remote-1",
            "request": {
                "agent_id": "hub",
                "window_id": "main",
                "acp_agent": "mock",
                "cwd": "/nonexistent/server/path",
                "prompt": "hello link",
                "bootstrap_prompt": "BOOT: hello link",
                "acp_model": "mock-pro"
            }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let mut saw_thinking = false;
    let mut saw_tool_start = false;
    let mut saw_tool_done = false;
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
            "acp_event" => {
                assert_eq!(val["turnId"], "t-remote-1");
                match val["event"]["type"].as_str().unwrap_or("") {
                    "thinking_delta" => saw_thinking = true,
                    "tool_started" => saw_tool_start = true,
                    "tool_finished" => saw_tool_done = true,
                    "answer_delta" => {
                        answer_acc.push_str(val["event"]["data"].as_str().unwrap_or(""));
                    }
                    _ => {}
                }
            }
            "acp_turn_done" => {
                turn1_done = val;
                break;
            }
            _ => {}
        }
    }

    assert!(saw_thinking, "expected streamed thinking_delta");
    assert!(saw_tool_start, "expected streamed tool_started");
    assert!(saw_tool_done, "expected streamed tool_finished");
    assert_eq!(turn1_done["ok"], true);
    assert_eq!(turn1_done["outcome"]["session_id"], "remote-acp-sess-7");
    assert_eq!(turn1_done["outcome"]["reused_session"], false);
    assert_eq!(answer_acc, "remote-turn#1: BOOT: hello link");

    // Turn 2 on same window reuses pooled ACP session without repeating bootstrap_prompt.
    ws.send(Message::Text(
        json!({
            "type": "acp_turn_start",
            "turnId": "t-remote-2",
            "request": {
                "agent_id": "hub",
                "window_id": "main",
                "acp_agent": "mock",
                "cwd": "/nonexistent/server/path",
                "prompt": "second turn",
                "bootstrap_prompt": "SHOULD_NOT_BE_USED",
                "existing_session_id": "remote-acp-sess-7",
                "acp_model": "mock-pro"
            }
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
        if val["type"] == "acp_turn_done" {
            turn2_done = val;
            break;
        }
    }
    assert_eq!(turn2_done["ok"], true);
    assert_eq!(turn2_done["outcome"]["reused_session"], true);
    assert_eq!(turn2_done["outcome"]["content"], "remote-turn#2: second turn");

    // 5. POST /api/v1/assets/{id}/acp/close releases pooled ACP subprocess on the node.
    assert_eq!(custom_acp.active_pool_count(), 1);
    let close_resp: Value = raw_http
        .post(format!(
            "{server_url}/api/v1/assets/{}/acp/close",
            joined.primary_asset_id
        ))
        .bearer_auth(&login.access_key)
        .json(&json!({ "agent_id": "hub", "window_id": "main" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(close_resp["ok"], true);
    assert_eq!(close_resp["delivered"], true);

    for _ in 0..20 {
        if custom_acp.active_pool_count() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(custom_acp.active_pool_count(), 0);

    // 5.5 Verify desktop unified console proxies `/api/v1/assets/{id}/acp/agents` and `/ws/v1/assets/{id}/acp`.
    let desktop_dir = tmp_dir.join("desktop-proxy");
    std::fs::create_dir_all(&desktop_dir).unwrap();
    let desktop_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let desktop_addr = desktop_listener.local_addr().unwrap();
    let (sup_tx, _sup_rx) = tokio::sync::mpsc::unbounded_channel::<SupervisorCmd>();
    let desktop_state = UnifiedDesktopState::new(
        desktop_dir,
        Arc::new(NodeKeypair::generate()),
        desktop_addr.port(),
        None,
        false,
        sup_tx,
        None,
    );
    {
        let mut cfg = desktop_state.config.write().unwrap();
        cfg.server_url = Some(server_url.clone());
        cfg.access_key = Some(login.access_key.clone());
    }
    let desktop_router = build_unified_desktop_router(desktop_state.clone());
    let desktop_task = tokio::spawn(async move {
        let _ = axum::serve(desktop_listener, desktop_router).await;
    });

    let proxied_agents: Value = raw_http
        .get(format!(
            "http://{desktop_addr}/api/v1/assets/{}/acp/agents",
            joined.primary_asset_id
        ))
        .bearer_auth(&login.access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(proxied_agents["ok"], true);
    assert_eq!(proxied_agents["agents"][0]["id"], "mock");

    let proxied_ws_url = format!(
        "ws://{desktop_addr}/ws/v1/assets/{}/acp",
        joined.primary_asset_id
    );
    let (mut proxied_ws, _) = tokio_tungstenite::connect_async(&proxied_ws_url)
        .await
        .unwrap();
    let proxied_ready = tokio::time::timeout(Duration::from_secs(5), proxied_ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let proxied_ready_json: Value =
        serde_json::from_str(proxied_ready.to_text().unwrap()).unwrap();
    assert_eq!(proxied_ready_json["type"], "ready");
    assert_eq!(proxied_ready_json["online"], true);
    assert_eq!(proxied_ready_json["agents"][0]["id"], "mock");
    let _ = proxied_ws.close(None).await;
    desktop_state.acp_chat.shutdown().await;
    desktop_task.abort();

    // 6. Local sovereignty lock: disabling AI automation blocks ai=true turns immediately.
    node.update_policy(LocalSovereigntyPolicy {
        inbound_mode: InboundMode::Unattended,
        managed_only: true,
        allow_ai_agent: false,
        agent_virtual_only: false,
        allowed_caps: Capability::all(),
        allowed_targets: None,
        allowed_actions: None,
    });
    ws.send(Message::Text(
        json!({
            "type": "acp_turn_start",
            "turnId": "t-remote-denied",
            "request": {
                "agent_id": "hub",
                "window_id": "main",
                "acp_agent": "mock",
                "cwd": tmp_dir.to_string_lossy(),
                "prompt": "should be denied"
            }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let denied_done: Value = loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let val: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
        if val["type"] == "acp_turn_done" && val["turnId"] == "t-remote-denied" {
            break val;
        }
    };
    assert_eq!(denied_done["ok"], false);
    assert!(
        denied_done["error"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("ai")
            || denied_done["error"]
                .as_str()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("denied")
    );

    let _ = ws.close(None).await;
    custom_acp.close_all().await;
    node.shutdown();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

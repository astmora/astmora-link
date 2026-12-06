//! End-to-End Integration Tests for Cross-Device Collaborative Packet Capture over `PeerLink Ch2`
//! (`StreamKind::Netcap`).
//!
//! Spins up an in-memory `ControlEngine` + `RunningServer`, joins two `NodeRuntime`s (PC console A +
//! simulated phone node B), remotely controls B's packet capture from A's local console HTTP/WS API,
//! verifies real-time WebSocket `entry_added`/`entry_updated` streaming, entry detail inspection,
//! CA/HAR remote downloads, subpath sanitization, and read-only `Capability::Observe` enforcement.

use astmora_control_proto::{
    AccessKeyKind, AssetKind, GroupTopology, JoinNodeRequest, LoginRequest, Platform,
};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{Capability, InboundMode, LocalSovereigntyPolicy, NodeKeypair};
use astmora_netcap::NetcapManager;
use astmora_node_core::netcap_api::build_peer_netcap_router;
use astmora_node_core::{ActionRegistry, HttpControlClient, NodeConfig, NodeRuntime};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn start_mock_http_server(
    expected_body: &'static str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    expected_body.len(),
                    expected_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (port, task)
}

#[tokio::test]
async fn cross_device_remote_netcap_streams_live_entries_over_peerlink_ch2() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("netcap.remote.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _boot) = engine
        .bootstrap_owner("alice", "pass-netcap-e2e", now)
        .unwrap();
    let (_, join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &account.id,
            "netcap-join",
            None,
            None,
            &Capability::all(),
            Some(10),
            None,
            now,
        )
        .unwrap();

    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        engine,
    )
    .await
    .unwrap();
    let server_url = format!("http://{}", server.http_addr);
    let http = HttpControlClient::new(&server_url);

    let _login = http
        .login(&LoginRequest {
            username: "alice".into(),
            password: "pass-netcap-e2e".into(),
            label: "e2e-netcap".into(),
        })
        .await
        .unwrap();

    let keys_pc = Arc::new(NodeKeypair::generate());
    let keys_phone = Arc::new(NodeKeypair::generate());

    let join_pc = http
        .join_node(&JoinNodeRequest {
            join_key: join_key.clone(),
            ed25519_pub: keys_pc.ed25519_public(),
            x25519_pub: keys_pc.x25519_public(),
            name: "PC-Console".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Desktop,
            actions: vec![],
        })
        .await
        .unwrap();
    let join_phone = http
        .join_node(&JoinNodeRequest {
            join_key,
            ed25519_pub: keys_phone.ed25519_public(),
            x25519_pub: keys_phone.x25519_public(),
            name: "Android-Phone".into(),
            platform: Platform::Android,
            asset_kind: AssetKind::Phone,
            actions: vec![],
        })
        .await
        .unwrap();

    // Authorize PC <-> Phone interconnection inside a Mesh group.
    {
        let eng = server.hub.engine();
        let grp = eng
            .create_group(
                &account.id,
                "personal-mesh-netcap",
                GroupTopology::Mesh,
                &Capability::all(),
                now,
            )
            .unwrap();
        eng.attach_asset_to_group(&grp.id, &join_pc.primary_asset_id, &Capability::all())
            .unwrap();
        eng.attach_asset_to_group(&grp.id, &join_phone.primary_asset_id, &Capability::all())
            .unwrap();
    }

    let phone_policy = LocalSovereigntyPolicy {
        inbound_mode: InboundMode::Unattended,
        managed_only: true,
        allow_ai_agent: true,
        agent_virtual_only: false,
        allowed_caps: Capability::all(),
        allowed_targets: None,
        allowed_actions: None,
    };

    let phone_node = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "Android-Phone".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: Some("127.0.0.1:0".parse().unwrap()),
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: false,
            policy: phone_policy,
            heartbeat_secs: 60,
            udp_socket: None,
            system_dns: false,
        },
        keys_phone.clone(),
        ActionRegistry::with_defaults(keys_phone.node_id(), "Android-Phone".into()),
        None,
    )
    .await
    .unwrap();

    let pc_node = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "PC-Console".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: Some("127.0.0.1:0".parse().unwrap()),
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: false,
            policy: LocalSovereigntyPolicy::unattended_server(),
            heartbeat_secs: 60,
            udp_socket: None,
            system_dns: false,
        },
        keys_pc.clone(),
        ActionRegistry::with_defaults(keys_pc.node_id(), "PC-Console".into()),
        None,
    )
    .await
    .unwrap();

    // Wait briefly until PC node receives initial AssetCatalogSnapshot containing the Phone asset.
    let phone_asset_id = join_phone.primary_asset_id.clone();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let found = pc_node
                .local_console_state()
                .catalog
                .read()
                .unwrap()
                .iter()
                .any(|a| a.id == phone_asset_id);
            if found {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("PC node catalog should receive Phone asset");

    let pc_api = pc_node.local_api_addr().unwrap();
    let pc_token = pc_node.local_api_token().to_string();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let remote_base = format!("http://{pc_api}/api/local/netcap/remote/{phone_asset_id}");

    // 1. Subpath sanitization check: reject unknown/traversal subpaths with 400.
    let bad_resp = client
        .get(format!("{remote_base}/etc/passwd"))
        .bearer_auth(&pc_token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status().as_u16(), 400);

    // 2. Remotely enable Phone's capture proxy from PC over PeerLink Ch2!
    let cfg_resp = client
        .post(format!("{remote_base}/config"))
        .bearer_auth(&pc_token)
        .json(&json!({ "enabled": true, "proxy_listen": "127.0.0.1:0" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cfg_resp.status().as_u16(), 200);
    let cfg_json: Value = cfg_resp.json().await.unwrap();
    assert_eq!(cfg_json["ok"], true);
    assert_eq!(cfg_json["config"]["enabled"], true);
    let phone_proxy_addr = cfg_json["proxy_bound_addr"]
        .as_str()
        .expect("phone proxy should be bound")
        .to_string();

    // 3. Connect PC's remote collaborative WebSocket to Phone and verify `init` event.
    let ws_url = format!(
        "ws://{pc_api}/ws/local/netcap/remote/{phone_asset_id}?token={pc_token}"
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let first_msg = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
        .await
        .expect("init ws timeout")
        .expect("init ws closed")
        .expect("init ws frame err");
    let init_val: Value = serde_json::from_str(first_msg.to_text().unwrap()).unwrap();
    assert_eq!(init_val["type"], "init");
    assert_eq!(init_val["status"]["config"]["enabled"], true);

    // 4. Send real HTTP traffic through the Phone's capture proxy to our local mock Echo Server.
    let (echo_port, echo_task) = start_mock_http_server("PHONE_ECHO_OK").await;
    let proxied_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://{phone_proxy_addr}")).unwrap())
        .build()
        .unwrap();
    let app_resp = proxied_client
        .get(format!("http://127.0.0.1:{echo_port}/hello-from-phone"))
        .send()
        .await
        .unwrap();
    assert_eq!(app_resp.status().as_u16(), 200);
    assert_eq!(app_resp.text().await.unwrap(), "PHONE_ECHO_OK");

    // 5. Verify PC's collaborative WebSocket receives `entry_added` / `entry_updated` in real time!
    let captured_entry_id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let msg = ws_stream.next().await.expect("ws closed").expect("ws err");
            let Ok(text) = msg.into_text() else {
                continue;
            };
            let val: Value = serde_json::from_str(&text).unwrap();
            let ev_type = val["type"].as_str().unwrap_or("");
            if (ev_type == "entry_added" || ev_type == "entry_updated")
                && val["entry"]["path"] == "/hello-from-phone"
                && val["entry"]["status"].as_u64() == Some(200)
            {
                return val["entry"]["id"].as_u64().unwrap();
            }
        }
    })
    .await
    .expect("PC WS did not receive phone capture event in time");

    // 6. Inspect entry detail, CA PEM, HAR export, and L3 flows remotely from PC!
    let detail: Value = client
        .get(format!("{remote_base}/entries/{captured_entry_id}"))
        .bearer_auth(&pc_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["ok"], true);
    assert_eq!(detail["entry"]["response_body_text"], "PHONE_ECHO_OK");

    let ca_pem = client
        .get(format!("{remote_base}/ca?format=pem&token={pc_token}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(ca_pem.contains("BEGIN CERTIFICATE"));

    let har: Value = client
        .get(format!("{remote_base}/export/har?token={pc_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let har_entries = har["log"]["entries"].as_array().unwrap();
    assert!(
        har_entries.iter().any(|e| {
            e["request"]["url"]
                .as_str()
                .is_some_and(|u| u.contains("/hello-from-phone"))
        }),
        "remote HAR export should include phone request"
    );

    let flows: Value = client
        .get(format!("{remote_base}/flows"))
        .bearer_auth(&pc_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(flows["ok"], true);

    echo_task.abort();
    pc_node.shutdown();
    phone_node.shutdown();
    server.shutdown();
}

#[tokio::test]
async fn peer_netcap_router_enforces_observe_vs_control_capabilities() {
    let mgr = NetcapManager::new(None).unwrap();
    let readonly_router = build_peer_netcap_router(mgr.clone(), false, Arc::new(|| None));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, readonly_router).await;
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}/api/local/netcap");

    let st = client.get(format!("{base}/status")).send().await.unwrap();
    assert_eq!(st.status().as_u16(), 200);

    let cfg = client
        .post(format!("{base}/config"))
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(cfg.status().as_u16(), 403);

    let clr = client
        .post(format!("{base}/clear"))
        .json(&json!({ "scope": "all" }))
        .send()
        .await
        .unwrap();
    assert_eq!(clr.status().as_u16(), 403);

    let regen = client
        .post(format!("{base}/ca/regenerate"))
        .send()
        .await
        .unwrap();
    assert_eq!(regen.status().as_u16(), 403);

    srv.abort();
    mgr.shutdown().await;
}

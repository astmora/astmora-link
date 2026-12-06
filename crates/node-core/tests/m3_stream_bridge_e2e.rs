//! M3 E2E Acceptance Test: Dual-Path Remote Control (Native Local Console + Zero-Codec WS Stream Bridge).
//!
//! Proves:
//! 1. Local node console (`astmora-node`) serves `/api/local/ping`, injects `window.__MORALINK_LOCAL_TOKEN__`
//!    into `/`, enforces Bearer auth on `/api/local/status` (`client_is_local: true`), proxies `/api/v1/*`,
//!    and strictly blocks native self-loop (`POST /api/local/remote/open` targeting `self_node_id` -> 400 `self_loop`).
//! 2. Central `astmora-server` `GET /ws/v1/assets/{id}/stream` rejects unauthorized callers (`401`) and
//!    transparently bridges binary H.264/audio/input & JSON control WS frames over encrypted `PeerLink Ch2`
//!    to the target node's local MoraDesk bridge port with zero media codecs in Link.
//! 3. Local `astmora-node` `GET /ws/v1/assets/{id}/stream` bridges directly over Mesh P2P `PeerLink Ch2`.

use astmora_control_proto::{
    AccessKeyKind, ActionSpec, AssetKind, GroupTopology, JoinNodeRequest, Platform,
};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{Capability, LocalSovereigntyPolicy, NodeKeypair};
use astmora_node_core::{ActionRegistry, FnAction, HttpControlClient, NodeConfig, NodeRuntime};
use axum::Router;
use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as TungMsg;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

async fn start_mock_stream_bridge() -> (u16, tokio::task::JoinHandle<()>) {
    let app = Router::new().route(
        "/internal/ws/stream",
        get(|ws: WebSocketUpgrade| async move {
            ws.on_upgrade(|mut socket| async move {
                // 1. Send MoraLink stream ready JSON frame.
                let _ = socket
                    .send(AxumWsMsg::Text(
                        json!({
                            "t": "ready",
                            "w": 1920,
                            "h": 1080,
                            "fps": 60,
                            "addr": "127.0.0.1:16890",
                            "audio_mode": "viewer"
                        })
                        .to_string()
                        .into(),
                    ))
                    .await;
                // 2. Send a mock binary video frame (tag=0x01, IDR flag=0x01, 18-byte header + payload).
                let mut video = vec![0u8; 22];
                video[0] = 0x01;
                video[1] = 0x01;
                video[18..22].copy_from_slice(&[0x00, 0x00, 0x00, 0x01]);
                let _ = socket.send(AxumWsMsg::Binary(video.into())).await;

                // 3. Echo incoming binary/text frames back to verify full-duplex input relay.
                while let Some(Ok(msg)) = socket.recv().await {
                    match msg {
                        AxumWsMsg::Binary(b) => {
                            let mut echoed = vec![0xEE];
                            echoed.extend_from_slice(&b);
                            if socket.send(AxumWsMsg::Binary(echoed.into())).await.is_err() {
                                break;
                            }
                        }
                        AxumWsMsg::Text(t) => {
                            if t.contains("\"ping\"") {
                                let _ = socket
                                    .send(AxumWsMsg::Text(
                                        json!({ "t": "pong", "ts": 123 }).to_string().into(),
                                    ))
                                    .await;
                            }
                        }
                        AxumWsMsg::Close(_) => break,
                        _ => {}
                    }
                }
            })
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, task)
}

async fn verify_stream_ws_roundtrip(ws_url: &str) {
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_url)
        .await
        .expect("WS stream bridge should connect");

    // Read until we receive the mocked `ready` frame (skipping intermediate `status` messages).
    let mut got_ready = false;
    let mut got_video = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while (!got_ready || !got_video) && tokio::time::Instant::now() < deadline {
        let next = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("WS frame timeout")
            .expect("WS stream ended early")
            .expect("WS error");
        match next {
            TungMsg::Text(t) if t.contains("\"t\":\"ready\"") && t.contains("1920") => {
                got_ready = true;
            }
            TungMsg::Binary(b) if b.len() == 22 && b[0] == 0x01 && b[1] == 0x01 => {
                got_video = true;
            }
            _ => {}
        }
    }
    assert!(got_ready, "expected ready JSON frame from mock moradesk");
    assert!(got_video, "expected binary H.264 frame from mock moradesk");

    // Send compact binary scancode key-down frame `[0x05, 0x1e, 0x00, 0x01]` and expect echoed `[0xEE, ...]`.
    ws.send(TungMsg::Binary(vec![0x05, 0x1e, 0x00, 0x01]))
        .await
        .unwrap();
    let echoed = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("echo timeout")
        .unwrap()
        .unwrap();
    assert_eq!(
        echoed,
        TungMsg::Binary(vec![0xEE, 0x05, 0x1e, 0x00, 0x01]),
        "binary input frame must traverse PeerLink Ch2 intact"
    );

    // Send JSON ping and expect pong.
    ws.send(TungMsg::Text(json!({ "t": "ping", "ts": 123 }).to_string()))
        .await
        .unwrap();
    let pong = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("pong timeout")
        .unwrap()
        .unwrap();
    assert!(
        matches!(pong, TungMsg::Text(ref t) if t.contains("\"t\":\"pong\"")),
        "expected pong text frame, got {pong:?}"
    );

    let _ = ws.close(None).await;
}

#[tokio::test]
async fn m3_dual_path_local_console_and_zero_codec_ws_stream_bridge() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("m3-stream.astmora.local").unwrap();
    let eng = ControlEngine::new(store);
    let (acc, login) = eng.bootstrap_owner("owner", "Pass#1234", now).unwrap();
    let (_, join_key) = eng
        .create_access_key(
            AccessKeyKind::Join,
            &acc.id,
            "m3-stream-join",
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
        eng,
    )
    .await
    .unwrap();
    let server_url = format!("http://{}", server.http_addr);
    let http = HttpControlClient::new(&server_url);

    let (mock_bridge_port, mock_task) = start_mock_stream_bridge().await;

    let keys_a = Arc::new(NodeKeypair::generate());
    let keys_b = Arc::new(NodeKeypair::generate());

    // Register stream.moralink action with our mock internal bridge port on Node B.
    let stream_spec = ActionSpec {
        name: "stream.moralink".into(),
        description: format!("mock moralink internal bridge :{mock_bridge_port}"),
        params_schema: json!({
            "type": "object",
            "properties": { "bridge_port": { "type": "integer", "default": mock_bridge_port } }
        }),
        dangerous: false,
        required_cap: Capability::Observe,
    };

    let join_a = http
        .join_node(&JoinNodeRequest {
            join_key: join_key.clone(),
            ed25519_pub: keys_a.ed25519_public(),
            x25519_pub: keys_a.x25519_public(),
            name: "ctrl-desktop".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Desktop,
            actions: vec![],
        })
        .await
        .unwrap();
    let join_b = http
        .join_node(&JoinNodeRequest {
            join_key,
            ed25519_pub: keys_b.ed25519_public(),
            x25519_pub: keys_b.x25519_public(),
            name: "target-host".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Desktop,
            actions: vec![stream_spec.clone()],
        })
        .await
        .unwrap();

    // Put Node A and Node B in a Mesh group so Node A can also do direct P2P WS streaming.
    {
        let eng = server.hub.engine();
        let grp = eng
            .create_group(
                &acc.id,
                "stream-mesh",
                GroupTopology::Mesh,
                &Capability::all(),
                now,
            )
            .unwrap();
        eng.attach_asset_to_group(&grp.id, &join_a.primary_asset_id, &Capability::all())
            .unwrap();
        eng.attach_asset_to_group(&grp.id, &join_b.primary_asset_id, &Capability::all())
            .unwrap();
    }

    let actions_b = ActionRegistry::with_defaults(keys_b.node_id(), "target-host".into());
    actions_b.register(Arc::new(FnAction::new(stream_spec, |_| {
        Ok(json!({ "ok": true }))
    })));
    let node_b = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "target-host".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: None,
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: false,
            policy: LocalSovereigntyPolicy::unattended_server(),
            heartbeat_secs: 60,
            udp_socket: None,
            system_dns: false,
        },
        keys_b.clone(),
        actions_b,
        None,
    )
    .await
    .unwrap();

    let node_a = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "ctrl-desktop".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: Some("127.0.0.1:0".parse().unwrap()),
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: true,
            policy: LocalSovereigntyPolicy::unattended_server(),
            heartbeat_secs: 60,
            udp_socket: None,
            system_dns: false,
        },
        keys_a.clone(),
        ActionRegistry::with_defaults(keys_a.node_id(), "ctrl-desktop".into()),
        None,
    )
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(120)).await;

    let local_addr = node_a.local_api_addr().unwrap();
    let local_base = format!("http://{local_addr}");
    let raw = reqwest::Client::new();

    // 1. Verify `/api/local/ping`, HTML token injection, `/api/local/status`, `/api/v1/health` proxy,
    //    and strict anti-self-loop on `/api/local/remote/open`.
    let ping: serde_json::Value = raw
        .get(format!("{local_base}/api/local/ping"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ping["ok"], true);
    assert_eq!(ping["client_is_local"], true);

    let index_html = raw
        .get(format!("{local_base}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        index_html.contains(node_a.local_api_token()),
        "local console index.html must inject loopback Bearer token"
    );

    let status_resp: serde_json::Value = raw
        .get(format!("{local_base}/api/local/status"))
        .bearer_auth(node_a.local_api_token())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_resp["client_is_local"], true);
    assert_eq!(status_resp["self_node_id"], keys_a.node_id().to_string());
    assert_eq!(status_resp["web_control_supported"], true);

    let proxied_health: serde_json::Value = raw
        .get(format!("{local_base}/api/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(proxied_health["ok"], true);

    let self_loop_resp = raw
        .post(format!("{local_base}/api/local/remote/open"))
        .bearer_auth(node_a.local_api_token())
        .json(&json!({
            "dst_node_id": keys_a.node_id().to_string(),
            "virtual_ip": join_a.virtual_ip,
            "mode": "moralink"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_loop_resp.status(), 400);
    let self_loop_body: serde_json::Value = self_loop_resp.json().await.unwrap();
    assert_eq!(self_loop_body["code"], "self_loop");

    // 2. Unauthorized WS stream request on central server must return 401.
    let unauth = raw
        .get(format!(
            "{server_url}/ws/v1/assets/{}/stream",
            join_b.primary_asset_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // 3. Path A: External Web browser -> `astmora-server` WS -> encrypted PeerLink Ch2 -> mock MoraDesk!
    let server_ws_url = format!(
        "ws://{}/ws/v1/assets/{}/stream?token={}&fps=60&bridge_port={}",
        server.http_addr, join_b.primary_asset_id, login.access_key, mock_bridge_port
    );
    verify_stream_ws_roundtrip(&server_ws_url).await;

    // 4. Path B: Local node console -> direct P2P Mesh PeerLink Ch2 -> mock MoraDesk!
    let local_ws_url = format!(
        "ws://{local_addr}/ws/v1/assets/{}/stream?token={}&fps=60&bridge_port={}",
        join_b.primary_asset_id, login.access_key, mock_bridge_port
    );
    verify_stream_ws_roundtrip(&local_ws_url).await;

    // 5. Verify Web Windows system RDP launch file (`GET /api/v1/assets/{id}/rdp`) on BOTH
    //    central `astmora-server` AND proxied through local `astmora-node` console!
    let rdp_resp = raw
        .get(format!(
            "{server_url}/api/v1/assets/{}/rdp?token={}&port=3389&username=alice&domain=CORP&fullscreen=1",
            join_b.primary_asset_id, login.access_key
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(rdp_resp.status(), 200);
    assert!(
        rdp_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("application/x-rdp")),
        "expected application/x-rdp content-type"
    );
    assert!(
        rdp_resp
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cd| cd.contains("target-host.rdp")),
        "expected target-host.rdp attachment filename"
    );
    let rdp_body = rdp_resp.text().await.unwrap();
    assert!(rdp_body.contains(&format!("full address:s:{}:3389\r\n", join_b.virtual_ip)));
    assert!(rdp_body.contains("dynamic resolution:i:1\r\n"));
    assert!(rdp_body.contains("screen mode id:i:2\r\n"));
    assert!(rdp_body.contains("username:s:CORP\\alice\r\n"));

    let proxied_rdp = raw
        .get(format!(
            "{local_base}/api/v1/assets/{}/rdp?token={}",
            join_b.primary_asset_id, login.access_key
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(proxied_rdp.status(), 200);
    assert!(
        proxied_rdp
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|cd| cd.contains("target-host.rdp")),
        "local console proxy must preserve Content-Disposition for .rdp download"
    );

    node_a.shutdown();
    node_b.shutdown();
    mock_task.abort();
    server.shutdown();
}

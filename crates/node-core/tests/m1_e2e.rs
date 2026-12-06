//! M1 Full End-to-End Integration Tests over real HTTP, WebSocket, UDP Relay, Noise IK,
//! KCP+yamux `PeerLink`, Connector port forwarding, Action RPC, and `<1s` Revocation.

use astmora_control_proto::{
    AccessKeyKind, ActionSpec, AssetKind, DenyCode, JoinNodeRequest, LinkDestination,
    LinkDirection, LinkPrincipal, LoginRequest, Platform, RuleEffect,
};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{
    Capability, CapabilitySet, InboundMode, LocalSovereigntyPolicy, NodeKeypair, PortProtocol,
};
use astmora_node_core::client::RegisterExternalAssetRequest;
use astmora_node_core::{
    ActionRegistry, ControllerSession, FnAction, HttpControlClient, NodeConfig, NodeCoreError,
    NodeRuntime,
};
use astmora_p2p::{PeerPathKind, StreamHeader, StreamKind};
use serde_json::json;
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

async fn spawn_mock_tcp_service(banner: &'static [u8]) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let mut reply = banner.to_vec();
                    reply.extend_from_slice(&buf[..n]);
                    if sock.write_all(&reply).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (port, task)
}

#[tokio::test]
async fn m1_end_to_end_connector_port_forward_server_asset_action_rpc_and_instant_revocation() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.m1.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _boot) = engine
        .bootstrap_owner("alice", "pass-m1-test", now)
        .unwrap();
    let (_, join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &account.id,
            "m1-join",
            None,
            None,
            &Capability::all(),
            Some(10),
            None,
            now,
        )
        .unwrap();

    // 1. Start live personal Server (Control HTTP/WS + Stateless UDP Relay + Server Connector).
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

    // 2. Login Method 1: password -> obtain personal access key.
    let login = http
        .login(&LoginRequest {
            username: "alice".into(),
            password: "pass-m1-test".into(),
            label: "e2e-ctl".into(),
        })
        .await
        .unwrap();

    // 3. Spin up two mock TCP services:
    //    - mock MySQL reachable via Home-NAS Connector
    //    - mock Redis directly registered on Server (host_node_id = None)
    //    - mock forbidden port (simulating unrelated service on Home-NAS that must stay blocked)
    let (mysql_port, mysql_task) = spawn_mock_tcp_service(b"MYSQL:").await;
    let (redis_port, redis_task) = spawn_mock_tcp_service(b"REDIS:").await;
    let (forbidden_port, forbidden_task) = spawn_mock_tcp_service(b"SECRET:").await;

    // 4. Join & start Home-NAS Node/Connector with a custom IoT action (`mijia.light.set`).
    let nas_keys = Arc::new(NodeKeypair::generate());
    let nas_actions = ActionRegistry::with_defaults(nas_keys.node_id(), "Home-NAS".into());
    nas_actions.register(Arc::new(FnAction::new(
        ActionSpec {
            name: "mijia.light.set".into(),
            description: "Toggle living room light".into(),
            params_schema: json!({"type": "object", "required": ["on"]}),
            dangerous: false,
            required_cap: Capability::Control,
        },
        |req| {
            let on = req
                .params
                .get("on")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Ok(json!({ "light": "living_room", "state": if on { "on" } else { "off" } }))
        },
    )));
    let nas_joined = http
        .join_node(&JoinNodeRequest {
            join_key: join_key.clone(),
            ed25519_pub: nas_keys.ed25519_public(),
            x25519_pub: nas_keys.x25519_public(),
            name: "Home-NAS".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Nas,
            actions: nas_actions.specs(),
        })
        .await
        .unwrap();

    // Home-NAS policy allows Observe + Control + PortForward, but intentionally omits Exec!
    let nas_policy = LocalSovereigntyPolicy {
        inbound_mode: InboundMode::Unattended,
        managed_only: true,
        allow_ai_agent: true,
        agent_virtual_only: false,
        allowed_caps: CapabilitySet::from_iter([
            Capability::Observe,
            Capability::Control,
            Capability::PortForward,
        ]),
        allowed_targets: None,
        allowed_actions: None,
    };
    let nas_runtime = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "Home-NAS".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: Some("127.0.0.1:0".parse().unwrap()),
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: false,
            policy: nas_policy,
            heartbeat_secs: 25,
            udp_socket: None,
            system_dns: false,
        },
        nas_keys.clone(),
        nas_actions,
        None,
    )
    .await
    .unwrap();

    // Verify local loopback console API requires the per-launch Bearer token.
    let local_api_url = format!(
        "http://{}/api/local/status",
        nas_runtime.local_api_addr().unwrap()
    );
    let raw_http = reqwest::Client::new();
    assert_eq!(
        raw_http.get(&local_api_url).send().await.unwrap().status(),
        401
    );
    assert_eq!(
        raw_http
            .get(&local_api_url)
            .bearer_auth(nas_runtime.local_api_token())
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // 5. Register unregistered MySQL (via Home-NAS Connector) & Redis (direct on Server, no Connector).
    let mysql_res = http
        .register_external_asset(
            &login.access_key,
            &RegisterExternalAssetRequest {
                connector_node_id: Some(nas_keys.node_id()),
                kind: AssetKind::Mysql,
                name: "home-mysql".into(),
                alias: "DB".into(),
                target_host: Some("127.0.0.1".into()),
                target_port: Some(mysql_port),
                target_proto: PortProtocol::Tcp,
                actions: vec![],
                tags: vec!["db".into()],
                group_ids: vec![],
            },
        )
        .await
        .unwrap();
    let mysql_asset_id = mysql_res["id"].as_str().unwrap().to_string();

    let redis_res = http
        .register_external_asset(
            &login.access_key,
            &RegisterExternalAssetRequest {
                connector_node_id: None,
                kind: AssetKind::Redis,
                name: "server-redis".into(),
                alias: "Cache".into(),
                target_host: Some("127.0.0.1".into()),
                target_port: Some(redis_port),
                target_proto: PortProtocol::Tcp,
                actions: vec![],
                tags: vec!["cache".into()],
                group_ids: vec![],
            },
        )
        .await
        .unwrap();
    let redis_asset_id = redis_res["id"].as_str().unwrap().to_string();

    // 6. Connect ControllerSession ("操纵杆") directly using the personal access key.
    let ctl_keys = Arc::new(NodeKeypair::generate());
    let ctl = ControllerSession::connect(&server_url, login.access_key.clone(), ctl_keys.clone())
        .await
        .unwrap();

    // A) Zero-trust TCP port forward to `home-mysql` via Home-NAS Connector.
    let mysql_link = ctl
        .connect_asset(
            &mysql_asset_id,
            CapabilitySet::from_iter([Capability::PortForward]),
            vec![],
            false,
        )
        .await
        .unwrap();
    let fwd = ControllerSession::start_local_port_forward(
        mysql_link.clone(),
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.1".into(),
        mysql_port,
    )
    .await
    .unwrap();

    let mut tcp = tokio::net::TcpStream::connect(fwd.local_addr())
        .await
        .unwrap();
    tcp.write_all(b"SELECT 1").await.unwrap();
    let mut buf = [0u8; 64];
    let n = tcp.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"MYSQL:SELECT 1");

    // Pivoting over the SAME PeerLink to `forbidden_port` is blocked at Connector ingress!
    let mut forbidden_stream = mysql_link
        .open_stream(StreamHeader {
            stream: StreamKind::PortForward {
                host: "127.0.0.1".into(),
                proto: PortProtocol::Tcp,
                port: forbidden_port,
            },
        })
        .await
        .unwrap();
    let _ = forbidden_stream.write_all(b"steal").await;
    let mut fbuf = [0u8; 32];
    let fn_read = tokio::time::timeout(Duration::from_secs(2), forbidden_stream.read(&mut fbuf))
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(
        fn_read, 0,
        "unauthorized target port must be closed immediately"
    );

    // B) Unregistered Redis asset (connector_node_id = None) served directly by Server Connector!
    let redis_link = ctl
        .connect_asset(
            &redis_asset_id,
            CapabilitySet::from_iter([Capability::PortForward]),
            vec![],
            false,
        )
        .await
        .unwrap();
    let redis_fwd = ControllerSession::start_local_port_forward(
        redis_link.clone(),
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.1".into(),
        redis_port,
    )
    .await
    .unwrap();
    let mut rtcp = tokio::net::TcpStream::connect(redis_fwd.local_addr())
        .await
        .unwrap();
    rtcp.write_all(b"PING").await.unwrap();
    let rn = rtcp.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..rn], b"REDIS:PING");
    redis_fwd.stop();
    redis_link.close().await;

    // C) Cross-network Action RPC ("控制万物") on Home-NAS: `node.status` + `mijia.light.set` succeed,
    //    while `sys.exec` is blocked by Home-NAS's Dual-Lock policy (Exec omitted locally)!
    let nas_link = ctl
        .connect_asset(
            &nas_joined.primary_asset_id,
            CapabilitySet::from_iter([Capability::Observe, Capability::Control, Capability::Exec]),
            vec![],
            true,
        )
        .await
        .unwrap();
    let status_resp = ControllerSession::invoke_action(
        &nas_link,
        &nas_joined.primary_asset_id,
        "node.status",
        json!({}),
        None,
    )
    .await
    .unwrap();
    assert!(status_resp.ok);
    assert_eq!(status_resp.result.unwrap()["name"], "Home-NAS");

    let iot_resp = ControllerSession::invoke_action(
        &nas_link,
        &nas_joined.primary_asset_id,
        "mijia.light.set",
        json!({ "on": true }),
        None,
    )
    .await
    .unwrap();
    assert!(iot_resp.ok);
    assert_eq!(iot_resp.result.unwrap()["state"], "on");

    let exec_resp = ControllerSession::invoke_action(
        &nas_link,
        &nas_joined.primary_asset_id,
        "sys.exec",
        json!({ "program": "echo", "args": ["nope"] }),
        None,
    )
    .await
    .unwrap();
    assert!(
        !exec_resp.ok,
        "Dual-Lock must reject Exec not enabled on node"
    );

    // Direct path should be active on loopback.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(nas_link.path_snapshot().kind, PeerPathKind::Direct);

    // D) Device-to-Device Interconnection: a second node cannot reach Home-NAS until rule added.
    let vps_keys = Arc::new(NodeKeypair::generate());
    let _vps_joined = http
        .join_node(&JoinNodeRequest {
            join_key,
            ed25519_pub: vps_keys.ed25519_public(),
            x25519_pub: vps_keys.x25519_public(),
            name: "Cloud-VPS".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Server,
            actions: vec![],
        })
        .await
        .unwrap();
    let vps_ctl =
        ControllerSession::connect(&server_url, login.access_key.clone(), vps_keys.clone())
            .await
            .unwrap();
    let no_rule = vps_ctl
        .connect_node(
            nas_keys.node_id(),
            None,
            CapabilitySet::from_iter([Capability::Observe]),
            vec![],
        )
        .await;
    assert!(matches!(
        no_rule,
        Err(NodeCoreError::ConnectDenied {
            code: DenyCode::NoMatchingRule,
            ..
        })
    ));

    // Add explicit One-Way rule Cloud-VPS -> Home-NAS (Observe) and verify live P2P call succeeds!
    server
        .hub
        .engine()
        .add_link_rule(
            100,
            LinkPrincipal::Node(vps_keys.node_id()),
            LinkDestination::Node(nas_keys.node_id()),
            LinkDirection::OneWay,
            CapabilitySet::from_iter([Capability::Observe]),
            vec![],
            RuleEffect::Allow,
        )
        .unwrap();
    let peer_link = vps_ctl
        .connect_node(
            nas_keys.node_id(),
            None,
            CapabilitySet::from_iter([Capability::Observe]),
            vec![],
        )
        .await
        .unwrap();
    let peer_status = ControllerSession::invoke_action(
        &peer_link,
        &nas_joined.primary_asset_id,
        "node.status",
        json!({}),
        None,
    )
    .await
    .unwrap();
    assert!(peer_status.ok);
    peer_link.close().await;

    // E) Instant `<1s` Revocation: revoke login key -> Home-NAS tears down active `nas_link` immediately!
    let _ = http
        .revoke_key(&login.access_key, &login.key_id, "e2e instant kill")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    let after_revoke = tokio::time::timeout(
        Duration::from_millis(800),
        ControllerSession::invoke_action(
            &nas_link,
            &nas_joined.primary_asset_id,
            "node.status",
            json!({}),
            None,
        ),
    )
    .await;
    assert!(
        matches!(after_revoke, Err(_) | Ok(Err(_))),
        "active PeerLink must be killed within <1s after key revocation"
    );

    fwd.stop();
    mysql_link.close().await;
    nas_link.close().await;
    nas_runtime.shutdown();
    server.shutdown();
    mysql_task.abort();
    redis_task.abort();
    forbidden_task.abort();
}

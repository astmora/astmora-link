//! M4 E2E Acceptance Test:
//! 1. Zero-HoL `PeerLink Ch1` Encrypted UDP Streaming across WAN without TUN:
//!    - Mock MoraLink UDP stream host bound strictly to `127.0.0.1:<stream_port>` on Node B
//!      (so Node A CANNOT reach it via TUN or LAN direct — ONLY over encrypted `PeerLink Ch1`).
//!    - Node A's `/ws/v1/assets/{id}/stream` auto-selects Path 1.5c (`PeerLink Ch1` zero-HoL UDP),
//!      completes the real `Ping/Pong` + `Hello/Config` handshake through `ws_bridge` over `Ch1`,
//!      and receives live `ready` JSON frame with `Ch1` transport label!
//! 2. Complete Managed Port Forwarding System (TCP + UDP + Connector + Local HTTP API + Persistence):
//!    - Creates managed TCP forward (`Ch2`) and UDP forwards (BOTH `127.0.0.1` loopback fast path
//!      AND Connector-leased arbitrary-host `127.0.0.2` via `Ch2` lease + `Ch1` datagrams!) using
//!      `LocalForwardsClient` against `/api/local/forwards`.
//!    - Transfers real TCP & UDP payloads and verifies live byte counters (`bytes_tx`, `bytes_rx`),
//!      connection counts, and active `PeerLink` path (`direct` / `relay`).
//!    - Verifies `toggle` pause/resume, `forwards.json` disk persistence & restore across manager
//!      restart, and `remove` cleanup.
//!    - Verifies `ControllerSession::start_local_udp_port_forward` end-to-end (`moralink connect --proto udp`).

use astmora_control_proto::{AccessKeyKind, AssetKind, GroupTopology, JoinNodeRequest, Platform};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{
    Capability, CapabilitySet, LocalSovereigntyPolicy, NodeKeypair, PortProtocol, TargetRule,
};
use astmora_node_core::{
    ActionRegistry, ControllerSession, CreatePortForwardRequest, HttpControlClient,
    LocalForwardsClient, NodeConfig, NodeRuntime, PortForwardManager,
};
use futures_util::StreamExt;
use session::control;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_tungstenite::tungstenite::Message as TungMsg;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

/// Starts a minimal MoraLink UDP stream host bound strictly to `127.0.0.1:0`
/// answering `Ping -> Pong` and `Hello -> Config (1920x1080@60)`.
async fn start_mock_udp_stream_host() -> (u16, tokio::task::JoinHandle<()>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = sock.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        let mut sealer = wire::Sealer::plain();
        let mut opener = wire::Opener::plain();
        let mut out = Vec::with_capacity(256);
        while let Ok((n, from)) = sock.recv_from(&mut buf).await {
            if let Ok((wire::Kind::Control, body)) = opener.open(&buf[..n])
                && let Some(msg) = control::decode(&body)
            {
                match msg {
                    control::Msg::Ping { v } => {
                        sealer.seal(
                            wire::Kind::Control,
                            &control::encode(&control::Msg::Pong {
                                v,
                                w: 1920,
                                h: 1080,
                                fps: 60,
                                device_id: Some("mock-gpu".into()),
                                hostname: Some("remote-gpu-host".into()),
                                platform: Some("linux".into()),
                            }),
                            &mut out,
                        );
                        let _ = sock.send_to(&out, from).await;
                    }
                    control::Msg::Hello {
                        fps,
                        bitrate,
                        parity,
                        ..
                    } => {
                        let cfg = control::Msg::Config {
                            v: 1,
                            w: 1920,
                            h: 1080,
                            fps,
                            bitrate,
                            parity,
                            platform: Some("linux".into()),
                            codec: None,
                        };
                        sealer.seal(wire::Kind::Control, &control::encode(&cfg), &mut out);
                        let _ = sock.send_to(&out, from).await;
                    }
                    _ => {}
                }
            }
        }
    });
    (port, task)
}

async fn start_tcp_echo_server() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    if s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (addr, task)
}

async fn start_udp_echo_server(bind: &str) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let sock = UdpSocket::bind(bind).await.unwrap();
    let addr = sock.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = sock.recv_from(&mut buf).await {
            let mut reply = b"echo:".to_vec();
            reply.extend_from_slice(&buf[..n]);
            let _ = sock.send_to(&reply, from).await;
        }
    });
    (addr, task)
}

#[tokio::test]
async fn m4_ch1_zero_hol_stream_and_managed_tcp_udp_port_forwards_e2e() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("m4-net-pf.astmora.local").unwrap();
    let eng = ControlEngine::new(store);
    let (acc, login) = eng.bootstrap_owner("owner", "Pass#1234", now).unwrap();
    let (_, join_key) = eng
        .create_access_key(
            AccessKeyKind::Join,
            &acc.id,
            "m4-join",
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

    let (mock_stream_port, stream_host_task) = start_mock_udp_stream_host().await;
    let (tcp_echo_addr, tcp_echo_task) = start_tcp_echo_server().await;
    let (udp_loopback_addr, udp_lb_task) = start_udp_echo_server("127.0.0.1:0").await;
    // 127.0.0.2 is distinct from "127.0.0.1"/"localhost", exercising the full Connector Ch2 UDP lease + Ch1 MODE_BOUND_FLOW path!
    let (udp_connector_addr, udp_conn_task) = start_udp_echo_server("127.0.0.2:0").await;

    let keys_a = Arc::new(NodeKeypair::generate());
    let keys_b = Arc::new(NodeKeypair::generate());

    let join_a = http
        .join_node(&JoinNodeRequest {
            join_key: join_key.clone(),
            ed25519_pub: keys_a.ed25519_public(),
            x25519_pub: keys_a.x25519_public(),
            name: "ctrl-workstation".into(),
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
            name: "remote-gpu-host".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Desktop,
            actions: vec![],
        })
        .await
        .unwrap();

    // Place Node A and Node B in a Mesh group.
    {
        let eng = server.hub.engine();
        let grp = eng
            .create_group(
                &acc.id,
                "m4-mesh",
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

    // Node B hosts the built-in stream port on 127.0.0.1 (no TUN, no LAN stream exposure!).
    let node_b = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "remote-gpu-host".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: Some("127.0.0.1:0".parse().unwrap()),
            proxy_bind: None,
            stream_port: Some(mock_stream_port),
            native_viewer_supported: false,
            policy: LocalSovereigntyPolicy::unattended_server(),
            heartbeat_secs: 60,
            udp_socket: None,
            system_dns: false,
        },
        keys_b.clone(),
        ActionRegistry::with_defaults(keys_b.node_id(), "remote-gpu-host".into()),
        None,
    )
    .await
    .unwrap();

    // Node A runs local console API (no TUN!) and will stream & forward to Node B.
    let node_a = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "ctrl-workstation".into(),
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
        keys_a.clone(),
        ActionRegistry::with_defaults(keys_a.node_id(), "ctrl-workstation".into()),
        None,
    )
    .await
    .unwrap();

    let tmp_dir = std::env::temp_dir().join(format!(
        "astmora-m4-test-{}",
        uuid::Uuid::now_v7().simple()
    ));
    let store_file = tmp_dir.join("forwards.json");
    node_a
        .port_forwards()
        .attach_store_and_restore(store_file.clone())
        .await;

    // Wait briefly for initial catalog sync & heartbeat registration.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Verify Node A received relay_addrs on Authenticated handshake (enables STUN probing!).
    assert!(
        !node_a.control().relay_addrs().is_empty(),
        "ControlClient must receive server relay_addrs for STUN discovery"
    );

    let local_api_addr = node_a.local_api_addr().unwrap();
    let local_base = format!("http://{local_api_addr}");

    // ── PART 1: Zero-HoL PeerLink Ch1 Web 60fps Stream (TUN-less!) ────────────
    let ws_url = format!(
        "ws://{local_api_addr}/ws/v1/assets/{}/stream?token={}&fps=60&bitrate_mbps=12",
        join_b.primary_asset_id, login.access_key
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("local Ch1 WS stream should connect");
    let mut saw_ch1_status = false;
    let mut saw_ready = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while (!saw_ch1_status || !saw_ready) && tokio::time::Instant::now() < deadline {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("WS message timeout")
            .expect("WS closed early")
            .expect("WS error");
        if let TungMsg::Text(txt) = msg {
            if txt.contains("Ch1") {
                saw_ch1_status = true;
            }
            if txt.contains("\"t\":\"ready\"") && txt.contains("1920") {
                saw_ready = true;
            }
        }
    }
    assert!(saw_ch1_status, "Web stream must upgrade onto zero-HoL PeerLink Ch1 path");
    assert!(saw_ready, "Web stream over PeerLink Ch1 must complete Hello/Config handshake and emit ready");
    let _ = ws.close(None).await;

    // ── PART 2: Managed TCP + UDP Port Forwards via /api/local/forwards ───────
    let pf_client = LocalForwardsClient::new(&local_base, node_a.local_api_token());

    // 2a. TCP forward (Ch2) with persist = true
    let tcp_fwd = pf_client
        .create(&CreatePortForwardRequest {
            name: Some("Remote TCP Echo".into()),
            asset_id: Some(join_b.primary_asset_id.clone()),
            dst_node_id: None,
            proto: Some("tcp".into()),
            listen_addr: Some("127.0.0.1:0".into()),
            local_port: None,
            expose_lan: Some(false),
            remote_host: Some("127.0.0.1".into()),
            remote_port: Some(tcp_echo_addr.port()),
            persist: Some(true),
        })
        .await
        .expect("create TCP forward");
    let tcp_bound: SocketAddr = tcp_fwd.bound_addr.as_ref().unwrap().parse().unwrap();
    {
        let mut c = TcpStream::connect(tcp_bound).await.unwrap();
        c.write_all(b"hello-tcp-ch2-forward").await.unwrap();
        let mut rbuf = [0u8; 64];
        let n = c.read(&mut rbuf).await.unwrap();
        assert_eq!(&rbuf[..n], b"hello-tcp-ch2-forward");
    }

    // 2b. Loopback UDP forward (Ch1 MODE_LOOPBACK_PORT, 0-extra-RTT)
    let udp_lb_fwd = pf_client
        .create(&CreatePortForwardRequest {
            name: Some("Remote Loopback UDP".into()),
            asset_id: Some(join_b.primary_asset_id.clone()),
            dst_node_id: None,
            proto: Some("udp".into()),
            listen_addr: Some("127.0.0.1:0".into()),
            local_port: None,
            expose_lan: Some(false),
            remote_host: Some("127.0.0.1".into()),
            remote_port: Some(udp_loopback_addr.port()),
            persist: Some(false),
        })
        .await
        .expect("create loopback UDP forward");
    let udp_lb_bound: SocketAddr = udp_lb_fwd.bound_addr.as_ref().unwrap().parse().unwrap();
    {
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sock
            .send_to(b"hello-udp-loopback", udp_lb_bound)
            .await
            .unwrap();
        let mut rbuf = [0u8; 128];
        let (n, _) = tokio::time::timeout(Duration::from_secs(3), client_sock.recv_from(&mut rbuf))
            .await
            .expect("loopback UDP reply timeout")
            .unwrap();
        assert_eq!(&rbuf[..n], b"echo:hello-udp-loopback");
    }

    // 2c. Connector arbitrary-host UDP forward (`127.0.0.2`, Ch2 flow lease + Ch1 MODE_BOUND_FLOW!)
    let udp_conn_fwd = pf_client
        .create(&CreatePortForwardRequest {
            name: Some("Connector LAN UDP".into()),
            asset_id: Some(join_b.primary_asset_id.clone()),
            dst_node_id: None,
            proto: Some("udp".into()),
            listen_addr: Some("127.0.0.1:0".into()),
            local_port: None,
            expose_lan: Some(false),
            remote_host: Some("127.0.0.2".into()),
            remote_port: Some(udp_connector_addr.port()),
            persist: Some(false),
        })
        .await
        .expect("create Connector UDP forward");
    let udp_conn_bound: SocketAddr = udp_conn_fwd.bound_addr.as_ref().unwrap().parse().unwrap();
    {
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sock
            .send_to(b"hello-connector-udp", udp_conn_bound)
            .await
            .unwrap();
        let mut rbuf = [0u8; 128];
        let (n, _) = tokio::time::timeout(Duration::from_secs(3), client_sock.recv_from(&mut rbuf))
            .await
            .expect("connector UDP reply timeout")
            .unwrap();
        assert_eq!(&rbuf[..n], b"echo:hello-connector-udp");
    }

    // Verify live counters & path telemetry via GET /api/local/forwards
    tokio::time::sleep(Duration::from_millis(80)).await;
    let listed = pf_client.list().await.unwrap();
    assert_eq!(listed.len(), 3);
    let tcp_view = listed.iter().find(|x| x.id == tcp_fwd.id).unwrap();
    assert!(tcp_view.total_conns >= 1);
    assert!(tcp_view.bytes_tx >= 21);
    assert!(tcp_view.bytes_rx >= 21);
    assert!(matches!(
        tcp_view.path_kind.as_deref(),
        Some("direct") | Some("relay")
    ));
    let udp_conn_view = listed.iter().find(|x| x.id == udp_conn_fwd.id).unwrap();
    assert!(udp_conn_view.bytes_tx >= 19);
    assert!(udp_conn_view.bytes_rx >= 24);

    // Verify toggle pause -> stopped & resume -> listening
    let paused = pf_client.toggle(&tcp_fwd.id, Some(false)).await.unwrap();
    assert!(!paused.enabled);
    assert_eq!(paused.status, "stopped");
    assert!(paused.bound_addr.is_none());

    let resumed = pf_client.toggle(&tcp_fwd.id, Some(true)).await.unwrap();
    assert!(resumed.enabled);
    assert!(resumed.bound_addr.is_some());

    // Verify persistence file wrote ONLY the `persist: true` rule and can be restored cleanly!
    assert!(store_file.is_file(), "forwards.json must be written for persisted rules");
    let fresh_mgr = PortForwardManager::new(
        keys_a.node_id(),
        node_a.control().clone(),
        node_a.endpoint().clone(),
        keys_a.clone(),
        Arc::new(std::sync::RwLock::new(vec![])),
        Some(store_file.clone()),
    );
    fresh_mgr.restore_persisted().await;
    let restored = fresh_mgr.list().await;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, tcp_fwd.id);
    assert!(restored[0].bound_addr.is_some());
    fresh_mgr.stop_all().await;

    // Delete all 3 forwards via DELETE /api/local/forwards/{id}
    for id in [&tcp_fwd.id, &udp_lb_fwd.id, &udp_conn_fwd.id] {
        pf_client.remove(id).await.unwrap();
    }
    assert!(pf_client.list().await.unwrap().is_empty());

    // ── PART 3: ControllerSession::start_local_udp_port_forward (`moralink connect --proto udp`) ─
    let ctl_keys = Arc::new(NodeKeypair::generate());
    let ctl_session =
        ControllerSession::connect(&server_url, login.access_key.clone(), ctl_keys)
            .await
            .unwrap();
    let rule = TargetRule::new(
        Some("127.0.0.2".into()),
        PortProtocol::Udp,
        udp_connector_addr.port(),
        udp_connector_addr.port(),
    )
    .unwrap();
    let ctl_link = ctl_session
        .connect_asset(
            &join_b.primary_asset_id,
            CapabilitySet::from_iter([Capability::PortForward]),
            vec![rule],
            false,
        )
        .await
        .unwrap();
    let ctl_udp_fwd = ControllerSession::start_local_udp_port_forward(
        ctl_link.clone(),
        "127.0.0.1:0".parse().unwrap(),
        "127.0.0.2".into(),
        udp_connector_addr.port(),
    )
    .await
    .unwrap();
    {
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sock
            .send_to(b"ctl-udp-ok", ctl_udp_fwd.local_addr())
            .await
            .unwrap();
        let mut rbuf = [0u8; 64];
        let (n, _) = tokio::time::timeout(Duration::from_secs(3), client_sock.recv_from(&mut rbuf))
            .await
            .expect("ctl UDP reply timeout")
            .unwrap();
        assert_eq!(&rbuf[..n], b"echo:ctl-udp-ok");
    }
    ctl_udp_fwd.stop().await;
    ctl_link.close().await;

    // Clean shutdown
    let _ = std::fs::remove_dir_all(&tmp_dir);
    stream_host_task.abort();
    tcp_echo_task.abort();
    udp_lb_task.abort();
    udp_conn_task.abort();
    node_a.shutdown();
    node_b.shutdown();
    server.shutdown();
}

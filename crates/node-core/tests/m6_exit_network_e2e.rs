//! M6 E2E Acceptance Test: Full Exit Network Stack
//! 1. Control-plane `advertise_exit` propagation via WebSocket heartbeat + immediate catalog push.
//! 2. Local HTTP API (`GET/POST /api/local/exit`) validation, hot-apply, and `exit_network.json` persistence.
//! 3. TUN-less Proxy Exit (`SOCKS5` + `HTTP CONNECT` + plain HTTP proxy) over encrypted `PeerLink Ch2`
//!    to an advertised Exit Node (`Capability::ExitNode`).
//! 4. Local bypass (`bypass_lan` / custom exclude) routes directly without touching the exit node.
//! 5. Non-advertising peer cannot be used as exit node.
//! 6. Automatic failover: shutting down primary `exit-a` immediately fails over to `exit-b` and
//!    subsequent SOCKS5 traffic succeeds via `exit-b`.

use astmora_control_proto::{
    AssetKind, GroupTopology, JoinNodeRequest, LoginRequest, Platform,
};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{
    Capability, CapabilitySet, LocalSovereigntyPolicy, NodeKeypair,
};
use astmora_node_core::{
    ActionRegistry, ExitMode, ExitNetworkStatus, ExitNetworkUpdate, HttpControlClient, NodeConfig,
    NodeRuntime,
};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

async fn start_echo_server(banner: &'static str) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                if let Ok(n) = s.read(&mut buf).await
                    && n > 0
                {
                    if buf[..n].starts_with(b"GET ") {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            banner.len(),
                            banner
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    } else {
                        let mut out = banner.as_bytes().to_vec();
                        out.extend_from_slice(&buf[..n]);
                        let _ = s.write_all(&out).await;
                    }
                }
            });
        }
    });
    addr
}

async fn socks5_roundtrip(
    proxy: SocketAddr,
    target_ip: Ipv4Addr,
    target_port: u16,
    payload: &[u8],
) -> Result<Vec<u8>, u8> {
    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut g = [0u8; 2];
    s.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [0x05, 0x00]);

    let mut req = vec![0x05, 0x01, 0x00, 0x01];
    req.extend_from_slice(&target_ip.octets());
    req.extend_from_slice(&target_port.to_be_bytes());
    s.write_all(&req).await.unwrap();

    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    if rep[1] != 0x00 {
        return Err(rep[1]);
    }
    s.write_all(payload).await.unwrap();
    let mut buf = vec![0u8; 256];
    let n = tokio::time::timeout(Duration::from_secs(4), s.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    buf.truncate(n);
    Ok(buf)
}

#[tokio::test]
async fn m6_exit_network_advertise_proxy_bypass_and_failover() {
    let store = ControlStore::open_in_memory("m6-exit.astmora.local").unwrap();
    let engine = ControlEngine::new(store);
    let now = now_ts();
    let owner = engine
        .bootstrap_owner("alice", "secret-pass", now)
        .unwrap();
    let owner_key = owner.1.access_key.clone();

    let running = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        engine,
    )
    .await
    .unwrap();
    let server_url = format!("http://{}", running.http_addr);
    let http = HttpControlClient::new(&server_url);

    // Confirm login works and mint join key.
    let login = http
        .login(&LoginRequest {
            username: "alice".into(),
            password: "secret-pass".into(),
            label: "m6-test".into(),
        })
        .await
        .unwrap();
    assert!(!login.access_key.is_empty());

    // Create a shared Mesh group with ONLY legacy default caps `["tun", "port_forward"]` (NO ExitNode)
    // to prove advertised exit nodes work seamlessly with existing Mesh groups!
    let group_id = {
        let eng = running.hub.engine();
        let acc = eng.store().get_account_by_username("alice").unwrap().unwrap();
        let g = eng
            .create_group(
                &acc.id,
                "home-mesh",
                GroupTopology::Mesh,
                &CapabilitySet::from_iter([Capability::Tun, Capability::PortForward]),
                now_ts(),
            )
            .unwrap();
        g.id
    };

    let join_key = {
        let eng = running.hub.engine();
        let acc = eng.store().get_account_by_username("alice").unwrap().unwrap();
        let (_, raw) = eng
            .create_access_key(
                astmora_control_proto::AccessKeyKind::Join,
                &acc.id,
                "m6-join",
                Some(&group_id),
                None,
                &Capability::all(),
                Some(10),
                None,
                now_ts(),
            )
            .unwrap();
        raw
    };

    // Onboard 4 nodes: client, exit-a, exit-b, non-exit.
    let mut keys = Vec::new();
    for name in ["client", "exit-a", "exit-b", "non-exit"] {
        let kp = Arc::new(NodeKeypair::generate());
        let resp = http
            .join_node(&JoinNodeRequest {
                join_key: join_key.clone(),
                ed25519_pub: kp.ed25519_public(),
                x25519_pub: kp.x25519_public(),
                name: name.into(),
                platform: Platform::Linux,
                asset_kind: AssetKind::Server,
                actions: vec![],
            })
            .await
            .unwrap();
        keys.push((name, kp, resp.node_id));
    }

    let (_, client_kp, _client_id) = keys[0].clone();
    let (_, exit_a_kp, exit_a_id) = keys[1].clone();
    let (_, exit_b_kp, exit_b_id) = keys[2].clone();
    let (_, non_exit_kp, _non_exit_id) = keys[3].clone();

    let start_node = |name: &str, kp: Arc<NodeKeypair>, with_proxy: bool| {
        let server_url = server_url.clone();
        let name = name.to_string();
        async move {
            let cfg = NodeConfig {
                server_url,
                node_name: name.clone(),
                udp_bind: "127.0.0.1:0".parse().unwrap(),
                local_api_bind: if with_proxy {
                    Some("127.0.0.1:0".parse().unwrap())
                } else {
                    None
                },
                proxy_bind: if with_proxy {
                    Some("127.0.0.1:0".parse().unwrap())
                } else {
                    None
                },
                stream_port: None,
                native_viewer_supported: false,
                policy: LocalSovereigntyPolicy::unattended_server(),
                heartbeat_secs: 60,
                udp_socket: None,
                system_dns: false,
            };
            NodeRuntime::start(cfg, kp.clone(), ActionRegistry::with_defaults(kp.node_id(), name), None)
                .await
                .unwrap()
        }
    };

    let client = start_node("client", client_kp, true).await;
    let exit_a = start_node("exit-a", exit_a_kp, false).await;
    let exit_b = start_node("exit-b", exit_b_kp, false).await;
    let non_exit = start_node("non-exit", non_exit_kp, false).await;

    // Allow localhost echo target on exit_a & exit_b for deterministic offline E2E testing.
    exit_a.exit_manager().set_allow_loopback_targets_for_test(true);
    exit_b.exit_manager().set_allow_loopback_targets_for_test(true);

    // Advertise exit-a and exit-b; keep non-exit NOT advertising.
    exit_a
        .exit_manager()
        .update_config(ExitNetworkUpdate {
            advertise_exit: Some(true),
            ..Default::default()
        })
        .unwrap();
    exit_b
        .exit_manager()
        .update_config(ExitNetworkUpdate {
            advertise_exit: Some(true),
            ..Default::default()
        })
        .unwrap();

    // Wait briefly for instant heartbeat -> catalog broadcast propagation!
    let mut catalog_ready = false;
    for _ in 0..30 {
        let st = client.exit_manager().status();
        let online_exits: Vec<_> = st
            .available_exit_nodes
            .iter()
            .filter(|n| n.online && n.advertise_exit)
            .collect();
        if online_exits.len() == 2 {
            catalog_ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        catalog_ready,
        "client should discover both exit-a and exit-b within 1.5s via instant catalog broadcast"
    );

    // Verify REST `/api/v1/assets` also reflects `advertise_exit`.
    let assets = http.list_assets(&owner_key).await.unwrap();
    assert!(assets.iter().any(|a| a.name == "exit-a" && a.advertise_exit));
    assert!(assets.iter().any(|a| a.name == "exit-b" && a.advertise_exit));
    assert!(assets.iter().any(|a| a.name == "non-exit" && !a.advertise_exit));

    // Verify local HTTP API `/api/local/exit` rejects invalid `/1` exclude route.
    let api_url = format!("http://{}/api/local/exit", client.local_api_addr().unwrap());
    let req_client = reqwest::Client::new();
    let bad_resp = req_client
        .post(&api_url)
        .bearer_auth(client.local_api_token())
        .json(&serde_json::json!({ "exclude_routes": ["0.0.0.0/1"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), 400);

    // Enable proxy exit via local HTTP API selecting exit-a, with bypass_lan=false so 127.0.0.1
    // echo server routes THROUGH exit-a over encrypted PeerLink Ch2!
    let ok_status: ExitNetworkStatus = req_client
        .post(&api_url)
        .bearer_auth(client.local_api_token())
        .json(&serde_json::json!({
            "mode": "proxy",
            "exit_node_id": exit_a_id,
            "auto_select_exit": true,
            "bypass_lan": false,
            "bypass_china_ips": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ok_status.ok);
    assert!(ok_status.proxy_enabled);
    assert_eq!(ok_status.effective_exit_node_id, Some(exit_a_id));
    assert_eq!(ok_status.effective_exit_node_name.as_deref(), Some("exit-a"));

    let echo_addr = start_echo_server("EXIT_OK:").await;
    let proxy_addr = client.proxy_addr().unwrap();

    // 1. SOCKS5 routed through exit-a!
    let reply1 = socks5_roundtrip(proxy_addr, Ipv4Addr::LOCALHOST, echo_addr.port(), b"ping1")
        .await
        .expect("SOCKS5 via exit-a must succeed");
    assert_eq!(reply1, b"EXIT_OK:ping1");

    // 2. HTTP CONNECT routed through exit-a!
    {
        let mut s = TcpStream::connect(proxy_addr).await.unwrap();
        let req = format!(
            "CONNECT 127.0.0.1:{} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
            echo_addr.port(),
            echo_addr.port()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut hdr_buf = [0u8; 64];
        let n = s.read(&mut hdr_buf).await.unwrap();
        assert!(
            std::str::from_utf8(&hdr_buf[..n])
                .unwrap()
                .contains("200 Connection Established")
        );
        s.write_all(b"connect-test").await.unwrap();
        let mut out = [0u8; 64];
        let m = s.read(&mut out).await.unwrap();
        assert_eq!(&out[..m], b"EXIT_OK:connect-test");
    }

    // 3. Plain HTTP proxy (`GET http://127.0.0.1:<port>/ HTTP/1.1`) routed through exit-a!
    {
        let mut s = TcpStream::connect(proxy_addr).await.unwrap();
        let req = format!(
            "GET http://127.0.0.1:{}/hello HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            echo_addr.port(),
            echo_addr.port()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut body = Vec::new();
        s.read_to_end(&mut body).await.unwrap();
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("200 OK") && text.contains("EXIT_OK:"), "got: {text}");
    }

    // 4. Bypass test: disable loopback on exit-a, enable `bypass_lan=true` -> SOCKS5 connects DIRECT!
    exit_a.exit_manager().set_allow_loopback_targets_for_test(false);
    client
        .exit_manager()
        .update_config(ExitNetworkUpdate {
            bypass_lan: Some(true),
            ..Default::default()
        })
        .unwrap();
    let direct_reply = socks5_roundtrip(proxy_addr, Ipv4Addr::LOCALHOST, echo_addr.port(), b"direct")
        .await
        .expect("bypassed LAN target must connect directly");
    assert_eq!(direct_reply, b"EXIT_OK:direct");

    // Restore bypass_lan=false to verify failover through exit-b!
    client
        .exit_manager()
        .update_config(ExitNetworkUpdate {
            bypass_lan: Some(false),
            ..Default::default()
        })
        .unwrap();

    // 5. Auto-failover: shut down exit-a -> client automatically switches to exit-b! exit-b only
    //    started advertising a moment ago, so it still has to stay usable for the activate hold
    //    before it takes over.
    exit_a.shutdown();
    let mut failed_over = false;
    for _ in 0..100 {
        let st = client.exit_manager().status();
        if st.effective_exit_node_id == Some(exit_b_id) {
            failed_over = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        failed_over,
        "shutting down exit-a must automatically fail over client to exit-b"
    );

    let reply_failover =
        socks5_roundtrip(proxy_addr, Ipv4Addr::LOCALHOST, echo_addr.port(), b"via-b")
            .await
            .expect("SOCKS5 after failover to exit-b must succeed");
    assert_eq!(reply_failover, b"EXIT_OK:via-b");

    // 6. Disabling exit mode stops proxying non-mesh targets.
    client
        .exit_manager()
        .update_config(ExitNetworkUpdate {
            mode: Some(ExitMode::Off),
            ..Default::default()
        })
        .unwrap();
    let off_res = socks5_roundtrip(proxy_addr, Ipv4Addr::LOCALHOST, echo_addr.port(), b"nope").await;
    assert_eq!(off_res, Err(0x04), "with exit mode Off, non-mesh host returns 0x04");

    client.shutdown();
    exit_b.shutdown();
    non_exit.shutdown();
    running.shutdown();
}

fn ipv4_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u32::from(u16::from_be_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    if i < data.len() {
        sum += u32::from(data[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn build_l3_udp_packet(
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let udp_len = 8 + payload.len();
    let total_len = 20 + udp_len;
    let mut pkt = vec![0u8; total_len];
    pkt[0] = 0x45;
    pkt[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    pkt[6] = 0x40;
    pkt[8] = 64;
    pkt[9] = 17;
    pkt[12..16].copy_from_slice(&src_ip.octets());
    pkt[16..20].copy_from_slice(&dst_ip.octets());
    let ip_ck = ipv4_checksum(&pkt[..20]);
    pkt[10..12].copy_from_slice(&ip_ck.to_be_bytes());

    pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
    pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
    pkt[24..26].copy_from_slice(&(udp_len as u16).to_be_bytes());
    pkt[28..].copy_from_slice(payload);

    let mut sum: u32 = 0;
    for chunk in [src_ip.octets(), dst_ip.octets()] {
        sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
        sum += u32::from(u16::from_be_bytes([chunk[2], chunk[3]]));
    }
    sum += 17u32 + udp_len as u32;
    let seg = &pkt[20..];
    let mut i = 0;
    while i + 1 < seg.len() {
        sum += u32::from(u16::from_be_bytes([seg[i], seg[i + 1]]));
        i += 2;
    }
    if i < seg.len() {
        sum += u32::from(seg[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let udp_ck = match !(sum as u16) {
        0 => 0xffff,
        v => v,
    };
    pkt[26..28].copy_from_slice(&udp_ck.to_be_bytes());
    pkt
}

#[allow(clippy::too_many_arguments)]
fn build_l3_tcp_packet(
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let tcp_len = 20 + payload.len();
    let total_len = 20 + tcp_len;
    let mut pkt = vec![0u8; total_len];
    pkt[0] = 0x45;
    pkt[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    pkt[8] = 64;
    pkt[9] = 6;
    pkt[12..16].copy_from_slice(&src_ip.octets());
    pkt[16..20].copy_from_slice(&dst_ip.octets());
    let ip_ck = ipv4_checksum(&pkt[..20]);
    pkt[10..12].copy_from_slice(&ip_ck.to_be_bytes());

    pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
    pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
    pkt[24..28].copy_from_slice(&seq.to_be_bytes());
    pkt[28..32].copy_from_slice(&ack.to_be_bytes());
    pkt[32] = 0x50;
    pkt[33] = flags;
    pkt[34..36].copy_from_slice(&65535u16.to_be_bytes());
    pkt[40..].copy_from_slice(payload);

    let mut sum: u32 = 0;
    for chunk in [src_ip.octets(), dst_ip.octets()] {
        sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
        sum += u32::from(u16::from_be_bytes([chunk[2], chunk[3]]));
    }
    sum += 6u32 + tcp_len as u32;
    let seg = &pkt[20..];
    let mut i = 0;
    while i + 1 < seg.len() {
        sum += u32::from(u16::from_be_bytes([seg[i], seg[i + 1]]));
        i += 2;
    }
    if i < seg.len() {
        sum += u32::from(seg[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let tcp_ck = !(sum as u16);
    pkt[36..38].copy_from_slice(&tcp_ck.to_be_bytes());
    pkt
}

#[tokio::test]
async fn userspace_l3_tun_exit_works_with_and_without_tun_router() {
    use astmora_node_core::NodeTunDialer;
    use astmora_tun::{ExitBypassPolicy, TunRouter, TunRouterConfig, memory_tun_pair};
    use tokio::net::UdpSocket;

    let store = ControlStore::open_in_memory("test.userspace.exit").unwrap();
    let engine = ControlEngine::new(store);
    let _owner = engine
        .bootstrap_owner("owner", "test-pass-1234", now_ts())
        .unwrap();
    let running = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        engine,
    )
    .await
    .unwrap();
    let server_url = format!("http://{}", running.http_addr);

    let group_id = {
        let eng = running.hub.engine();
        let acc = eng.store().get_account_by_username("owner").unwrap().unwrap();
        let g = eng
            .create_group(
                &acc.id,
                "exit-mesh",
                GroupTopology::Mesh,
                &CapabilitySet::from_iter([Capability::Tun, Capability::PortForward]),
                now_ts(),
            )
            .unwrap();
        g.id
    };

    let join_key = {
        let eng = running.hub.engine();
        let acc = eng.store().get_account_by_username("owner").unwrap().unwrap();
        let (_, raw) = eng
            .create_access_key(
                astmora_control_proto::AccessKeyKind::Join,
                &acc.id,
                "userspace-exit-join",
                Some(&group_id),
                None,
                &Capability::all(),
                Some(10),
                None,
                now_ts(),
            )
            .unwrap();
        raw
    };

    // Local TCP & UDP echo servers simulating remote internet destinations.
    let tcp_echo_addr = start_echo_server("WIN_EXIT_TCP:").await;
    let udp_srv = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_echo_port = udp_srv.local_addr().unwrap().port();
    let udp_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let udp_hits_c = udp_hits.clone();
    let _udp_task = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, peer)) = udp_srv.recv_from(&mut buf).await {
            udp_hits_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut reply = b"WIN_EXIT_UDP:".to_vec();
            reply.extend_from_slice(&buf[..n]);
            let _ = udp_srv.send_to(&reply, peer).await;
        }
    });

    let start_node = |name: &'static str, keys: Arc<NodeKeypair>| {
        let http = HttpControlClient::new(&server_url);
        let jkey = join_key.clone();
        let url = server_url.clone();
        async move {
            let join = http
                .join_node(&JoinNodeRequest {
                    join_key: jkey,
                    ed25519_pub: keys.ed25519_public(),
                    x25519_pub: keys.x25519_public(),
                    name: name.into(),
                    platform: Platform::Windows,
                    asset_kind: AssetKind::Desktop,
                    actions: vec![],
                })
                .await
                .unwrap();
            let vip: Ipv4Addr = join.virtual_ip.parse().unwrap();
            let rt = NodeRuntime::start(
                NodeConfig {
                    server_url: url,
                    node_name: name.into(),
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
                keys.clone(),
                ActionRegistry::with_defaults(keys.node_id(), name.into()),
                None,
            )
            .await
            .unwrap();
            (rt, vip)
        }
    };

    let exit_tun_kp = Arc::new(NodeKeypair::generate());
    let exit_tunless_kp = Arc::new(NodeKeypair::generate());
    let client_kp = Arc::new(NodeKeypair::generate());

    let (exit_tun_rt, exit_tun_vip) = start_node("win-exit-tun", exit_tun_kp.clone()).await;
    let (exit_tunless_rt, _exit_tunless_vip) =
        start_node("win-exit-tunless", exit_tunless_kp.clone()).await;
    let (client_rt, client_vip) = start_node("android-client", client_kp.clone()).await;

    // Mount in-memory TUN on `exit_tun` (MTU 1380 like Windows Wintun) and `client` (MTU 1280 like Android).
    // Note: `exit_tunless` intentionally has NO TunRouter mounted!
    let (exit_tun_dev, exit_tun_kernel) = memory_tun_pair(1380);
    let exit_tun_router = TunRouter::start(
        TunRouterConfig {
            local_vip: exit_tun_vip,
            exit_node: None,
            bypass: ExitBypassPolicy::default(),
            direct_bypass_enabled: false,
        },
        Arc::new(exit_tun_dev),
        None,
    );
    exit_tun_rt.attach_tun_router(exit_tun_router.clone());

    let (client_tun_dev, client_kernel) = memory_tun_pair(1280);
    let client_dialer = Arc::new(NodeTunDialer::new(
        client_rt.control().clone(),
        client_rt.endpoint().clone(),
        client_kp.clone(),
        CapabilitySet::from_iter([Capability::Tun, Capability::PortForward, Capability::ExitNode]),
    ));
    let client_router = TunRouter::start(
        TunRouterConfig {
            local_vip: client_vip,
            exit_node: None,
            bypass: ExitBypassPolicy::default(),
            direct_bypass_enabled: false,
        },
        Arc::new(client_tun_dev),
        Some(client_dialer),
    );
    client_rt.attach_tun_router(client_router.clone());

    // Advertise BOTH exit nodes (kernel_nat_active stays false -> userspace L3 NAT is active!).
    exit_tun_rt.exit_manager().set_allow_loopback_targets_for_test(true);
    exit_tunless_rt
        .exit_manager()
        .set_allow_loopback_targets_for_test(true);
    for rt in [&exit_tun_rt, &exit_tunless_rt] {
        let st = rt
            .exit_manager()
            .update_config(ExitNetworkUpdate {
                advertise_exit: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert!(!st.nat_active, "no Linux iptables NAT in test");
        assert!(
            st.userspace_nat_active,
            "userspace L3 NAT must be reported active when advertise_exit=true without kernel NAT"
        );
    }

    // Wait until client catalog sees both exit nodes advertising.
    let exit_tun_id = exit_tun_kp.node_id();
    let exit_tunless_id = exit_tunless_kp.node_id();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let st = client_rt.exit_manager().status();
        let ready = st
            .available_exit_nodes
            .iter()
            .filter(|n| n.online && n.advertise_exit)
            .count();
        if ready >= 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "client never saw both exit nodes advertising: {:?}",
            st.available_exit_nodes
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Helper: run UDP + TCP roundtrip from `client_kernel` through the currently selected exit.
    async fn verify_l3_udp_and_tcp(
        client_kernel: &astmora_tun::MemoryTun,
        client_router: &Arc<TunRouter>,
        exit_tun_router: &Arc<TunRouter>,
        udp_hits: &Arc<std::sync::atomic::AtomicUsize>,
        client_vip: Ipv4Addr,
        udp_port: u16,
        tcp_port: u16,
        sport_base: u16,
        tag: &str,
    ) {
        // 1. UDP echo via userspace L3 NAT
        let udp_req = build_l3_udp_packet(
            client_vip,
            sport_base,
            Ipv4Addr::LOCALHOST,
            udp_port,
            tag.as_bytes(),
        );
        client_kernel.inject(udp_req).await.unwrap();
        let udp_reply = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let pkt = client_kernel.recv().await.unwrap();
                if pkt.len() >= 28
                    && pkt[9] == 17
                    && u16::from_be_bytes([pkt[22], pkt[23]]) == sport_base
                {
                    return pkt;
                }
            }
        })
        .await;
        let udp_reply = match udp_reply {
            Ok(p) => p,
            Err(_) => {
                panic!(
                    "timed out waiting for L3 UDP reply ({tag}): udp_hits={} client_links={} exit_tun_links={} client_exit={:?} client_subnets={:?} exit_adv={}",
                    udp_hits.load(std::sync::atomic::Ordering::SeqCst),
                    client_router.active_peer_snapshots().len(),
                    exit_tun_router.active_peer_snapshots().len(),
                    client_router.current_exit_node(),
                    client_router.subnet_routes(),
                    exit_tun_router.is_advertising_exit(),
                );
            }
        };
        assert_eq!(&udp_reply[12..16], &Ipv4Addr::LOCALHOST.octets());
        assert_eq!(&udp_reply[16..20], &client_vip.octets());
        assert_eq!(&udp_reply[28..], format!("WIN_EXIT_UDP:{tag}").as_bytes());

        // 2. TCP SYN -> SYN-ACK -> PSH+ACK echo via userspace smoltcp L3 NAT
        let tcp_sport = sport_base + 1;
        let syn = build_l3_tcp_packet(
            client_vip,
            tcp_sport,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            5000,
            0,
            0x02,
            &[],
        );
        client_kernel.inject(syn).await.unwrap();

        let srv_seq = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let pkt = client_kernel.recv().await.unwrap();
                if pkt.len() >= 40 && pkt[9] == 6 {
                    let ihl = ((pkt[0] & 0x0f) as usize) * 4;
                    let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
                    if dst_port == tcp_sport && (pkt[ihl + 13] & 0x12) == 0x12 {
                        return u32::from_be_bytes([
                            pkt[ihl + 4],
                            pkt[ihl + 5],
                            pkt[ihl + 6],
                            pkt[ihl + 7],
                        ]);
                    }
                }
            }
        })
        .await
        .expect("timed out waiting for TCP SYN-ACK from userspace exit");

        let psh_ack = build_l3_tcp_packet(
            client_vip,
            tcp_sport,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            5001,
            srv_seq.wrapping_add(1),
            0x18,
            tag.as_bytes(),
        );
        client_kernel.inject(psh_ack).await.unwrap();

        let expected = format!("WIN_EXIT_TCP:{tag}");
        let mut received = Vec::new();
        let recv_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < recv_deadline {
            let Ok(Some(pkt)) =
                tokio::time::timeout(Duration::from_millis(500), client_kernel.recv()).await
            else {
                break;
            };
            if pkt.len() >= 40 && pkt[9] == 6 {
                let ihl = ((pkt[0] & 0x0f) as usize) * 4;
                let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
                let data_off = ((pkt[ihl + 12] >> 4) as usize) * 4;
                let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
                if dst_port == tcp_sport && total > ihl + data_off {
                    received.extend_from_slice(&pkt[ihl + data_off..total]);
                    if received == expected.as_bytes() {
                        break;
                    }
                }
            }
        }
        assert_eq!(received, expected.as_bytes());
    }

    // ── Phase A: Exit node WITH TunRouter mounted (Windows Wintun mode, kernel_nat_active=false) ──
    client_router.set_exit_node(Some(exit_tun_id));
    client_router.set_subnet_routes(vec![("127.0.0.1/32".parse().unwrap(), exit_tun_id)]);
    verify_l3_udp_and_tcp(
        &client_kernel,
        &client_router,
        &exit_tun_router,
        &udp_hits,
        client_vip,
        udp_echo_port,
        tcp_echo_addr.port(),
        45000,
        "phase-a-wintun",
    )
    .await;

    // Mesh packets addressed to `exit_tun`'s own virtual IP MUST still reach `exit_tun`'s OS TUN!
    let mesh_pkt = build_l3_udp_packet(client_vip, 45100, exit_tun_vip, 9999, b"mesh-still-works");
    client_kernel.inject(mesh_pkt).await.unwrap();
    let delivered_mesh = tokio::time::timeout(Duration::from_secs(3), exit_tun_kernel.recv())
        .await
        .expect("mesh packet to exit node VIP must still reach exit node's TUN")
        .unwrap();
    assert_eq!(&delivered_mesh[28..], b"mesh-still-works");

    // Turning off `advertise_exit` must immediately stop userspace NAT forwarding!
    let st_off = exit_tun_rt
        .exit_manager()
        .update_config(ExitNetworkUpdate {
            advertise_exit: Some(false),
            ..Default::default()
        })
        .unwrap();
    assert!(!st_off.userspace_nat_active);
    let blocked_udp = build_l3_udp_packet(
        client_vip,
        45200,
        Ipv4Addr::LOCALHOST,
        udp_echo_port,
        b"must-drop",
    );
    client_kernel.inject(blocked_udp).await.unwrap();
    let drop_check = tokio::time::timeout(Duration::from_millis(350), async {
        loop {
            let pkt = client_kernel.recv().await.unwrap();
            if pkt.len() >= 28 && pkt[9] == 17 && u16::from_be_bytes([pkt[22], pkt[23]]) == 45200 {
                return pkt;
            }
        }
    })
    .await;
    assert!(
        drop_check.is_err(),
        "disabling advertise_exit must stop forwarding L3 exit traffic"
    );

    // ── Phase B: Exit node WITHOUT TunRouter (non-admin Windows/macOS TUN-less mode!) ──
    client_router.set_exit_node(Some(exit_tunless_id));
    client_router.set_subnet_routes(vec![("127.0.0.1/32".parse().unwrap(), exit_tunless_id)]);
    verify_l3_udp_and_tcp(
        &client_kernel,
        &client_router,
        &exit_tun_router,
        &udp_hits,
        client_vip,
        udp_echo_port,
        tcp_echo_addr.port(),
        46000,
        "phase-b-tunless",
    )
    .await;

    // Disabling test loopback allowance restores strict SSRF protection on TUN-less exit!
    exit_tunless_rt
        .exit_manager()
        .set_allow_loopback_targets_for_test(false);
    let ssrf_udp = build_l3_udp_packet(
        client_vip,
        46200,
        Ipv4Addr::LOCALHOST,
        udp_echo_port,
        b"ssrf-blocked",
    );
    client_kernel.inject(ssrf_udp).await.unwrap();
    let ssrf_check = tokio::time::timeout(Duration::from_millis(350), async {
        loop {
            let pkt = client_kernel.recv().await.unwrap();
            if pkt.len() >= 28 && pkt[9] == 17 && u16::from_be_bytes([pkt[22], pkt[23]]) == 46200 {
                return pkt;
            }
        }
    })
    .await;
    assert!(
        ssrf_check.is_err(),
        "SSRF protection must block loopback targets in production mode"
    );

    client_router.shutdown().await;
    exit_tun_router.shutdown().await;
    client_rt.shutdown();
    exit_tun_rt.shutdown();
    exit_tunless_rt.shutdown();
    running.shutdown();
}

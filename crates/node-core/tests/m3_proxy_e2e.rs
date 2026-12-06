//! M3 E2E Acceptance Test: TUN-less pure-userspace mesh proxy (`SOCKS5` + `HTTP CONNECT`).
//!
//! Proves zero-TUN, zero-root peer-to-peer networking over 1-RTT Noise IK + `Ch2 PortForward`:
//! 1. SOCKS5 by Virtual IP (`100.64.0.x:port`) dials on-demand and forwards TCP traffic.
//! 2. SOCKS5 by Node Name (`node-b:port` / `node-b.moralink:port`) reuses the encrypted PeerLink.
//! 3. HTTP CONNECT (`CONNECT node-b:port HTTP/1.1`) works identically on the same single port.
//! 4. Default Deny: an unlinked Node C outside the `Mesh` group is rejected by the proxy (`0x02`).

use astmora_control_proto::{AccessKeyKind, AssetKind, GroupTopology, JoinNodeRequest, Platform};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{Capability, LocalSovereigntyPolicy, NodeKeypair};
use astmora_node_core::{ActionRegistry, HttpControlClient, NodeConfig, NodeRuntime};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

async fn start_echo_server() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                if let Ok(n) = s.read(&mut buf).await
                    && n > 0
                {
                    let mut out = b"ECHO:".to_vec();
                    out.extend_from_slice(&buf[..n]);
                    let _ = s.write_all(&out).await;
                }
            });
        }
    });
    (port, handle)
}

async fn socks5_roundtrip_ip(
    proxy_addr: std::net::SocketAddr,
    ip: Ipv4Addr,
    port: u16,
    msg: &[u8],
) -> Result<Vec<u8>, u8> {
    let mut s = TcpStream::connect(proxy_addr).await.unwrap();
    s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut g = [0u8; 2];
    s.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [0x05, 0x00]);

    let mut req = vec![0x05, 0x01, 0x00, 0x01];
    req.extend_from_slice(&ip.octets());
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await.unwrap();

    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    if rep[1] != 0x00 {
        return Err(rep[1]);
    }
    s.write_all(msg).await.unwrap();
    let mut out = vec![0u8; 64];
    let n = s.read(&mut out).await.unwrap();
    out.truncate(n);
    Ok(out)
}

async fn socks5_roundtrip_domain(
    proxy_addr: std::net::SocketAddr,
    domain: &str,
    port: u16,
    msg: &[u8],
) -> Result<Vec<u8>, u8> {
    let mut s = TcpStream::connect(proxy_addr).await.unwrap();
    s.write_all(&[0x05, 0x01, 0x00]).await.unwrap();
    let mut g = [0u8; 2];
    s.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [0x05, 0x00]);

    let mut req = vec![0x05, 0x01, 0x00, 0x03, domain.len() as u8];
    req.extend_from_slice(domain.as_bytes());
    req.extend_from_slice(&port.to_be_bytes());
    s.write_all(&req).await.unwrap();

    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    if rep[1] != 0x00 {
        return Err(rep[1]);
    }
    s.write_all(msg).await.unwrap();
    let mut out = vec![0u8; 64];
    let n = s.read(&mut out).await.unwrap();
    out.truncate(n);
    Ok(out)
}

#[tokio::test]
async fn m3_tunless_socks5_and_http_connect_mesh_proxy_and_default_deny() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("m3-proxy.astmora.local").unwrap();
    let eng = ControlEngine::new(store);
    let (acc, _login) = eng.bootstrap_owner("owner", "Pass#1234", now).unwrap();
    let (_, join_key) = eng
        .create_access_key(
            AccessKeyKind::Join,
            &acc.id,
            "m3-join",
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

    let keys_a = Arc::new(NodeKeypair::generate());
    let keys_b = Arc::new(NodeKeypair::generate());
    let keys_c = Arc::new(NodeKeypair::generate());

    let join_a = http
        .join_node(&JoinNodeRequest {
            join_key: join_key.clone(),
            ed25519_pub: keys_a.ed25519_public(),
            x25519_pub: keys_a.x25519_public(),
            name: "node-a".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Desktop,
            actions: vec![],
        })
        .await
        .unwrap();
    let join_b = http
        .join_node(&JoinNodeRequest {
            join_key: join_key.clone(),
            ed25519_pub: keys_b.ed25519_public(),
            x25519_pub: keys_b.x25519_public(),
            name: "node-b".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Server,
            actions: vec![],
        })
        .await
        .unwrap();
    let join_c = http
        .join_node(&JoinNodeRequest {
            join_key,
            ed25519_pub: keys_c.ed25519_public(),
            x25519_pub: keys_c.x25519_public(),
            name: "node-c".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Server,
            actions: vec![],
        })
        .await
        .unwrap();

    // Put ONLY node-a and node-b into a Mesh group; node-c remains isolated (Default Deny!).
    {
        let eng = server.hub.engine();
        let grp = eng
            .create_group(
                &acc.id,
                "mesh-ab",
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

    let (echo_port, echo_task) = start_echo_server().await;

    // Start Node B and Node C (NO TUN)
    let node_b = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "node-b".into(),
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
        ActionRegistry::with_defaults(keys_b.node_id(), "node-b".into()),
        None,
    )
    .await
    .unwrap();
    let node_c = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "node-c".into(),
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
        keys_c.clone(),
        ActionRegistry::with_defaults(keys_c.node_id(), "node-c".into()),
        None,
    )
    .await
    .unwrap();

    // Start Node A (NO TUN, ONLY `--socks5` userspace proxy!)
    let node_a = NodeRuntime::start(
        NodeConfig {
            server_url,
            node_name: "node-a".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: None,
            proxy_bind: Some("127.0.0.1:0".parse().unwrap()),
            stream_port: None,
            native_viewer_supported: false,
            policy: LocalSovereigntyPolicy::unattended_server(),
            heartbeat_secs: 60,
            udp_socket: None,
            system_dns: false,
        },
        keys_a.clone(),
        ActionRegistry::with_defaults(keys_a.node_id(), "node-a".into()),
        None,
    )
    .await
    .unwrap();
    let proxy_addr = node_a.proxy_addr().expect("userspace proxy listening");

    // Allow initial AssetCatalogSnapshot push to arrive.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let vip_b: Ipv4Addr = join_b.virtual_ip.parse().unwrap();
    let vip_c: Ipv4Addr = join_c.virtual_ip.parse().unwrap();

    // 1. SOCKS5 by Virtual IP
    let res1 = socks5_roundtrip_ip(proxy_addr, vip_b, echo_port, b"hello-ip")
        .await
        .expect("SOCKS5 by VIP should succeed");
    assert_eq!(res1, b"ECHO:hello-ip");

    // 2. SOCKS5 by Node Name (`.moralink` suffix + bare name)
    let res2 = socks5_roundtrip_domain(proxy_addr, "node-b.moralink", echo_port, b"hello-name")
        .await
        .expect("SOCKS5 by domain name should succeed");
    assert_eq!(res2, b"ECHO:hello-name");

    // 3. HTTP CONNECT on the exact same port!
    {
        let mut s = TcpStream::connect(proxy_addr).await.unwrap();
        let req =
            format!("CONNECT node-b:{echo_port} HTTP/1.1\r\nHost: node-b:{echo_port}\r\n\r\n");
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = [0u8; 64];
        let n = s.read(&mut resp).await.unwrap();
        let head = String::from_utf8_lossy(&resp[..n]);
        assert!(
            head.starts_with("HTTP/1.1 200"),
            "unexpected HTTP CONNECT reply: {head}"
        );
        s.write_all(b"hello-http").await.unwrap();
        let n2 = s.read(&mut resp).await.unwrap();
        assert_eq!(&resp[..n2], b"ECHO:hello-http");
    }

    // 4. Default Deny: Node C is not in Mesh group -> SOCKS5 returns 0x02 (not allowed by ruleset)!
    let denied = socks5_roundtrip_ip(proxy_addr, vip_c, echo_port, b"blocked").await;
    assert_eq!(
        denied,
        Err(0x02),
        "unlinked node-c must be rejected with SOCKS5 0x02"
    );

    node_a.shutdown();
    node_b.shutdown();
    node_c.shutdown();
    echo_task.abort();
    server.shutdown();
}

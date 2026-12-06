//! M2 End-to-End On-Demand TUN + Zero-Trust L3/L4 Ingress Firewall + TCP MSS Clamping Test.
//! Runs root-free via `MemoryTun` over real `RunningServer`, real `NodeRuntime`, and Noise IK `PeerLink Ch3`.

use astmora_control_proto::{
    AccessKeyKind, AssetKind, JoinNodeRequest, LinkDestination, LinkDirection, LinkPrincipal,
    Platform, RuleEffect,
};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{
    Capability, CapabilitySet, LocalSovereigntyPolicy, NodeKeypair, PortProtocol, TargetRule,
};
use astmora_node_core::{
    ActionRegistry, HttpControlClient, NodeConfig, NodeRuntime, NodeTunDialer,
};
use astmora_tun::{ExitBypassPolicy, PeerTunEntry, TunRouter, TunRouterConfig, memory_tun_pair};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn build_ipv4_tcp_packet(
    src_ip: Ipv4Addr,
    dst_ip: Ipv4Addr,
    src_port: u16,
    dst_port: u16,
    syn_mss: Option<u16>,
    payload: &[u8],
) -> Vec<u8> {
    let tcp_hdr_len = if syn_mss.is_some() { 24 } else { 20 };
    let total_len = (20 + tcp_hdr_len + payload.len()) as u16;
    let mut pkt = vec![0u8; total_len as usize];
    pkt[0] = 0x45;
    pkt[2..4].copy_from_slice(&total_len.to_be_bytes());
    pkt[8] = 64;
    pkt[9] = 6; // TCP
    pkt[12..16].copy_from_slice(&src_ip.octets());
    pkt[16..20].copy_from_slice(&dst_ip.octets());
    pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
    pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
    pkt[32] = ((tcp_hdr_len / 4) as u8) << 4;
    if let Some(mss) = syn_mss {
        pkt[33] = 0x02; // SYN
        pkt[40] = 2;
        pkt[41] = 4;
        pkt[42..44].copy_from_slice(&mss.to_be_bytes());
    }
    pkt[20 + tcp_hdr_len..].copy_from_slice(payload);
    pkt
}

#[tokio::test]
async fn m2_first_packet_triggers_on_demand_tun_peerlink_and_enforces_l4_port_firewall() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.m2.tun").unwrap();
    let engine = ControlEngine::new(store);
    let (account, _) = engine.bootstrap_owner("alice", "pass-m2", now).unwrap();
    let (_, join_key) = engine
        .create_access_key(
            AccessKeyKind::Join,
            &account.id,
            "m2-join",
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

    // Join Node A (VPS) and Node B (Home-DB).
    let keys_a = Arc::new(NodeKeypair::generate());
    let keys_b = Arc::new(NodeKeypair::generate());

    let join_a = http
        .join_node(&JoinNodeRequest {
            join_key: join_key.clone(),
            ed25519_pub: keys_a.ed25519_public(),
            x25519_pub: keys_a.x25519_public(),
            name: "Node-A".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Server,
            actions: vec![],
        })
        .await
        .unwrap();
    let join_b = http
        .join_node(&JoinNodeRequest {
            join_key,
            ed25519_pub: keys_b.ed25519_public(),
            x25519_pub: keys_b.x25519_public(),
            name: "Node-B".into(),
            platform: Platform::Linux,
            asset_kind: AssetKind::Nas,
            actions: vec![],
        })
        .await
        .unwrap();

    let vip_a: Ipv4Addr = join_a.virtual_ip.parse().unwrap();
    let vip_b: Ipv4Addr = join_b.virtual_ip.parse().unwrap();

    // Configure One-Way interconnect rule: Node-A -> Node-B strictly TCP :5432 ONLY!
    server
        .hub
        .engine()
        .add_link_rule(
            100,
            LinkPrincipal::Node(keys_a.node_id()),
            LinkDestination::Node(keys_b.node_id()),
            LinkDirection::OneWay,
            CapabilitySet::from_iter([Capability::Tun, Capability::PortForward]),
            vec![TargetRule::local_port(PortProtocol::Tcp, 5432).unwrap()],
            RuleEffect::Allow,
        )
        .unwrap();

    let rt_a = NodeRuntime::start(
        NodeConfig {
            server_url: server_url.clone(),
            node_name: "Node-A".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: None,
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: false,
            policy: LocalSovereigntyPolicy::unattended_server(),
            heartbeat_secs: 25,
            udp_socket: None,
            system_dns: false,
        },
        keys_a.clone(),
        ActionRegistry::with_defaults(keys_a.node_id(), "Node-A".into()),
        None,
    )
    .await
    .unwrap();

    let rt_b = NodeRuntime::start(
        NodeConfig {
            server_url,
            node_name: "Node-B".into(),
            udp_bind: "127.0.0.1:0".parse().unwrap(),
            local_api_bind: None,
            proxy_bind: None,
            stream_port: None,
            native_viewer_supported: false,
            policy: LocalSovereigntyPolicy::unattended_server(),
            heartbeat_secs: 25,
            udp_socket: None,
            system_dns: false,
        },
        keys_b.clone(),
        ActionRegistry::with_defaults(keys_b.node_id(), "Node-B".into()),
        None,
    )
    .await
    .unwrap();

    // Attach in-memory TUN devices (MTU = 1280 -> max TCP MSS = 1240) to both nodes.
    let (tun_a_dev, kernel_a) = memory_tun_pair(1280);
    let (tun_b_dev, kernel_b) = memory_tun_pair(1280);

    let dialer_a = Arc::new(NodeTunDialer::new(
        rt_a.control().clone(),
        rt_a.endpoint().clone(),
        keys_a.clone(),
        CapabilitySet::from_iter([Capability::Tun, Capability::PortForward]),
    ));
    let router_a = TunRouter::start(
        TunRouterConfig {
            local_vip: vip_a,
            exit_node: None,
            bypass: ExitBypassPolicy::default(),
            direct_bypass_enabled: false,
        },
        Arc::new(tun_a_dev),
        Some(dialer_a),
    );
    router_a.register_peer(PeerTunEntry {
        node_id: keys_b.node_id(),
        virtual_ip: vip_b,
    });
    rt_a.attach_tun_router(router_a.clone());

    let router_b = TunRouter::start(
        TunRouterConfig {
            local_vip: vip_b,
            exit_node: None,
            bypass: ExitBypassPolicy::default(),
            direct_bypass_enabled: false,
        },
        Arc::new(tun_b_dev),
        None,
    );
    router_b.register_peer(PeerTunEntry {
        node_id: keys_a.node_id(),
        virtual_ip: vip_a,
    });
    rt_b.attach_tun_router(router_b.clone());

    // 1. First packet while Standby triggers on-demand PeerLink + MSS clamp + delivery to Node-B TUN!
    let syn_5432 = build_ipv4_tcp_packet(vip_a, vip_b, 41000, 5432, Some(1460), b"PG");
    kernel_a.inject(syn_5432).await.unwrap();

    let delivered = tokio::time::timeout(Duration::from_secs(5), kernel_b.recv())
        .await
        .expect("timed out waiting for on-demand first packet")
        .expect("tun closed");
    // MSS must have been clamped from 1460 down to 1240 (MTU 1280 - 40)!
    assert_eq!(u16::from_be_bytes([delivered[42], delivered[43]]), 1240);
    assert_eq!(&delivered[44..], b"PG");

    // 2. Unauthorized port (:22 SSH) over the SAME live TUN link is dropped by Node-B's TunFirewall!
    let blocked_ssh = build_ipv4_tcp_packet(vip_a, vip_b, 41001, 22, None, b"SSH");
    kernel_a.inject(blocked_ssh).await.unwrap();

    // 3. Spoofed source IP (100.64.0.99) is dropped by anti-spoofing check!
    let spoofed = build_ipv4_tcp_packet(
        "100.64.0.99".parse().unwrap(),
        vip_b,
        41002,
        5432,
        None,
        b"SPOOF",
    );
    kernel_a.inject(spoofed).await.unwrap();

    // 4. Follow-up authorized packet (:5432) arrives immediately, proving the two forbidden packets were dropped!
    let ok_followup = build_ipv4_tcp_packet(vip_a, vip_b, 41003, 5432, None, b"OK-PG");
    kernel_a.inject(ok_followup).await.unwrap();

    let delivered2 = tokio::time::timeout(Duration::from_secs(2), kernel_b.recv())
        .await
        .expect("timed out waiting for follow-up allowed packet")
        .expect("tun closed");
    assert_eq!(&delivered2[40..], b"OK-PG");

    router_a.shutdown().await;
    router_b.shutdown().await;
    rt_a.shutdown();
    rt_b.shutdown();
    server.shutdown();
}

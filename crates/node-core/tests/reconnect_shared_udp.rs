//! A node pinned to a fixed `--udp-bind` port must come back after the control plane drops it.
//!
//! The reconnect loop shuts the old runtime down and starts a new one right away. Every runtime
//! used to bind the port again while the previous endpoint was still alive, so each retry failed
//! with `Address in use` until the process was restarted. The node process now owns one UDP socket
//! and hands it to each runtime instead.

use astmora_control_proto::{
    AccessKeyKind, AssetKind, GroupTopology, JoinNodeRequest, Platform,
};
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{Capability, CapabilitySet, LocalSovereigntyPolicy, NodeKeypair};
use astmora_node_core::{
    ActionRegistry, HttpControlClient, NodeConfig, NodeRuntime, bind_high_throughput_std_udp,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[tokio::test]
async fn runtime_restarts_on_fixed_udp_port_after_shutdown() {
    let store = ControlStore::open_in_memory("reconnect-udp.astmora.local").unwrap();
    let server = RunningServer::start(
        "127.0.0.1:0".parse().unwrap(),
        Some("127.0.0.1:0".parse().unwrap()),
        vec![],
        ControlEngine::new(store),
    )
    .await
    .unwrap();
    let server_url = format!("http://{}", server.http_addr);

    let keys = Arc::new(NodeKeypair::generate());
    {
        let eng = server.hub.engine();
        let now = now_ts();
        let (owner, _) = eng.bootstrap_owner("alice", "secret-pass", now).unwrap();
        let group = eng
            .create_group(
                &owner.id,
                "mesh",
                GroupTopology::Mesh,
                &CapabilitySet::from_iter([Capability::Tun]),
                now,
            )
            .unwrap();
        let (_, join_key) = eng
            .create_access_key(
                AccessKeyKind::Join,
                &owner.id,
                "join",
                Some(&group.id),
                None,
                &Capability::all(),
                Some(10),
                None,
                now,
            )
            .unwrap();
        drop(eng);
        HttpControlClient::new(&server_url)
            .join_node(&JoinNodeRequest {
                join_key,
                ed25519_pub: keys.ed25519_public(),
                x25519_pub: keys.x25519_public(),
                name: "pinned".into(),
                platform: Platform::Linux,
                asset_kind: AssetKind::Server,
                actions: vec![],
            })
            .await
            .unwrap();
    }

    let udp_socket = Arc::new(
        bind_high_throughput_std_udp("127.0.0.1:0".parse().unwrap()).unwrap(),
    );
    let udp_bind: SocketAddr = udp_socket.local_addr().unwrap();
    let start_runtime = || {
        let udp_socket = udp_socket.clone();
        let keys = keys.clone();
        let server_url = server_url.clone();
        async move {
            NodeRuntime::start(
                NodeConfig {
                    server_url,
                    node_name: "pinned".into(),
                    udp_bind,
                    local_api_bind: None,
                    proxy_bind: None,
                    stream_port: None,
                    native_viewer_supported: false,
                    policy: LocalSovereigntyPolicy::unattended_server(),
                    heartbeat_secs: 60,
                    udp_socket: Some(udp_socket),
                    system_dns: false,
                },
                keys.clone(),
                ActionRegistry::with_defaults(keys.node_id(), "pinned".to_string()),
                None,
            )
            .await
        }
    };

    let first = start_runtime().await.unwrap();
    assert_eq!(first.udp_addr(), udp_bind);

    // Same sequence as the `run` reconnect loop: shut down, then start again at once.
    first.shutdown();
    let second = tokio::time::timeout(Duration::from_secs(20), start_runtime())
        .await
        .unwrap_or_else(|_| panic!("reconnect must not hang on the pinned UDP port"))
        .unwrap_or_else(|e| panic!("reconnect must not fail on the pinned UDP port: {e}"));
    assert_eq!(second.udp_addr(), udp_bind);

    // The old runtime's peer sessions must be gone, so the node id can register again cleanly.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if server.hub.is_node_online(&second.node_id()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the control plane must see the restarted node online");

    second.shutdown();
    server.shutdown();
}

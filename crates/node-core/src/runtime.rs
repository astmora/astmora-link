//! `NodeRuntime` (手脚 / `Node` / `Connector`) and `ControllerSession` (操纵杆 / `Console` / `Controller`).

use crate::actions::ActionRegistry;
use crate::client::{ControlClient, ControlPushEvent, HttpControlClient, NodeCoreError};
use crate::exit_network::{ExitNetworkManager, is_forbidden_proxy_exit_ip};
use crate::latency::{LatencyProber, TunLinks};
use crate::local_console::{
    LocalConsoleState, actions_with_stream, build_local_console_router,
};
use crate::local_dns::LocalDnsServer;
use crate::peer_dial::PeerDialer;
use crate::port_forward::PortForwardManager;
use crate::proxy::{ProxyDirectory, UserspaceProxy};
use crate::remote_acp::RemoteAcpHost;
use crate::udp_tunnel::{
    InboundUdpFlowRegistry, LocalCh1UdpTunnel, handle_inbound_udp_flow_lease,
    spawn_inbound_ch1_udp_dispatcher,
};
use crate::ws_bridge::WebSessionRegistry;
use astmora_control_proto::{
    ActionInvokeRequest, ActionInvokeResponse, AssetSummary, EndpointCandidate, EndpointKind,
};
use astmora_identity::{
    CapabilitySet, InboundConfirmation, InboundMode, LocalSovereigntyPolicy, NodeId, NodeKeypair,
    PortProtocol, TargetRule,
};
use astmora_p2p::{
    ConnectConfig, PeerLink, PeerLinkEndpoint, StreamHeader, StreamKind, read_framed_json,
    write_framed_json,
};
use astmora_tun::{PeerTunEntry, TunPeerLink, TunRouter};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConfig {
    pub server_url: String,
    pub node_name: String,
    pub udp_bind: SocketAddr,
    pub local_api_bind: Option<SocketAddr>,
    #[serde(default)]
    pub proxy_bind: Option<SocketAddr>,
    /// Built-in 60fps streaming host UDP port (e.g. `16890`) hosted by `astmora-node`.
    #[serde(default)]
    pub stream_port: Option<u16>,
    /// Whether this binary includes the built-in `astmora-node viewer` native GPU window.
    #[serde(default)]
    pub native_viewer_supported: bool,
    pub policy: LocalSovereigntyPolicy,
    #[serde(default = "default_heartbeat_secs")]
    pub heartbeat_secs: u64,
    /// Already bound UDP socket reused by every runtime of a long-lived node process. Without it
    /// each runtime binds `udp_bind` itself, so a fixed port stays stuck while an earlier runtime
    /// is still being torn down.
    #[serde(skip)]
    pub udp_socket: Option<Arc<std::net::UdpSocket>>,
    /// Run the built-in split DNS resolver and, while an exit is active, redirect this host's DNS
    /// traffic into it. The redirect needs `CAP_NET_ADMIN`; the resolver runs either way.
    #[serde(default = "default_true")]
    pub system_dns: bool,
}

fn default_true() -> bool {
    true
}

fn default_heartbeat_secs() -> u64 {
    25
}

/// Optional shared resources and paths passed into [`NodeRuntime::start_with_servers_and_extras`]
/// without breaking existing [`NodeConfig`] struct literals across mobile/integration callers.
#[derive(Clone, Default)]
pub struct NodeRuntimeExtras {
    pub acp_runtime: Option<astmora_acp::AcpRuntime>,
    pub state_dir: Option<std::path::PathBuf>,
    pub shared_updater: Option<Arc<crate::updater::SelfUpdater>>,
    pub shared_netcap: Option<Arc<astmora_netcap::NetcapManager>>,
}

/// Live Node/Agent/Connector runtime hosting `PeerLinkEndpoint`, `O(N)` heartbeats,
/// `<1s` revocation enforcement, `Ch2` port-forwarding Connector, Action RPC executor,
/// and unified local loopback HTTP API.
pub struct NodeRuntime {
    node_id: NodeId,
    udp_addr: SocketAddr,
    local_api_addr: Option<SocketAddr>,
    local_api_token: String,
    local_console_state: Arc<LocalConsoleState>,
    proxy: Option<UserspaceProxy>,
    control: Arc<ControlClient>,
    endpoint: Arc<PeerLinkEndpoint>,
    peer_dialer: Arc<PeerDialer>,
    local_dns: Option<Arc<LocalDnsServer>>,
    latency: Arc<LatencyProber>,
    policy: Arc<std::sync::RwLock<LocalSovereigntyPolicy>>,
    actions: ActionRegistry,
    acp_host: Option<RemoteAcpHost>,
    owns_acp_runtime: bool,
    netcap: Arc<astmora_netcap::NetcapManager>,
    owns_netcap: bool,
    port_forwards: Arc<PortForwardManager>,
    exit_manager: Arc<ExitNetworkManager>,
    tun_router: Arc<std::sync::RwLock<Option<Arc<TunRouter>>>>,
    pending_tun_links:
        Arc<std::sync::RwLock<std::collections::HashMap<NodeId, (TunPeerLink, Option<JoinHandle<()>>)>>>,
    cached_peers: Arc<std::sync::RwLock<Vec<PeerTunEntry>>>,
    force_stun_rescan: Arc<AtomicBool>,
    closed_rx: tokio::sync::watch::Receiver<bool>,
    server_urls_rx: tokio::sync::watch::Receiver<(String, Vec<String>)>,
    tasks: Vec<JoinHandle<()>>,
}

impl NodeRuntime {
    pub async fn start(
        cfg: NodeConfig,
        keys: Arc<NodeKeypair>,
        actions: ActionRegistry,
        access_key: Option<String>,
    ) -> Result<Self, NodeCoreError> {
        Self::start_with_advertised_api_port(cfg, keys, actions, access_key, None).await
    }

    /// Starts `NodeRuntime` while optionally advertising an externally hosted local loopback console
    /// port (used by the unified desktop app where `127.0.0.1:16889` persists across reconnects).
    pub async fn start_with_advertised_api_port(
        cfg: NodeConfig,
        keys: Arc<NodeKeypair>,
        actions: ActionRegistry,
        access_key: Option<String>,
        advertised_local_api_port: Option<u16>,
    ) -> Result<Self, NodeCoreError> {
        let candidates = crate::client::dedup_server_urls(&cfg.server_url, &[]);
        Self::start_with_servers(
            cfg,
            candidates,
            keys,
            actions,
            access_key,
            advertised_local_api_port,
        )
        .await
    }

    /// Starts `NodeRuntime` against an HA Server cluster (`server_urls` priority list),
    /// automatically connecting to the live Active Server and pinning all cluster Server IPs
    /// on the underlay bypass list.
    pub async fn start_with_servers(
        cfg: NodeConfig,
        server_urls: Vec<String>,
        keys: Arc<NodeKeypair>,
        actions: ActionRegistry,
        access_key: Option<String>,
        advertised_local_api_port: Option<u16>,
    ) -> Result<Self, NodeCoreError> {
        Self::start_with_servers_and_acp(
            cfg,
            server_urls,
            keys,
            actions,
            access_key,
            advertised_local_api_port,
            None,
        )
        .await
    }

    /// Starts `NodeRuntime` against an HA Server cluster while optionally attaching a shared
    /// `AcpRuntime` (used by the unified desktop console or custom test catalogs).
    pub async fn start_with_servers_and_acp(
        cfg: NodeConfig,
        server_urls: Vec<String>,
        keys: Arc<NodeKeypair>,
        actions: ActionRegistry,
        access_key: Option<String>,
        advertised_local_api_port: Option<u16>,
        acp_runtime: Option<astmora_acp::AcpRuntime>,
    ) -> Result<Self, NodeCoreError> {
        Self::start_with_servers_and_extras(
            cfg,
            server_urls,
            keys,
            actions,
            access_key,
            advertised_local_api_port,
            NodeRuntimeExtras {
                acp_runtime,
                state_dir: None,
                shared_updater: None,
                shared_netcap: None,
            },
        )
        .await
    }

    /// Starts `NodeRuntime` against an HA Server cluster with explicit state directory,
    /// optional shared [`crate::updater::SelfUpdater`], and optional shared `AcpRuntime`.
    pub async fn start_with_servers_and_extras(
        mut cfg: NodeConfig,
        server_urls: Vec<String>,
        keys: Arc<NodeKeypair>,
        actions: ActionRegistry,
        access_key: Option<String>,
        advertised_local_api_port: Option<u16>,
        extras: NodeRuntimeExtras,
    ) -> Result<Self, NodeCoreError> {
        let NodeRuntimeExtras {
            acp_runtime,
            state_dir,
            shared_updater,
            shared_netcap,
        } = extras;
        let candidates = crate::client::dedup_server_urls(&cfg.server_url, &server_urls);
        let control = Arc::new(ControlClient::connect_any(&candidates, &keys, access_key).await?);
        cfg.server_url = control.connected_server_url();
        let all_cluster_urls =
            crate::client::dedup_server_urls(&cfg.server_url, &control.server_urls());
        let endpoint = Arc::new(
            match cfg.udp_socket.clone() {
                Some(socket) => {
                    PeerLinkEndpoint::from_shared_socket(
                        socket,
                        keys.clone(),
                        control.domain_id(),
                        control.server_root_pubkey(),
                        cfg.policy.clone(),
                    )
                    .await?
                }
                None => {
                    PeerLinkEndpoint::bind(
                        cfg.udp_bind,
                        keys.clone(),
                        control.domain_id(),
                        control.server_root_pubkey(),
                        cfg.policy.clone(),
                    )
                    .await?
                }
            },
        );
        let udp_addr = endpoint.local_addr();
        let node_id = keys.node_id();

        let local_listener = if let Some(bind) = cfg.local_api_bind {
            Some(TcpListener::bind(bind).await?)
        } else {
            None
        };
        let local_api_addr = match &local_listener {
            Some(l) => Some(l.local_addr()?),
            None => None,
        };
        let local_api_port = local_api_addr
            .map(|a| a.port())
            .or(advertised_local_api_port);

        let tun_router: Arc<std::sync::RwLock<Option<Arc<TunRouter>>>> =
            Arc::new(std::sync::RwLock::new(None));
        let pending_tun_links: Arc<
            std::sync::RwLock<
                std::collections::HashMap<NodeId, (TunPeerLink, Option<JoinHandle<()>>)>,
            >,
        > = Arc::new(std::sync::RwLock::new(std::collections::HashMap::new()));
        let cached_peers: Arc<std::sync::RwLock<Vec<PeerTunEntry>>> =
            Arc::new(std::sync::RwLock::new(Vec::new()));
        let cached_catalog: Arc<std::sync::RwLock<Vec<AssetSummary>>> =
            Arc::new(std::sync::RwLock::new(Vec::new()));
        let proxy_dir: Arc<std::sync::RwLock<ProxyDirectory>> =
            Arc::new(std::sync::RwLock::new(ProxyDirectory::default()));
        let exit_manager = ExitNetworkManager::new(
            node_id,
            cfg.server_url.clone(),
            control.relay_addrs(),
            proxy_dir.clone(),
            tun_router.clone(),
            cached_catalog.clone(),
            None,
        );
        exit_manager.set_cluster_server_urls(all_cluster_urls.clone());

        let is_compute_host = matches!(
            crate::remote::host_platform(),
            astmora_control_proto::Platform::Windows
                | astmora_control_proto::Platform::Linux
                | astmora_control_proto::Platform::Macos
        );
        let fs_cfg = crate::fs_hands::FsHandsConfig::from_env();
        let (acp_host, owns_acp_runtime) = match acp_runtime {
            Some(rt) => (
                Some(RemoteAcpHost::new(
                    rt,
                    fs_cfg.workspace_root,
                    fs_cfg.read_only,
                )),
                false,
            ),
            None if is_compute_host => {
                let rt = astmora_acp::AcpRuntime::default();
                let _ = rt.rescan();
                (
                    Some(RemoteAcpHost::new(
                        rt,
                        fs_cfg.workspace_root,
                        fs_cfg.read_only,
                    )),
                    true,
                )
            }
            None => (None, false),
        };

        let mut stun_cache = StunDiscoveryCache::default();
        let advertised_endpoints = collect_advertised_endpoints(
            &endpoint,
            udp_addr,
            &cfg.server_url,
            &control.relay_addrs(),
            &mut stun_cache,
        )
        .await;
        let initial_actions = actions_with_stream(&actions, local_api_port, cfg.stream_port);
        let initial_acp_agents = acp_host
            .as_ref()
            .map(RemoteAcpHost::list_agents_json)
            .unwrap_or_default();
        let _ = control.send_heartbeat_with_routes(
            advertised_endpoints.clone(),
            initial_actions.clone(),
            0,
            Some(exit_manager.is_advertising_exit()),
            Some(exit_manager.advertised_routes()),
            initial_acp_agents,
        );

        let mut tasks = Vec::new();
        let force_stun_rescan = Arc::new(AtomicBool::new(false));
        if owns_acp_runtime
            && let Some(ref acp) = acp_host
        {
            tasks.push(acp.runtime().spawn_idle_reaper());
        }

        // 1. Periodic O(N) standby heartbeat + sticky STUN keepalive (full multi-WAN rescan every 5 min
        //    or immediately on WAN IP/port change; steady-state probes only 1 anchor per discovered WAN).
        //    Also wakes immediately whenever `advertise_exit` toggles or OS network changes!
        let hb_ctrl = control.clone();
        let hb_ep = endpoint.clone();
        let hb_actions = actions.clone();
        let hb_acp = acp_host.clone();
        let hb_stream_port = cfg.stream_port;
        let hb_exit_mgr = exit_manager.clone();
        let hb_exit_notify = exit_manager.heartbeat_notify();
        let hb_force_rescan = force_stun_rescan.clone();
        let hb_interval = Duration::from_secs(cfg.heartbeat_secs.max(5));
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(hb_interval);
            tick.tick().await;
            let mut last_endpoints = advertised_endpoints;
            loop {
                let immediate_exit_sync = tokio::select! {
                    _ = tick.tick() => false,
                    _ = hb_exit_notify.notified() => true,
                };
                let force_rescan = hb_force_rescan.swap(false, Ordering::AcqRel);
                let endpoints = if immediate_exit_sync && !force_rescan && !last_endpoints.is_empty() {
                    last_endpoints.clone()
                } else {
                    if force_rescan {
                        stun_cache = StunDiscoveryCache::default();
                    }
                    let cur_server_url = hb_ctrl.connected_server_url();
                    let cur_relays = hb_ctrl.relay_addrs();
                    let eps = collect_advertised_endpoints(
                        &hb_ep,
                        udp_addr,
                        &cur_server_url,
                        &cur_relays,
                        &mut stun_cache,
                    )
                    .await;
                    last_endpoints = eps.clone();
                    eps
                };
                let specs = actions_with_stream(&hb_actions, local_api_port, hb_stream_port);
                let acp_agents = hb_acp
                    .as_ref()
                    .map(RemoteAcpHost::list_agents_json)
                    .unwrap_or_default();
                let _ = hb_ctrl.send_heartbeat_with_routes(
                    endpoints,
                    specs,
                    0,
                    Some(hb_exit_mgr.is_advertising_exit()),
                    Some(hb_exit_mgr.advertised_routes()),
                    acp_agents,
                );
            }
        }));

        // 2. Control push dispatcher (`IncomingHint` -> pre-bind relay; `Revoke` -> <1s kill!; `AssetCatalog` -> sync TUN + Proxy + Exit failover; `Reconnected` -> hot URL/relay sync).
        let (closed_tx, closed_rx) = tokio::sync::watch::channel(false);
        let (server_urls_tx, server_urls_rx) =
            tokio::sync::watch::channel((cfg.server_url.clone(), all_cluster_urls.clone()));
        let push_urls_tx = server_urls_tx.clone();
        let push_ctrl = control.clone();
        let push_ep = endpoint.clone();
        let push_tun = tun_router.clone();
        let push_peers = cached_peers.clone();
        let push_catalog = cached_catalog.clone();
        let push_proxy_dir = proxy_dir.clone();
        let push_exit_mgr = exit_manager.clone();
        let push_actions = actions.clone();
        let push_acp = acp_host.clone();
        let shared_policy = Arc::new(std::sync::RwLock::new(cfg.policy.clone()));
        let push_policy = shared_policy.clone();
        let push_force_rescan = force_stun_rescan.clone();
        let self_node_id = node_id;
        let console_invoke_sem = Arc::new(tokio::sync::Semaphore::new(16));
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = push_ctrl.recv_push().await {
                match ev {
                    ControlPushEvent::IncomingHint {
                        session_id,
                        src_node_id,
                        src_endpoints,
                        relay_addrs,
                        relay_ticket,
                        ..
                    } => {
                        let raw_addrs: Vec<SocketAddr> =
                            src_endpoints.into_iter().map(|e| e.addr).collect();
                        let peer_addrs = push_exit_mgr.filter_direct_candidates(raw_addrs);
                        push_exit_mgr.record_peer_underlay_endpoints(src_node_id, &peer_addrs);
                        if let Err(e) = push_ep
                            .prepare_incoming(
                                session_id,
                                relay_addrs.first().copied(),
                                Some(&relay_ticket),
                                peer_addrs,
                            )
                            .await
                        {
                            debug!(session_id, "prepare_incoming failed: {e}");
                        }
                    }
                    ControlPushEvent::Revoke(push) => {
                        let killed = push_ep.apply_revocation(push.target, push.ts).await;
                        info!(killed, reason = %push.reason, "applied <1s revocation push");
                    }
                    ControlPushEvent::ConsoleInvoke {
                        request_id,
                        asset_id,
                        action,
                        mut params,
                        virtual_display,
                        timeout_ms,
                        granted_caps,
                        ai,
                    } => {
                        // Spawn bounded concurrent task so slow remote commands NEVER head-of-line
                        // block `<1s` Revoke pushes or P2P IncomingHints on the push dispatcher!
                        let sem = console_invoke_sem.clone();
                        let ctrl_c = push_ctrl.clone();
                        let policy_c = push_policy.clone();
                        let actions_c = push_actions.clone();
                        tokio::spawn(async move {
                            let _permit = match sem.acquire_owned().await {
                                Ok(p) => p,
                                Err(_) => return,
                            };
                            if ai && let Some(obj) = params.as_object_mut() {
                                obj.remove("human");
                                obj.remove("force");
                            }
                            let req = ActionInvokeRequest {
                                request_id: request_id.clone(),
                                asset_id,
                                action,
                                params,
                                virtual_display,
                                timeout_ms,
                            };
                            let eval_policy = policy_c.read().unwrap().clone();
                            let response = match eval_policy.evaluate_inbound(
                                &granted_caps,
                                &[],
                                None,
                                false,
                                ai,
                                InboundConfirmation::None,
                            ) {
                                Ok(perms) => actions_c.invoke(&req, &perms).await,
                                Err(err) => ActionInvokeResponse {
                                    request_id: req.request_id.clone(),
                                    ok: false,
                                    result: None,
                                    error: Some(err.to_string()),
                                    duration_ms: 0,
                                },
                            };
                            let _ = ctrl_c.send_console_result(request_id, response);
                        });
                    }
                    ControlPushEvent::AcpProbe {
                        request_id,
                        acp_agent,
                        refresh,
                        granted_caps,
                        ai,
                    } => {
                        if let Some(ref acp) = push_acp {
                            let eval_policy = push_policy.read().unwrap().clone();
                            acp.handle_probe(
                                push_ctrl.clone(),
                                eval_policy,
                                request_id,
                                acp_agent,
                                refresh,
                                granted_caps,
                                ai,
                            );
                        } else {
                            let _ = push_ctrl.send_acp_probe_result(
                                request_id,
                                None,
                                Vec::new(),
                                Some("target node does not support remote ACP".into()),
                            );
                        }
                    }
                    ControlPushEvent::AcpTurnStart {
                        turn_id,
                        request,
                        granted_caps,
                        ai,
                    } => {
                        if let Some(ref acp) = push_acp {
                            let eval_policy = push_policy.read().unwrap().clone();
                            acp.handle_turn_start(
                                push_ctrl.clone(),
                                eval_policy,
                                turn_id,
                                request,
                                granted_caps,
                                ai,
                            );
                        } else {
                            let _ = push_ctrl.send_acp_turn_done(
                                turn_id,
                                false,
                                None,
                                Some("target node does not support remote ACP".into()),
                                Vec::new(),
                            );
                        }
                    }
                    ControlPushEvent::AcpTurnCancel { turn_id } => {
                        if let Some(ref acp) = push_acp {
                            acp.handle_turn_cancel(&turn_id);
                        }
                    }
                    ControlPushEvent::AcpSessionClose {
                        agent_id,
                        window_id,
                    } => {
                        if let Some(ref acp) = push_acp {
                            acp.handle_session_close(agent_id, window_id);
                        }
                    }
                    ControlPushEvent::AssetCatalog(assets) => {
                        *push_catalog.write().unwrap() = assets.clone();
                        push_proxy_dir
                            .write()
                            .unwrap()
                            .update_from_catalog(self_node_id, &assets);
                        let mut entries = Vec::new();
                        let mut online_states = Vec::new();
                        for a in assets {
                            if !a.is_primary_node {
                                continue;
                            }
                            let (Some(peer_id), Some(vip_str)) = (a.host_node_id, a.virtual_ip)
                            else {
                                continue;
                            };
                            if peer_id == self_node_id {
                                continue;
                            }
                            if let Ok(vip) = vip_str.parse::<std::net::Ipv4Addr>() {
                                entries.push(PeerTunEntry {
                                    node_id: peer_id,
                                    virtual_ip: vip,
                                });
                                online_states.push((peer_id, a.online));
                            }
                        }
                        *push_peers.write().unwrap() = entries.clone();
                        if let Some(router) = push_tun.read().unwrap().clone() {
                            for entry in entries {
                                router.register_peer(entry);
                            }
                            for (peer_id, online) in online_states {
                                router.set_peer_online(peer_id, online);
                            }
                        }
                        push_exit_mgr.on_catalog_updated();
                        push_ep.set_excluded_direct_cidrs(push_exit_mgr.accepted_subnet_cidrs());
                    }
                    crate::client::ControlPushEvent::Reconnected {
                        server_url,
                        server_urls,
                        relay_addrs,
                    } => {
                        let merged =
                            crate::client::dedup_server_urls(&server_url, &server_urls);
                        push_exit_mgr.set_cluster_server_urls(merged.clone());
                        push_exit_mgr.set_relay_addrs(relay_addrs);
                        let _ = push_urls_tx.send((server_url, merged));
                        push_force_rescan.store(true, Ordering::Release);
                        if let Some(router) = push_tun.read().unwrap().clone() {
                            router.on_network_changed();
                        }
                        let ep_clone = push_ep.clone();
                        tokio::spawn(async move {
                            ep_clone.notify_network_changed().await;
                        });
                        let exit_clone = push_exit_mgr.clone();
                        let ep_reconcile = push_ep.clone();
                        tokio::task::spawn_blocking(move || {
                            exit_clone.reconcile();
                            ep_reconcile.set_excluded_direct_cidrs(exit_clone.accepted_subnet_cidrs());
                        });
                        push_exit_mgr.heartbeat_notify().notify_one();
                    }
                }
            }
            let _ = closed_tx.send(true);
        }));

        // Prepare netcap manager before inbound PeerLink accept loop so peers can attach
        // immediately via `StreamKind::Netcap`.
        let (netcap, owns_netcap) = match shared_netcap {
            Some(nc) => (nc, false),
            None => {
                let dir = state_dir.as_ref().map(|d| d.join("netcap"));
                let nc = astmora_netcap::NetcapManager::new(dir)
                    .or_else(|_| astmora_netcap::NetcapManager::new(None))
                    .map_err(|e| {
                        NodeCoreError::Io(std::io::Error::other(format!(
                            "netcap init failed: {e}"
                        )))
                    })?;
                (nc, true)
            }
        };
        let proxy_addr_slot: Arc<std::sync::OnceLock<Option<SocketAddr>>> =
            Arc::new(std::sync::OnceLock::new());

        // 3. Inbound PeerLink session dispatcher (`Ch1` zero-HoL UDP + `Ch2` PortForward/Exit/RPC/Netcap + optional `Ch3` TUN).
        let accept_ep = endpoint.clone();
        let accept_control = control.clone();
        let accept_actions = actions.clone();
        let accept_tun = tun_router.clone();
        let accept_pending_tun = pending_tun_links.clone();
        let accept_peers = cached_peers.clone();
        let accept_exit_mgr = exit_manager.clone();
        let accept_netcap = netcap.clone();
        let accept_proxy_slot = proxy_addr_slot.clone();
        let accept_stream_port = cfg.stream_port;
        tasks.push(tokio::spawn(async move {
            while let Some(accepted) = accept_ep.accept().await {
                // Only attach PeerLinks that actually carry `Capability::Tun` to `TunRouter`.
                // `Ch2`-only PortForward / WebSocket stream / SOCKS5 links omit `Capability::Tun`
                // so they NEVER overwrite or tear down the peer's active L3 TUN tunnel!
                let is_tun_link = accepted
                    .permissions
                    .caps
                    .contains(astmora_identity::Capability::Tun);
                let maybe_router = accept_tun.read().unwrap().clone();
                if is_tun_link {
                    let resolved_vip = maybe_router
                        .as_ref()
                        .and_then(|r| r.vip_for_peer(&accepted.ticket.src_node_id))
                        .or_else(|| {
                            accept_peers
                                .read()
                                .unwrap()
                                .iter()
                                .find(|e| e.node_id == accepted.ticket.src_node_id)
                                .map(|e| e.virtual_ip)
                        });
                    if let Some(peer_vip) = resolved_vip {
                        let tpl = TunPeerLink {
                            node_id: accepted.ticket.src_node_id,
                            peer_vip,
                            link: accepted.link.clone(),
                            permissions: accepted.permissions.clone(),
                        };
                        if let Some(router) = maybe_router {
                            router.attach_peer_link(tpl).await;
                        } else {
                            let local_vip = accept_control
                                .virtual_ip()
                                .and_then(|s| s.parse::<std::net::Ipv4Addr>().ok())
                                .unwrap_or(std::net::Ipv4Addr::UNSPECIFIED);
                            tracing::debug!(peer = %tpl.node_id, %peer_vip, %local_vip, "attaching TUN-less userspace Ch3 exit pump");
                            let pump = astmora_tun::spawn_userspace_ch3_exit_pump(
                                tpl.clone(),
                                local_vip,
                                accept_exit_mgr.subscribe_userspace_exit_policy(),
                            );
                            let mut map = accept_pending_tun.write().unwrap();
                            map.retain(|_, (v, task)| {
                                if v.link.is_closed() {
                                    if let Some(h) = task.take() {
                                        h.abort();
                                    }
                                    false
                                } else {
                                    true
                                }
                            });
                            if let Some((_, Some(prev))) =
                                map.insert(accepted.ticket.src_node_id, (tpl, Some(pump)))
                            {
                                prev.abort();
                            }
                        }
                    }
                }
                let reg = accept_actions.clone();
                let exit_mgr = accept_exit_mgr.clone();
                let peer_netcap = accept_netcap.clone();
                let peer_proxy_slot = accept_proxy_slot.clone();
                tokio::spawn(async move {
                    let udp_flows = InboundUdpFlowRegistry::new();
                    let ch1_task = spawn_inbound_ch1_udp_dispatcher(
                        accepted.link.clone(),
                        accepted.permissions.clone(),
                        accept_stream_port,
                        udp_flows.clone(),
                    );
                    while let Some((hdr, mut stream)) = accepted.link.accept_stream().await {
                        match hdr.stream {
                            StreamKind::PortForward { host, proto, port } => {
                                let mesh_loopback_ok = accepted
                                    .permissions
                                    .allowed_targets
                                    .is_empty()
                                    && accepted
                                        .permissions
                                        .caps
                                        .contains(astmora_identity::Capability::PortForward)
                                    && matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1");
                                let direct_target_ok =
                                    accepted.permissions.allows_target(&host, proto, port)
                                        || mesh_loopback_ok;
                                let subnet_route_ok = !direct_target_ok
                                    && accepted.permissions.allowed_targets.is_empty()
                                    && (accepted
                                        .permissions
                                        .caps
                                        .contains(astmora_identity::Capability::PortForward)
                                        || accepted
                                            .permissions
                                            .caps
                                            .contains(astmora_identity::Capability::Tun))
                                    && host
                                        .parse::<std::net::Ipv4Addr>()
                                        .is_ok_and(|ip| exit_mgr.advertises_subnet_ip(ip));
                                let exit_proxy_ok = !direct_target_ok
                                    && !subnet_route_ok
                                    && exit_mgr.is_advertising_exit()
                                    && accepted.permissions.allowed_targets.is_empty()
                                    && accepted
                                        .permissions
                                        .caps
                                        .contains(astmora_identity::Capability::ExitNode);
                                if !direct_target_ok && !subnet_route_ok && !exit_proxy_ok {
                                    warn!(
                                        %host,
                                        port,
                                        ?proto,
                                        "Connector blocked unauthorized port-forward target"
                                    );
                                    continue;
                                }
                                let allow_loopback_exit = exit_mgr.allow_loopback_targets_for_test();
                                match proto {
                                    PortProtocol::Tcp | PortProtocol::Any => {
                                        tokio::spawn(async move {
                                            let dial_res = if exit_proxy_ok {
                                                dial_exit_tcp(&host, port, allow_loopback_exit).await
                                            } else {
                                                TcpStream::connect((host.as_str(), port)).await
                                            };
                                            match dial_res {
                                                Ok(mut target) => {
                                                    let _ = target.set_nodelay(true);
                                                    let _ = tokio::io::copy_bidirectional(
                                                        &mut stream,
                                                        &mut target,
                                                    )
                                                    .await;
                                                }
                                                Err(e) => {
                                                    debug!(%host, port, exit_proxy_ok, subnet_route_ok, "Connector dial failed: {e}");
                                                }
                                            }
                                        });
                                    }
                                    PortProtocol::Udp => {
                                        let flows = udp_flows.clone();
                                        tokio::spawn(async move {
                                            if exit_proxy_ok {
                                                match resolve_exit_udp_ip(
                                                    &host,
                                                    port,
                                                    allow_loopback_exit,
                                                )
                                                .await
                                                {
                                                    Ok(allowed_ip) => {
                                                        handle_inbound_udp_flow_lease(
                                                            stream,
                                                            allowed_ip.to_string(),
                                                            port,
                                                            flows,
                                                        )
                                                        .await;
                                                    }
                                                    Err(err_msg) => {
                                                        warn!(
                                                            %host,
                                                            port,
                                                            "exit proxy blocked forbidden UDP destination: {err_msg}"
                                                        );
                                                        let _ = write_framed_json(
                                                            &mut stream,
                                                            &crate::udp_tunnel::UdpFlowBindReply {
                                                                ok: false,
                                                                flow_id: 0,
                                                                error: Some(err_msg),
                                                            },
                                                        )
                                                        .await;
                                                    }
                                                }
                                            } else {
                                                handle_inbound_udp_flow_lease(
                                                    stream, host, port, flows,
                                                )
                                                .await;
                                            }
                                        });
                                    }
                                }
                            }
                            StreamKind::Rpc => {
                                let perms = accepted.permissions.clone();
                                let reg = reg.clone();
                                tokio::spawn(async move {
                                    while let Ok(req) =
                                        read_framed_json::<_, ActionInvokeRequest>(&mut stream)
                                            .await
                                    {
                                        let resp = reg.invoke(&req, &perms).await;
                                        if write_framed_json(&mut stream, &resp).await.is_err() {
                                            break;
                                        }
                                    }
                                });
                            }
                            StreamKind::File => {}
                            StreamKind::Netcap => {
                                if !accepted
                                    .permissions
                                    .caps
                                    .satisfies(astmora_identity::Capability::Observe)
                                {
                                    warn!("PeerLink blocked unauthorized netcap stream (missing Observe)");
                                    continue;
                                }
                                let can_control = accepted
                                    .permissions
                                    .caps
                                    .satisfies(astmora_identity::Capability::Control);
                                let nc = peer_netcap.clone();
                                let slot = peer_proxy_slot.clone();
                                tokio::spawn(async move {
                                    let router = crate::netcap_api::build_peer_netcap_router(
                                        nc,
                                        can_control,
                                        Arc::new(move || {
                                            slot.get().and_then(|a| a.map(|s| s.to_string()))
                                        }),
                                    );
                                    crate::netcap_api::serve_peer_netcap_stream(router, stream).await;
                                });
                            }
                        }
                    }
                    ch1_task.abort();
                });
            }
        }));

        // 4. Managed zero-trust TCP + UDP port forwarding engine.
        let port_forwards = PortForwardManager::new(
            node_id,
            control.clone(),
            endpoint.clone(),
            keys.clone(),
            cached_catalog.clone(),
            None,
        );

        // 5. Optional TUN-less pure-userspace proxy (SOCKS5 + HTTP CONNECT on one loopback port).
        let peer_dialer = Arc::new(
            PeerDialer::new(control.clone(), endpoint.clone(), keys.clone())
                .with_exit_manager(exit_manager.clone()),
        );
        let proxy = if let Some(bind) = cfg.proxy_bind {
            Some(
                UserspaceProxy::start_with_netcap(
                    bind,
                    peer_dialer.clone(),
                    proxy_dir,
                    Some(netcap.clone()),
                )
                .await?,
            )
        } else {
            None
        };
        let proxy_addr = proxy.as_ref().map(UserspaceProxy::local_addr);
        let _ = proxy_addr_slot.set(proxy_addr);
        exit_manager.set_proxy_addr(proxy_addr);

        // 5b. Built-in split DNS resolver, following whichever exit carries this node's traffic.
        let local_dns = if cfg.system_dns {
            match LocalDnsServer::start(peer_dialer.clone(), true).await {
                Ok(server) => Some(Arc::new(server)),
                Err(error) => {
                    warn!(%error, "built-in split DNS resolver not started");
                    None
                }
            }
        } else {
            None
        };
        exit_manager.set_local_dns(local_dns.clone());

        // 5c. Latency readings for the console. Peers without a link are only dialled while
        //     the console keeps asking, so this costs nothing until somebody looks at it.
        let latency = LatencyProber::new(
            node_id,
            cached_catalog.clone(),
            Arc::new(TunLinks(tun_router.clone())),
            Arc::new(
                PeerDialer::new(control.clone(), endpoint.clone(), keys.clone())
                    .with_exit_manager(exit_manager.clone()),
            ),
        );
        exit_manager.set_latency_prober(latency.clone());

        // 6. Unified local loopback HTTP/WS console API (embedded Web UI + `/api/v1/*` proxy
        //    + built-in native MoraLink viewer launcher + built-in zero-async WS↔UDP media bridge
        //    + managed TCP/UDP port forwarding API + Exit Network API).
        let local_api_token = crate::local_console::generate_local_token();
        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(15))
            .tcp_keepalive(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let updater = shared_updater.unwrap_or_else(|| {
            crate::updater::SelfUpdater::new(
                state_dir.unwrap_or_else(crate::desktop_console::default_unified_state_dir),
            )
        });
        let local_console_state = Arc::new(LocalConsoleState {
            boot_id: crate::local_console::process_boot_id(),
            node_id,
            node_name: cfg.node_name.clone(),
            server_url: cfg.server_url.clone(),
            udp_addr,
            local_api_port: local_api_port.unwrap_or(0),
            virtual_ip: control.virtual_ip().map(str::to_string),
            proxy_addr,
            stream_port: cfg.stream_port,
            native_viewer_supported: cfg.native_viewer_supported,
            token: local_api_token.clone(),
            keys: keys.clone(),
            control: control.clone(),
            endpoint: endpoint.clone(),
            actions: actions.clone(),
            port_forwards: port_forwards.clone(),
            exit_manager: exit_manager.clone(),
            tun_router: tun_router.clone(),
            catalog: cached_catalog,
            latency: latency.clone(),
            ws_sessions: Arc::new(WebSessionRegistry::new()),
            active_viewers: std::sync::Mutex::new(std::collections::HashMap::new()),
            http_client,
            updater,
            netcap: netcap.clone(),
        });
        if let Some(listener) = local_listener {
            let router = build_local_console_router(local_console_state.clone());
            tasks.push(tokio::spawn(async move {
                use axum::serve::ListenerExt as _;
                let listener = listener.tap_io(|stream| {
                    let _ = stream.set_nodelay(true);
                });
                let _ = axum::serve(listener, router).await;
            }));
        }

        // 7. Desktop physical default gateway watcher (zero-subprocess `/proc/net/route` on Linux,
        //    Win32 `GetIpForwardTable` on Windows): detects Wi-Fi <-> Ethernet / router changes even
        //    when the control WS hasn't timed out yet, migrating exit routes and rebinding PeerLinks.
        #[cfg(any(all(target_os = "linux", not(target_env = "ohos")), target_os = "windows"))]
        {
            let gw_ctrl = control.clone();
            let gw_ep = endpoint.clone();
            let gw_tun = tun_router.clone();
            let gw_exit = exit_manager.clone();
            let gw_force_rescan = force_stun_rescan.clone();
            tasks.push(tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(3));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                tick.tick().await;
                let init_if = gw_exit.tun_ifname().unwrap_or_else(|| "moralink0".into());
                let mut last_fp = astmora_tun::detect_physical_gateway_fingerprint(&init_if);
                loop {
                    tick.tick().await;
                    let tun_if = gw_exit.tun_ifname().unwrap_or_else(|| "moralink0".into());
                    let cur_fp = astmora_tun::detect_physical_gateway_fingerprint(&tun_if);
                    if cur_fp != last_fp {
                        let prev_fp = std::mem::replace(&mut last_fp, cur_fp.clone());
                        if cur_fp.is_some() {
                            info!(
                                prev = ?prev_fp,
                                next = ?cur_fp,
                                "OS physical gateway changed; triggering TUN/P2P/exit recovery"
                            );
                            gw_ctrl.poke_liveness();
                            gw_force_rescan.store(true, Ordering::Release);
                            gw_exit.heartbeat_notify().notify_one();
                            if let Some(router) = gw_tun.read().unwrap().clone() {
                                router.on_network_changed();
                            }
                            gw_ep.notify_network_changed().await;
                            let exit_mgr = gw_exit.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                exit_mgr.reconcile();
                            })
                            .await;
                        }
                    }
                }
            }));
        }

        Ok(Self {
            node_id,
            udp_addr,
            local_api_addr,
            local_api_token,
            local_console_state,
            proxy,
            control,
            endpoint,
            peer_dialer,
            local_dns,
            latency,
            policy: shared_policy,
            actions,
            acp_host,
            owns_acp_runtime,
            netcap,
            owns_netcap,
            port_forwards,
            exit_manager,
            tun_router,
            pending_tun_links,
            cached_peers,
            force_stun_rescan,
            closed_rx,
            server_urls_rx,
            tasks,
        })
    }

    /// Subscribe to live `(active_server_url, cluster_server_urls)` updates emitted on hot reconnects.
    pub fn subscribe_server_urls(&self) -> tokio::sync::watch::Receiver<(String, Vec<String>)> {
        self.server_urls_rx.clone()
    }

    pub fn updater(&self) -> &Arc<crate::updater::SelfUpdater> {
        &self.local_console_state.updater
    }

    /// Resolves once the Control Plane signaling WebSocket disconnects.
    pub async fn wait_disconnected(&self) {
        let mut rx = self.closed_rx.clone();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    }

    pub fn attach_tun_router(&self, router: Arc<TunRouter>) {
        self.attach_tun_router_with_ifname(router, None);
    }

    pub fn attach_tun_router_with_ifname(&self, router: Arc<TunRouter>, tun_ifname: Option<String>) {
        router.set_packet_tap(Some(crate::netcap_api::make_tun_tap(self.netcap.clone())));
        let snapshot = self.cached_peers.read().unwrap().clone();
        for entry in snapshot {
            router.register_peer(entry);
        }
        *self.tun_router.write().unwrap() = Some(router.clone());
        self.exit_manager.attach_tun_interface(tun_ifname);
        let pending: Vec<(TunPeerLink, Option<JoinHandle<()>>)> = {
            let mut map = self.pending_tun_links.write().unwrap();
            map.drain().map(|(_, v)| v).collect()
        };
        if !pending.is_empty()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                for (tpl, pump) in pending {
                    if let Some(h) = pump {
                        h.abort();
                        let _ = h.await;
                    }
                    if !tpl.link.is_closed() {
                        router.attach_peer_link(tpl).await;
                    }
                }
            });
        }
    }

    pub fn detach_tun_router(&self) {
        *self.tun_router.write().unwrap() = None;
        for (_, (_, pump)) in self.pending_tun_links.write().unwrap().drain() {
            if let Some(h) = pump {
                h.abort();
            }
        }
        self.exit_manager.detach_tun_interface();
    }

    pub fn exit_manager(&self) -> &Arc<ExitNetworkManager> {
        &self.exit_manager
    }

    /// Triggers fast end-to-end recovery after an OS network switch (Wi-Fi/5G/NIC/gateway change):
    /// probes control WS liveness, forces a fresh STUN scan, rebinds active `PeerLink`s, clears TUN
    /// dial backoff, and reconciles OS exit routes on a blocking thread.
    pub fn on_network_changed(&self) {
        self.control.poke_liveness();
        self.force_stun_rescan.store(true, Ordering::Release);
        self.exit_manager.heartbeat_notify().notify_one();
        if let Some(router) = self.tun_router.read().unwrap().clone() {
            router.on_network_changed();
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let ep = self.endpoint.clone();
            handle.spawn(async move {
                ep.notify_network_changed().await;
            });
            let exit_mgr = self.exit_manager.clone();
            handle.spawn_blocking(move || {
                exit_mgr.reconcile();
            });
        } else {
            self.exit_manager.reconcile();
        }
    }

    pub fn latency(&self) -> &Arc<LatencyProber> {
        &self.latency
    }

    pub fn node_id(&self) -> NodeId {
        self.node_id
    }

    pub fn udp_addr(&self) -> SocketAddr {
        self.udp_addr
    }

    pub fn local_api_addr(&self) -> Option<SocketAddr> {
        self.local_api_addr
    }

    pub fn proxy_addr(&self) -> Option<SocketAddr> {
        self.proxy.as_ref().map(UserspaceProxy::local_addr)
    }

    pub fn local_api_token(&self) -> &str {
        &self.local_api_token
    }

    pub fn local_console_state(&self) -> Arc<LocalConsoleState> {
        self.local_console_state.clone()
    }

    pub fn netcap(&self) -> &Arc<astmora_netcap::NetcapManager> {
        &self.netcap
    }

    pub fn actions(&self) -> &ActionRegistry {
        &self.actions
    }

    pub fn acp_host(&self) -> Option<&RemoteAcpHost> {
        self.acp_host.as_ref()
    }

    pub fn port_forwards(&self) -> &Arc<PortForwardManager> {
        &self.port_forwards
    }

    pub fn control(&self) -> &Arc<ControlClient> {
        &self.control
    }

    pub fn active_server_url(&self) -> String {
        self.control.connected_server_url()
    }

    pub fn cluster_server_urls(&self) -> Vec<String> {
        self.control.server_urls()
    }

    pub fn endpoint(&self) -> &Arc<PeerLinkEndpoint> {
        &self.endpoint
    }

    pub fn update_policy(&self, policy: LocalSovereigntyPolicy) {
        *self.policy.write().unwrap() = policy.clone();
        self.endpoint.update_policy(policy);
    }

    pub fn shutdown(self) {
        self.exit_manager.clear_os_state();
        if let Some(acp) = &self.acp_host {
            acp.cancel_all_turns();
            if self.owns_acp_runtime
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let rt = acp.runtime().clone();
                handle.spawn(async move {
                    rt.close_all().await;
                });
            }
        }
        let pf = self.port_forwards.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                pf.stop_all().await;
            });
        }
        if let Some(p) = self.proxy {
            p.shutdown();
        }
        // Comes before the endpoints go away: it is what restores the host's own DNS.
        if let Some(dns) = &self.local_dns {
            dns.shutdown();
        }
        self.latency.shutdown();
        for (_, (_, pump)) in self.pending_tun_links.write().unwrap().drain() {
            if let Some(h) = pump {
                h.abort();
            }
        }
        for t in self.tasks {
            t.abort();
        }
        let dialer = self.peer_dialer.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                dialer.close().await;
            });
        }
        if self.owns_netcap
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let nc = self.netcap.clone();
            handle.spawn(async move {
                nc.shutdown().await;
            });
        }
        self.endpoint.shutdown();
        self.control.shutdown();
    }
}

fn is_forbidden_exit_destination_ip(ip: std::net::IpAddr) -> bool {
    if is_forbidden_proxy_exit_ip(ip) {
        return true;
    }
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_private(),
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                is_forbidden_proxy_exit_ip(std::net::IpAddr::V4(v4)) || v4.is_private()
            } else {
                (v6.segments()[0] & 0xfe00) == 0xfc00
            }
        }
    }
}

async fn resolve_exit_udp_ip(
    host: &str,
    port: u16,
    allow_loopback_test: bool,
) -> Result<std::net::IpAddr, String> {
    let addrs = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("DNS resolve {host}:{port} failed: {e}"))?;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if allow_loopback_test || !is_forbidden_exit_destination_ip(addr.ip()) {
            return Ok(addr.ip());
        }
    }
    if saw_any {
        Err(format!(
            "exit proxy blocked forbidden UDP destination {host}:{port}"
        ))
    } else {
        Err(format!("no address resolved for {host}:{port}"))
    }
}

async fn dial_exit_tcp(
    host: &str,
    port: u16,
    allow_loopback_test: bool,
) -> std::io::Result<TcpStream> {
    let addrs = tokio::net::lookup_host((host, port)).await?;
    let mut last_err = None;
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if !allow_loopback_test && is_forbidden_proxy_exit_ip(addr.ip()) {
            last_err = Some(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("exit proxy blocked forbidden destination IP {}", addr.ip()),
            ));
            continue;
        }
        match tokio::time::timeout(Duration::from_secs(12), TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(e)) => last_err = Some(e),
            Err(_) => {
                last_err = Some(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "exit proxy upstream connect timed out",
                ))
            }
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            if saw_any {
                "exit proxy destination blocked"
            } else {
                "exit proxy DNS resolution returned no addresses"
            },
        )
    }))
}

/// Active local TCP listener forwarding every connection over `PeerLink Ch2 (PortForward)`.
pub struct LocalPortForward {
    local_addr: SocketAddr,
    task: JoinHandle<()>,
}

impl LocalPortForward {
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn stop(self) {
        self.task.abort();
    }
}

/// Controller session ("操纵杆") used by `moralink`, Desktop Console, and AI MCP bridges.
///
/// Binds a local `InboundMode::ControllerOnly` `PeerLinkEndpoint`, discovers LAN + STUN-mapped
/// WAN endpoints, and advertises them via `Heartbeat` so remote peers receive valid `src_endpoints`
/// in `IncomingHint` and establish 1-RTT Direct P2P even before this device joins as a managed node!
pub struct ControllerSession {
    http: HttpControlClient,
    control: Arc<ControlClient>,
    endpoint: Arc<PeerLinkEndpoint>,
    keys: Arc<NodeKeypair>,
    access_key: String,
    keepalive_task: JoinHandle<()>,
}

impl ControllerSession {
    pub async fn connect(
        server_url: &str,
        access_key: String,
        keys: Arc<NodeKeypair>,
    ) -> Result<Self, NodeCoreError> {
        let urls = crate::client::dedup_server_urls(server_url, &[]);
        Self::connect_any(&urls, access_key, keys).await
    }

    pub async fn connect_any(
        server_urls: &[String],
        access_key: String,
        keys: Arc<NodeKeypair>,
    ) -> Result<Self, NodeCoreError> {
        let control =
            Arc::new(ControlClient::connect_any(server_urls, &keys, Some(access_key.clone())).await?);
        let active_url = control.connected_server_url();
        let server_url = active_url.as_str();
        let http = HttpControlClient::new(server_url);
        let policy = LocalSovereigntyPolicy {
            inbound_mode: InboundMode::ControllerOnly,
            managed_only: true,
            allow_ai_agent: false,
            agent_virtual_only: false,
            allowed_caps: CapabilitySet::default(),
            allowed_targets: None,
            allowed_actions: None,
        };
        let endpoint = Arc::new(
            PeerLinkEndpoint::bind(
                "0.0.0.0:0".parse().unwrap(),
                keys.clone(),
                control.domain_id(),
                control.server_root_pubkey(),
                policy,
            )
            .await?,
        );
        let udp_addr = endpoint.local_addr();
        let mut stun_cache = StunDiscoveryCache::default();
        let initial_endpoints = if is_loopback_server_url(server_url) {
            advertise_endpoints(udp_addr, server_url)
        } else {
            collect_advertised_endpoints(
                &endpoint,
                udp_addr,
                server_url,
                &control.relay_addrs(),
                &mut stun_cache,
            )
            .await
        };
        let _ = control.send_heartbeat(initial_endpoints, Vec::new(), 0);

        let hb_ctrl = control.clone();
        let hb_ep = endpoint.clone();
        let keepalive_task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(25));
            tick.tick().await;
            loop {
                tick.tick().await;
                if hb_ctrl.is_closed() {
                    break;
                }
                let cur_server_url = hb_ctrl.connected_server_url();
                let eps = if is_loopback_server_url(&cur_server_url) {
                    advertise_endpoints(udp_addr, &cur_server_url)
                } else {
                    let cur_relays = hb_ctrl.relay_addrs();
                    collect_advertised_endpoints(
                        &hb_ep,
                        udp_addr,
                        &cur_server_url,
                        &cur_relays,
                        &mut stun_cache,
                    )
                    .await
                };
                if hb_ctrl.send_heartbeat(eps, Vec::new(), 0).is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            http,
            control,
            endpoint,
            keys,
            access_key,
            keepalive_task,
        })
    }

    pub fn http(&self) -> &HttpControlClient {
        &self.http
    }

    pub fn control(&self) -> &Arc<ControlClient> {
        &self.control
    }

    pub fn active_server_url(&self) -> String {
        self.control.connected_server_url()
    }

    pub fn cluster_server_urls(&self) -> Vec<String> {
        self.control.server_urls()
    }

    pub fn endpoint(&self) -> &Arc<PeerLinkEndpoint> {
        &self.endpoint
    }

    pub fn is_closed(&self) -> bool {
        self.control.is_closed()
    }

    pub fn access_key(&self) -> &str {
        &self.access_key
    }

    pub async fn list_assets(
        &self,
    ) -> Result<Vec<astmora_control_proto::AssetSummary>, NodeCoreError> {
        self.http.list_assets(&self.access_key).await
    }

    /// Zero-latency lookup from the live WebSocket `AssetCatalogSnapshot` (avoids an extra
    /// blocking HTTP round-trip to overseas control servers on every remote-desktop click).
    pub fn cached_asset(&self, asset_id: &str) -> Option<astmora_control_proto::AssetSummary> {
        self.control
            .cached_assets()
            .into_iter()
            .find(|a| a.id == asset_id)
    }

    /// Establishes an on-demand encrypted `PeerLink` to any personal asset (terminal or service)
    /// reusing this session's STUN-mapped UDP socket for 1-RTT NAT hole punching.
    pub async fn connect_asset(
        &self,
        asset_id: &str,
        caps: CapabilitySet,
        targets: Vec<TargetRule>,
        is_ai_automation: bool,
    ) -> Result<Arc<PeerLink>, NodeCoreError> {
        let session_id = rand::rngs::OsRng.next_u64();
        let grant = self
            .control
            .request_connect_asset(session_id, asset_id, caps, targets)
            .await?;

        let direct_candidates: Vec<SocketAddr> =
            grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
        let link = self
            .endpoint
            .connect(ConnectConfig {
                session_id: grant.session_id,
                local_keys: self.keys.clone(),
                remote_node_id: grant.dst_node_id,
                remote_ed25519_pub: grant.dst_ed25519_pub,
                remote_x25519_pub: grant.dst_x25519_pub,
                direct_candidates,
                relay_addr: grant.relay_addrs.first().copied(),
                signed_ticket: grant.ticket,
                signed_relay_ticket: Some(grant.relay_ticket),
                is_ai_automation,
                idle_timeout: None,
            })
            .await?;
        Ok(Arc::new(link))
    }

    /// Establishes an on-demand encrypted `PeerLink` between two nodes (device-to-device interconnect).
    pub async fn connect_node(
        &self,
        dst_node_id: NodeId,
        target_asset_id: Option<String>,
        caps: CapabilitySet,
        targets: Vec<TargetRule>,
    ) -> Result<Arc<PeerLink>, NodeCoreError> {
        let session_id = rand::rngs::OsRng.next_u64();
        let grant = self
            .control
            .request_connect_node(session_id, dst_node_id, target_asset_id, caps, targets)
            .await?;
        let direct_candidates: Vec<SocketAddr> =
            grant.dst_endpoints.into_iter().map(|e| e.addr).collect();
        let link = self
            .endpoint
            .connect(ConnectConfig {
                session_id: grant.session_id,
                local_keys: self.keys.clone(),
                remote_node_id: grant.dst_node_id,
                remote_ed25519_pub: grant.dst_ed25519_pub,
                remote_x25519_pub: grant.dst_x25519_pub,
                direct_candidates,
                relay_addr: grant.relay_addrs.first().copied(),
                signed_ticket: grant.ticket,
                signed_relay_ticket: Some(grant.relay_ticket),
                is_ai_automation: false,
                idle_timeout: None,
            })
            .await?;
        Ok(Arc::new(link))
    }

    /// Invokes a declarative action on a remote asset over `PeerLink Ch2 (rpc)`.
    pub async fn invoke_action(
        link: &PeerLink,
        asset_id: &str,
        action: &str,
        params: Value,
        virtual_display: Option<i32>,
    ) -> Result<ActionInvokeResponse, NodeCoreError> {
        let mut stream = link
            .open_stream(StreamHeader {
                stream: StreamKind::Rpc,
            })
            .await?;
        let req = ActionInvokeRequest {
            request_id: Uuid::now_v7().to_string(),
            asset_id: asset_id.to_string(),
            action: action.to_string(),
            params,
            virtual_display,
            timeout_ms: 20_000,
        };
        write_framed_json(&mut stream, &req).await?;
        let resp: ActionInvokeResponse = read_framed_json(&mut stream).await?;
        Ok(resp)
    }

    /// Starts a zero-trust local TCP listener (`127.0.0.1:<port>`) forwarding every connection
    /// through `PeerLink Ch2 (PortForward)` to `target_host:target_port` on the target/Connector node.
    pub async fn start_local_port_forward(
        link: Arc<PeerLink>,
        listen_addr: SocketAddr,
        target_host: String,
        target_port: u16,
    ) -> Result<LocalPortForward, NodeCoreError> {
        let listener = TcpListener::bind(listen_addr).await?;
        let local_addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            while let Ok((mut local_tcp, _)) = listener.accept().await {
                let link = link.clone();
                let host = target_host.clone();
                tokio::spawn(async move {
                    let hdr = StreamHeader {
                        stream: StreamKind::PortForward {
                            host,
                            proto: PortProtocol::Tcp,
                            port: target_port,
                        },
                    };
                    if let Ok(mut peer_stream) = link.open_stream(hdr).await {
                        let _ =
                            tokio::io::copy_bidirectional(&mut local_tcp, &mut peer_stream).await;
                    }
                });
            }
        });
        Ok(LocalPortForward { local_addr, task })
    }

    /// Starts a zero-HoL local UDP listener forwarding datagrams over encrypted `PeerLink Ch1`
    /// to `target_host:target_port` on the target/Connector node.
    pub async fn start_local_udp_port_forward(
        link: Arc<PeerLink>,
        listen_addr: SocketAddr,
        target_host: String,
        target_port: u16,
    ) -> Result<LocalCh1UdpTunnel, NodeCoreError> {
        LocalCh1UdpTunnel::start_connector_flow(
            link,
            listen_addr,
            target_host,
            target_port,
            None,
            false,
        )
        .await
        .map_err(|e| NodeCoreError::Io(std::io::Error::other(e)))
    }
}

impl Drop for ControllerSession {
    fn drop(&mut self) {
        self.keepalive_task.abort();
    }
}

fn is_loopback_server_url(server_url: &str) -> bool {
    let host = server_url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or_default();
    let host_no_port = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        host.split(':').next().unwrap_or_default()
    };
    host_no_port.eq_ignore_ascii_case("localhost")
        || host_no_port == "::1"
        || host_no_port
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

const DEFAULT_PUBLIC_STUN_HOSTS: &[&str] = &[
    // Distinct domestic numeric IPv4 anchors first (zero DNS overhead, bypass-CN friendly)
    // so dual-WAN / multi-WAN CGNAT routers deterministically discover EVERY active WAN egress IP.
    "106.12.251.52:3478",
    "106.12.71.140:3478",
    "106.13.248.6:3478",
    "106.13.249.54:3478",
    "180.76.162.88:3478",
    "stun.chat.bilibili.com:3478",
];

async fn resolve_public_stun_addrs() -> Vec<SocketAddr> {
    let mut hosts: Vec<String> = Vec::new();
    if let Ok(extra) = std::env::var("ASTMORA_STUN_SERVERS") {
        for part in extra.split(',') {
            let s = part.trim();
            if !s.is_empty() {
                hosts.push(s.to_string());
            }
        }
    }
    for &h in DEFAULT_PUBLIC_STUN_HOSTS {
        if !hosts.iter().any(|x| x == h) {
            hosts.push(h.to_string());
        }
    }
    let mut set = tokio::task::JoinSet::new();
    for (idx, host) in hosts.into_iter().enumerate() {
        set.spawn(async move {
            let resolved: Vec<SocketAddr> = if let Ok(sa) = host.parse::<SocketAddr>() {
                vec![sa]
            } else {
                tokio::time::timeout(Duration::from_millis(800), tokio::net::lookup_host(&host))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|iter| iter.filter(SocketAddr::is_ipv4).take(4).collect())
                    .unwrap_or_default()
            };
            (idx, resolved)
        });
    }
    let mut ordered: Vec<(usize, Vec<SocketAddr>)> = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok((idx, addrs)) = res
            && !addrs.is_empty()
        {
            ordered.push((idx, addrs));
        }
    }
    ordered.sort_by_key(|(idx, _)| *idx);
    let mut out = Vec::new();
    for (_, addrs) in ordered {
        for sa in addrs {
            if !out.contains(&sa) {
                out.push(sa);
            }
        }
    }
    out
}

const FULL_STUN_RESCAN_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Default)]
struct StunDiscoveryCache {
    /// One representative STUN server per unique discovered WAN mapped endpoint
    /// (e.g. 2 anchors on dual-WAN, 1 anchor on single-WAN).
    sticky_anchors: Vec<(SocketAddr, SocketAddr)>,
    last_full_scan: Option<Instant>,
    last_logged_mapped: Vec<SocketAddr>,
}

impl StunDiscoveryCache {
    fn can_use_sticky(&self, now: Instant) -> bool {
        !self.sticky_anchors.is_empty()
            && self
                .last_full_scan
                .is_some_and(|t| now.saturating_duration_since(t) < FULL_STUN_RESCAN_INTERVAL)
    }

    fn update_from_full_scan(&mut self, results: &[(SocketAddr, SocketAddr)], now: Instant) {
        let mut next_sticky: Vec<(SocketAddr, SocketAddr)> = Vec::new();
        for &(stun_srv, mapped) in results {
            if !mapped.ip().is_unspecified()
                && !mapped.ip().is_loopback()
                && !next_sticky.iter().any(|(_, m)| *m == mapped)
            {
                next_sticky.push((stun_srv, mapped));
            }
        }
        self.sticky_anchors = next_sticky;
        self.last_full_scan = Some(now);
    }

    fn sticky_results_unchanged(&self, results: &[(SocketAddr, SocketAddr)]) -> bool {
        results.len() == self.sticky_anchors.len()
            && self
                .sticky_anchors
                .iter()
                .all(|&(srv, expected)| results.iter().any(|&(s, m)| s == srv && m == expected))
    }
}

async fn probe_stun_targets(
    endpoint: &Arc<PeerLinkEndpoint>,
    stun_targets: Vec<SocketAddr>,
) -> Vec<(SocketAddr, SocketAddr)> {
    let mut set = tokio::task::JoinSet::new();
    for (idx, stun_srv) in stun_targets.into_iter().enumerate() {
        let ep = endpoint.clone();
        set.spawn(async move {
            let mapped = ep.probe_stun(stun_srv, Duration::from_millis(850)).await.ok();
            (idx, stun_srv, mapped)
        });
    }
    let mut ordered: Vec<(usize, SocketAddr, SocketAddr)> = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok((idx, stun_srv, Some(mapped))) = res {
            ordered.push((idx, stun_srv, mapped));
        }
    }
    ordered.sort_by_key(|(idx, _, _)| *idx);
    ordered
        .into_iter()
        .map(|(_, stun_srv, mapped)| (stun_srv, mapped))
        .collect()
}

/// Returns `true` when `addr` is a routable public IPv4 STUN reflection suitable for WAN P2P
/// (rejecting private LAN, loopback, link-local, CGNAT, Clash `198.18.0.0/15`, and overlay CIDRs).
fn is_usable_public_stun_addr(addr: SocketAddr) -> bool {
    if addr.port() == 0 || astmora_p2p::link::is_overlay_virtual_addr(addr) {
        return false;
    }
    match addr.ip() {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (a == 100 && (64..=127).contains(&b))
                || (a == 198 && (b == 18 || b == 19))
                || a >= 240)
        }
        std::net::IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified() && !v6.is_multicast(),
    }
}

/// Filters STUN probe responses so that when domestic public STUN succeeds, overseas split-tunnel
/// proxy reflections (from overseas Relays) and inconsistent Relay-only NAT port outliers are
/// discarded rather than polluting advertised endpoints and `sticky_anchors`.
/// When public STUN yields nothing (e.g. UDP 3478 blocked by corporate firewall or local mock-relay
/// test harness), falls back cleanly to all valid Relay STUN reflections.
fn select_clean_stun_results(
    local_port: u16,
    public_results: &[(SocketAddr, SocketAddr)],
    relay_results: &[(SocketAddr, SocketAddr)],
) -> Vec<(SocketAddr, SocketAddr)> {
    let valid_public: Vec<(SocketAddr, SocketAddr)> = public_results
        .iter()
        .copied()
        .filter(|&(_, mapped)| is_usable_public_stun_addr(mapped))
        .collect();

    if !valid_public.is_empty() {
        // Keep EVERY distinct domestic public WAN IP discovered (dual-WAN CGNAT routers maintain
        // independent NAT port tables per WAN IP, so WAN #2 may translate `local_port` while WAN #1
        // preserves it). Within the SAME public IP, prefer a port-preserving reflection.
        let mut by_ip: Vec<(std::net::IpAddr, (SocketAddr, SocketAddr))> = Vec::new();
        for &(srv, mapped) in &valid_public {
            if let Some((_, best)) = by_ip.iter_mut().find(|(ip, _)| *ip == mapped.ip()) {
                if local_port != 0 && mapped.port() == local_port && best.1.port() != local_port {
                    *best = (srv, mapped);
                }
            } else {
                by_ip.push((mapped.ip(), (srv, mapped)));
            }
        }
        return by_ip.into_iter().map(|(_, pair)| pair).collect();
    }

    // Fallback: public STUN unreachable -> keep Relay STUN results (excluding unspecified/loopback/overlay).
    relay_results
        .iter()
        .copied()
        .filter(|&(_, mapped)| {
            !mapped.ip().is_unspecified()
                && !mapped.ip().is_loopback()
                && !astmora_p2p::link::is_overlay_virtual_addr(mapped)
        })
        .collect()
}

async fn collect_advertised_endpoints(
    endpoint: &Arc<PeerLinkEndpoint>,
    bound: SocketAddr,
    server_url: &str,
    relay_addrs: &[SocketAddr],
    cache: &mut StunDiscoveryCache,
) -> Vec<EndpointCandidate> {
    refresh_local_overlay_exclusions();
    let mut endpoints = advertise_endpoints(bound, server_url);
    let now = Instant::now();

    // Fast path: steady-state heartbeats probe only 1 sticky anchor per discovered WAN IP
    // (1-2 tiny STUN packets every 25s instead of 10-20 packets across all public STUN servers).
    // Any timeout or mapped-address change immediately triggers a full multi-WAN rescan.
    let results = if cache.can_use_sticky(now) {
        let sticky_targets: Vec<SocketAddr> =
            cache.sticky_anchors.iter().map(|(srv, _)| *srv).collect();
        let sticky_res = probe_stun_targets(endpoint, sticky_targets).await;
        if cache.sticky_results_unchanged(&sticky_res) {
            sticky_res
        } else {
            debug!("STUN sticky anchor changed or timed out; triggering full multi-WAN rescan");
            let public_targets = resolve_public_stun_addrs().await;
            let mut full_targets = public_targets.clone();
            let mut relay_only_targets = Vec::new();
            for &relay in relay_addrs.iter().take(2) {
                if !full_targets.contains(&relay) {
                    full_targets.push(relay);
                    relay_only_targets.push(relay);
                }
            }
            let raw_res = probe_stun_targets(endpoint, full_targets).await;
            let (pub_res, rel_res): (Vec<_>, Vec<_>) = raw_res
                .into_iter()
                .partition(|(srv, _)| !relay_only_targets.contains(srv));
            let cleaned = select_clean_stun_results(bound.port(), &pub_res, &rel_res);
            cache.update_from_full_scan(&cleaned, Instant::now());
            cleaned
        }
    } else {
        // Probe domestic public STUN (first, avoiding split-proxy distortion) AND relay STUN concurrently.
        let public_targets = resolve_public_stun_addrs().await;
        let mut full_targets = public_targets.clone();
        let mut relay_only_targets = Vec::new();
        for &relay in relay_addrs.iter().take(2) {
            if !full_targets.contains(&relay) {
                full_targets.push(relay);
                relay_only_targets.push(relay);
            }
        }
        let raw_res = probe_stun_targets(endpoint, full_targets).await;
        let (pub_res, rel_res): (Vec<_>, Vec<_>) = raw_res
            .into_iter()
            .partition(|(srv, _)| !relay_only_targets.contains(srv));
        let cleaned = select_clean_stun_results(bound.port(), &pub_res, &rel_res);
        cache.update_from_full_scan(&cleaned, Instant::now());
        cleaned
    };

    let mut discovered_mapped: Vec<(SocketAddr, SocketAddr)> = Vec::new();
    for (stun_srv, mapped) in results {
        if !mapped.ip().is_unspecified()
            && !mapped.ip().is_loopback()
            && !astmora_p2p::link::is_overlay_virtual_addr(mapped)
            && !endpoints.iter().any(|e| e.addr == mapped)
        {
            discovered_mapped.push((stun_srv, mapped));
            endpoints.push(EndpointCandidate {
                addr: mapped,
                kind: EndpointKind::Mapped,
            });
        }
    }

    // Feed freshly discovered LAN + WAN STUN endpoints straight into `PeerLinkEndpoint` so every
    // active Relay session syncs them in-band over `Channel::Control` and punches simultaneously.
    endpoint.set_local_candidates(endpoints.iter().map(|e| e.addr).collect());

    let mapped_addrs: Vec<SocketAddr> = discovered_mapped.iter().map(|(_, m)| *m).collect();
    if mapped_addrs != cache.last_logged_mapped {
        for (stun_srv, mapped) in &discovered_mapped {
            info!(
                %mapped,
                %stun_srv,
                sticky_anchors = cache.sticky_anchors.len(),
                "STUN discovered server-reflexive P2P endpoint"
            );
        }
        cache.last_logged_mapped = mapped_addrs;
    } else {
        debug!(
            mapped_count = mapped_addrs.len(),
            sticky_anchors = cache.sticky_anchors.len(),
            "STUN sticky keepalive refreshed unchanged P2P endpoints"
        );
    }
    endpoints
}

fn advertise_endpoints(bound: SocketAddr, server_url: &str) -> Vec<EndpointCandidate> {
    if !bound.ip().is_unspecified() {
        return vec![EndpointCandidate {
            addr: bound,
            kind: EndpointKind::Lan,
        }];
    }
    let port = bound.port();
    let mut ips: Vec<std::net::IpAddr> = Vec::new();
    let mut push_unique = |ip: std::net::IpAddr| {
        if !ip.is_unspecified() && !ip.is_loopback() && !is_excluded_mesh_ip(ip) && !ips.contains(&ip)
        {
            ips.push(ip);
        }
    };

    // 1. Prioritize real physical LAN / default-route NICs (domestic probe first to bypass overseas VPN TUNs!).
    for probe in ["106.12.251.52:3478", "223.5.5.5:80", "1.1.1.1:80", "192.168.1.1:80"] {
        if let Some(ip) = detect_outbound_ip(probe)
            && !is_virtual_overlay_ip(ip)
        {
            push_unique(ip);
        }
    }
    #[cfg(unix)]
    for ip in list_physical_unix_ipv4s() {
        push_unique(std::net::IpAddr::V4(ip));
    }

    // 2. Fallback: outbound interface reaching the control server (covers WAN / overlay topologies).
    if let Some(ip) = detect_outbound_ip(server_url) {
        push_unique(ip);
    }

    if ips.is_empty() {
        ips.push(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    }

    ips.into_iter()
        .map(|ip| EndpointCandidate {
            addr: SocketAddr::new(ip, port),
            kind: EndpointKind::Lan,
        })
        .collect()
}

fn is_excluded_mesh_ip(ip: std::net::IpAddr) -> bool {
    // Never advertise our own active overlay TUN VIP (e.g. 10.123.45.0/24), legacy CGNAT 100.64.0.0/10,
    // APIPA 169.254.0.0/16, Clash 198.18.0.0/15, or co-resident VPN/TUN/container subnets.
    astmora_p2p::link::is_overlay_virtual_ip(ip)
}

fn is_virtual_overlay_ip(ip: std::net::IpAddr) -> bool {
    if astmora_p2p::link::is_overlay_virtual_ip(ip) {
        return true;
    }
    let std::net::IpAddr::V4(v4) = ip else {
        return false;
    };
    let [a, b, _, _] = v4.octets();
    // Common Docker/Hyper-V/bridge ranges — keep as secondary fallback, not preferred over physical LAN.
    (a == 172 && (17..=31).contains(&b)) || (a == 198 && (b == 18 || b == 19))
}

#[cfg(unix)]
fn is_virtual_iface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    const PREFIXES: &[&str] = &[
        "moralink",
        "tun",
        "tap",
        "utun",
        "wg",
        "wireguard",
        "tailscale",
        "easytier",
        "zerotier",
        "zt",
        "docker",
        "br-",
        "veth",
        "virbr",
        "podman",
        "cni",
        "flannel",
        "calico",
        "kube",
        "vboxnet",
        "vmnet",
        "vethernet",
        "clash",
        "mihomo",
        "singbox",
        "sing-box",
        "flclash",
        "wintun",
        "ppp",
    ];
    PREFIXES.iter().any(|p| lower.starts_with(p))
}

#[cfg(target_os = "linux")]
fn is_linux_tun_device(name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name.contains('\0') {
        return false;
    }
    std::path::Path::new("/sys/class/net")
        .join(name)
        .join("tun_flags")
        .exists()
}

#[cfg(all(unix, not(target_os = "linux")))]
fn is_linux_tun_device(_name: &str) -> bool {
    false
}

/// Scans local host interfaces and registers all co-resident VPN / TUN / container subnets
/// (such as EasyTier `tun*`, WireGuard, Tailscale, Docker bridges) in `astmora-p2p` so MoraLink
/// stays strictly isolated from third-party overlays while coexisting cleanly with them.
#[cfg(unix)]
fn refresh_local_overlay_exclusions() {
    let mut cidrs: Vec<(std::net::Ipv4Addr, u8)> = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
                continue;
            }
            let flags = ifa.ifa_flags as i32;
            if (flags & libc::IFF_UP) == 0 || (flags & libc::IFF_LOOPBACK) != 0 {
                continue;
            }
            if (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy();
            let is_overlay_iface = (flags & libc::IFF_POINTOPOINT) != 0
                || is_virtual_iface_name(&name)
                || is_linux_tun_device(&name);
            if !is_overlay_iface {
                continue;
            }
            // Skip MoraLink's own TUN (already guarded by ACTIVE_OVERLAY_CIDR).
            if name.to_ascii_lowercase().starts_with("moralink") {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            if ip.is_loopback() || ip.is_unspecified() || ip.is_link_local() {
                continue;
            }
            let prefix_len = if !ifa.ifa_netmask.is_null()
                && (*ifa.ifa_netmask).sa_family as i32 == libc::AF_INET
            {
                let mask_sin = &*(ifa.ifa_netmask as *const libc::sockaddr_in);
                let mask = u32::from_be(mask_sin.sin_addr.s_addr);
                let ones = mask.leading_ones() as u8;
                if (8..=32).contains(&ones) { ones } else { 24 }
            } else {
                24
            };
            cidrs.push((ip, prefix_len));
        }
        libc::freeifaddrs(ifap);
    }
    astmora_p2p::link::set_extra_overlay_cidrs(cidrs);
}

#[cfg(not(unix))]
fn refresh_local_overlay_exclusions() {}

#[cfg(unix)]
fn list_physical_unix_ipv4s() -> Vec<std::net::Ipv4Addr> {
    let mut preferred = Vec::new();
    let mut others = Vec::new();
    unsafe {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifap) != 0 || ifap.is_null() {
            return preferred;
        }
        let mut cur = ifap;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || ifa.ifa_name.is_null() {
                continue;
            }
            let flags = ifa.ifa_flags as i32;
            // Skip DOWN, LOOPBACK, and POINTOPOINT (all TUN/VPN virtual adapters).
            if (flags & libc::IFF_UP) == 0
                || (flags & libc::IFF_LOOPBACK) != 0
                || (flags & libc::IFF_POINTOPOINT) != 0
            {
                continue;
            }
            if (*ifa.ifa_addr).sa_family as i32 != libc::AF_INET {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy();
            if is_virtual_iface_name(&name) || is_linux_tun_device(&name) {
                continue;
            }
            let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
            let ip = std::net::Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() {
                continue;
            }
            if ip.octets()[0] == 192 && ip.octets()[1] == 168 {
                if !preferred.contains(&ip) {
                    preferred.push(ip);
                }
            } else if !others.contains(&ip) {
                others.push(ip);
            }
        }
        libc::freeifaddrs(ifap);
    }
    preferred.extend(others);
    preferred
}

fn detect_outbound_ip(server_url: &str) -> Option<std::net::IpAddr> {
    let trimmed = server_url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()?;
    let host_port = if trimmed.contains(':') {
        trimmed.to_string()
    } else {
        format!("{trimmed}:80")
    };
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect(host_port).ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if ip.is_unspecified() || ip.is_loopback() {
        None
    } else {
        Some(ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stun_discovery_cache_dedups_multi_wan_anchors_and_triggers_rescan_on_change() {
        let mut cache = StunDiscoveryCache::default();
        let t0 = Instant::now();
        assert!(!cache.can_use_sticky(t0));

        let srv1: SocketAddr = "198.51.100.1:3478".parse().unwrap();
        let srv2: SocketAddr = "198.51.100.2:3478".parse().unwrap();
        let srv3: SocketAddr = "198.51.100.3:3478".parse().unwrap();
        let srv4: SocketAddr = "198.51.100.18:16881".parse().unwrap();
        let wan1: SocketAddr = "203.0.113.10:16882".parse().unwrap();
        let wan2: SocketAddr = "203.0.113.11:16882".parse().unwrap();

        cache.update_from_full_scan(
            &[(srv1, wan1), (srv2, wan2), (srv3, wan1), (srv4, wan2)],
            t0,
        );
        // 4 STUN servers collapsing into 2 unique WANs must yield only 2 sticky anchors.
        assert_eq!(cache.sticky_anchors, vec![(srv1, wan1), (srv2, wan2)]);
        assert!(cache.can_use_sticky(t0 + Duration::from_secs(25)));
        assert!(!cache.can_use_sticky(t0 + FULL_STUN_RESCAN_INTERVAL));

        // Unchanged sticky responses stay on the 2-packet fast path.
        assert!(cache.sticky_results_unchanged(&[(srv1, wan1), (srv2, wan2)]));
        // Dropped sticky server or WAN IP change forces an immediate full multi-WAN rescan.
        assert!(!cache.sticky_results_unchanged(&[(srv1, wan1)]));
        let wan2_new: SocketAddr = "203.0.113.12:16882".parse().unwrap();
        assert!(!cache.sticky_results_unchanged(&[(srv1, wan1), (srv2, wan2_new)]));
    }

    #[test]
    fn clean_stun_selection_drops_proxy_and_relay_outliers_when_domestic_stun_succeeds() {
        let stun_a: SocketAddr = "106.12.251.52:3478".parse().unwrap();
        let stun_b: SocketAddr = "106.12.71.140:3478".parse().unwrap();
        let relay_cn: SocketAddr = "47.106.71.234:26880".parse().unwrap();
        let relay_overseas: SocketAddr = "144.225.124.184:16880".parse().unwrap();

        let wan_a: SocketAddr = "116.30.193.49:45494".parse().unwrap();
        let wan_b: SocketAddr = "116.30.193.50:45494".parse().unwrap();
        let relay_inconsistent_port: SocketAddr = "116.30.193.50:2369".parse().unwrap();
        let overseas_proxy_ip: SocketAddr = "157.20.199.4:45494".parse().unwrap();

        // Domestic public STUN succeeded -> drop overseas proxy IP and inconsistent Relay port!
        let picked = select_clean_stun_results(
            45494,
            &[(stun_a, wan_a), (stun_b, wan_b)],
            &[
                (relay_cn, relay_inconsistent_port),
                (relay_overseas, overseas_proxy_ip),
            ],
        );
        assert_eq!(picked, vec![(stun_a, wan_a), (stun_b, wan_b)]);

        // Consistent Cone-NAT translation (local port 64954 -> external port 5654 on dual WAN) is preserved.
        let desk_a: SocketAddr = "183.23.180.133:5654".parse().unwrap();
        let desk_b: SocketAddr = "183.23.228.107:5654".parse().unwrap();
        let picked_desk = select_clean_stun_results(
            64954,
            &[(stun_a, desk_a), (stun_b, desk_b)],
            &[(relay_overseas, "157.20.199.4:5654".parse().unwrap())],
        );
        assert_eq!(picked_desk, vec![(stun_a, desk_a), (stun_b, desk_b)]);

        // Dual-WAN mixed NAT: WAN #1 preserves local_port while WAN #2 translates to another port -> BOTH kept!
        let desk_wan1: SocketAddr = "183.23.180.133:56865".parse().unwrap();
        let desk_wan2_translated: SocketAddr = "183.23.228.107:12345".parse().unwrap();
        let picked_mixed = select_clean_stun_results(
            56865,
            &[(stun_a, desk_wan1), (stun_b, desk_wan2_translated)],
            &[(relay_overseas, "157.20.199.4:56865".parse().unwrap())],
        );
        assert_eq!(
            picked_mixed,
            vec![(stun_a, desk_wan1), (stun_b, desk_wan2_translated)]
        );

        // When public STUN is blocked/empty (e.g. corporate UDP 3478 block or local test relay),
        // fall back cleanly to valid Relay STUN reflections.
        let fallback = select_clean_stun_results(
            45494,
            &[],
            &[(relay_cn, relay_inconsistent_port)],
        );
        assert_eq!(fallback, vec![(relay_cn, relay_inconsistent_port)]);
    }
}

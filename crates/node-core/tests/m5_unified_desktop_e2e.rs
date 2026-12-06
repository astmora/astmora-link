//! M5 End-to-End Integration Test for the Unified All-in-One Desktop App (`ctl` + `node`).
//!
//! Verifies the full zero-CLI desktop lifecycle against a real in-process `RunningServer`:
//! 1. Persistent local loopback console starts cleanly BEFORE login and BEFORE join.
//! 2. `GET /` injects both `__MORALINK_LOCAL_TOKEN__` and `__MORALINK_DESKTOP_UNIFIED__=true`.
//! 3. `POST /api/local/login` authenticates, persists `desktop.json` & `profile.json`, and
//!    activates `/api/v1/*` reverse proxy.
//! 4. `POST /api/local/join` with an EMPTY `join_key` automatically mints a single-use Join Key
//!    via the logged-in session, joins this device, persists `node.json`, wakes the supervisor,
//!    and brings live `NodeRuntime` online with a real `100.64.x.x` virtual IP.
//! 5. `POST /api/local/node/control` (`set_inbound`, `stop`, `start`, `set_autostart`, `unjoin`)
//!    and `POST /api/local/logout` all work without ever tearing down the local console server.

use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::{
    Capability, CapabilitySet, InboundMode, LocalSovereigntyPolicy, NodeKeypair,
};
use astmora_node_core::{
    ActionRegistry, AutostartHook, NodeConfig, NodeRuntime, SupervisorCmd, UnifiedDesktopState,
    build_unified_desktop_router,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[tokio::test]
async fn m5_unified_desktop_zero_cli_login_auto_join_and_node_control_e2e() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.m5.unified").unwrap();
    let engine = ControlEngine::new(store);
    let (_account, _boot) = engine
        .bootstrap_owner("admin", "pass-m5-unified", now)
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

    let tmp_dir =
        std::env::temp_dir().join(format!("moralink-m5-test-{}", uuid::Uuid::now_v7().simple()));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let keys = Arc::new(NodeKeypair::generate());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    let local_base = format!("http://{local_addr}");

    let (sup_tx, mut sup_rx) = mpsc::unbounded_channel::<SupervisorCmd>();
    let autostart_flag = Arc::new(AtomicBool::new(false));
    let autostart_flag_c = autostart_flag.clone();
    let autostart_hook: AutostartHook = Arc::new(move |set_opt| {
        if let Some(v) = set_opt {
            autostart_flag_c.store(v, Ordering::Relaxed);
        }
        Ok(autostart_flag_c.load(Ordering::Relaxed))
    });

    let state = UnifiedDesktopState::new(
        tmp_dir.clone(),
        keys.clone(),
        local_addr.port(),
        Some(16890),
        true,
        sup_tx,
        Some(autostart_hook),
    );
    let local_token = state.token.clone();

    let router = build_unified_desktop_router(state.clone());
    let http_task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // Background supervisor mirroring `apps/node/src/main.rs` unified `app` loop.
    let sup_state = state.clone();
    let sup_keys = keys.clone();
    let sup_port = local_addr.port();
    let sup_task = tokio::spawn(async move {
        loop {
            while sup_rx.try_recv().is_ok() {}
            let maybe_saved = sup_state.node_state.read().unwrap().clone();
            let enabled = sup_state.is_node_enabled();
            let Some(saved) = maybe_saved.filter(|_| enabled) else {
                sup_state.set_live_node(None);
                sup_state.set_node_connecting(false);
                match sup_rx.recv().await {
                    Some(_) => continue,
                    None => break,
                }
            };
            let inbound_mode = match sup_state.inbound_mode_str().as_str() {
                "controller-only" => InboundMode::ControllerOnly,
                "confirm" => InboundMode::Confirm,
                _ => InboundMode::Unattended,
            };
            let policy = LocalSovereigntyPolicy {
                inbound_mode,
                managed_only: true,
                allow_ai_agent: true,
                agent_virtual_only: false,
                allowed_caps: CapabilitySet::from_iter([
                    Capability::Observe,
                    Capability::Control,
                    Capability::Exec,
                    Capability::PortForward,
                ]),
                allowed_targets: None,
                allowed_actions: None,
            };
            let actions = ActionRegistry::with_defaults(sup_keys.node_id(), saved.node_name.clone());
            let cfg = NodeConfig {
                server_url: saved.server_url.clone(),
                node_name: saved.node_name.clone(),
                udp_bind: "127.0.0.1:0".parse().unwrap(),
                local_api_bind: None,
                proxy_bind: None,
                stream_port: Some(16890),
                native_viewer_supported: true,
                policy,
                heartbeat_secs: 25,
                udp_socket: None,
                system_dns: false,
            };
            sup_state.set_node_connecting(true);
            let connect_res = tokio::select! {
                cmd = sup_rx.recv() => {
                    sup_state.set_node_connecting(false);
                    if cmd.is_none() {
                        break;
                    }
                    continue;
                }
                res = NodeRuntime::start_with_advertised_api_port(
                    cfg,
                    sup_keys.clone(),
                    actions,
                    None,
                    Some(sup_port),
                ) => res,
            };
            match connect_res {
                Ok(runtime) => {
                    if !sup_state.is_node_enabled() || sup_state.node_state.read().unwrap().is_none() {
                        runtime.shutdown();
                        sup_state.set_live_node(None);
                        sup_state.set_node_connecting(false);
                        continue;
                    }
                    sup_state.set_live_node(Some(runtime.local_console_state()));
                    sup_state.set_node_connecting(false);
                    tokio::select! {
                        cmd = sup_rx.recv() => {
                            sup_state.set_live_node(None);
                            runtime.shutdown();
                            if cmd.is_none() {
                                break;
                            }
                        }
                        _ = runtime.wait_disconnected() => {
                            sup_state.set_live_node(None);
                            runtime.shutdown();
                        }
                    }
                }
                Err(e) => {
                    sup_state.set_live_node(None);
                    sup_state.set_node_connecting(false);
                    sup_state.set_node_error(Some(e.to_string()));
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Index HTML injects both local token and desktop-unified flag before any setup.
    let index_html = client
        .get(format!("{local_base}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(index_html.contains("__MORALINK_LOCAL_TOKEN__"));
    assert!(index_html.contains("__MORALINK_DESKTOP_UNIFIED__=true"));

    // 2. Ping & unconfigured status.
    let ping: Value = client
        .get(format!("{local_base}/api/local/ping"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ping["ok"], true);
    assert_eq!(ping["unified_app"], true);
    assert_eq!(ping["joined"], false);
    assert_eq!(ping["node_running"], false);

    let status0: Value = client
        .get(format!("{local_base}/api/local/status"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status0["server_configured"], false);
    assert_eq!(status0["has_access_key"], false);
    assert_eq!(status0["joined"], false);
    assert_eq!(status0["node_running"], false);

    // 3. `/api/v1/health` before server configured returns structured 503.
    let pre_health = client
        .get(format!("{local_base}/api/v1/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(pre_health.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let pre_body: Value = pre_health.json().await.unwrap();
    assert_eq!(pre_body["code"], "server_not_configured");

    // 4. Login via `/api/local/login` (controller onboarding) -> persists desktop.json & profile.json!
    let login_resp: Value = client
        .post(format!("{local_base}/api/local/login"))
        .bearer_auth(&local_token)
        .json(&json!({
            "server_url": server_url,
            "username": "admin",
            "password": "pass-m5-unified",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(login_resp["ok"], true);
    let access_key = login_resp["access_key"].as_str().unwrap().to_string();
    assert!(access_key.starts_with("amk_"));
    assert!(tmp_dir.join("desktop.json").is_file());
    assert!(tmp_dir.join("profile.json").is_file());

    // `/api/v1/health` now proxies cleanly to RunningServer!
    let health_ok: Value = client
        .get(format!("{local_base}/api/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health_ok["ok"], true);

    // 5. 1-Click Auto-Join via `/api/local/join` with EMPTY `join_key`!
    let join_resp: Value = client
        .post(format!("{local_base}/api/local/join"))
        .bearer_auth(&local_token)
        .json(&json!({
            "name": "Win-AllInOne-Test",
            "join_key": "",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(join_resp["ok"], true, "auto-join failed: {join_resp}");
    assert_eq!(join_resp["node_running"], true);
    let vip = join_resp["virtual_ip"].as_str().unwrap();
    assert!(vip.starts_with("10.123.45."), "unexpected VIP: {vip}");
    assert!(tmp_dir.join("node.json").is_file());

    // Verify local status reflects online node + forwards enabled + self asset visible via /api/v1/assets.
    let status1: Value = client
        .get(format!("{local_base}/api/local/status"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status1["joined"], true);
    assert_eq!(status1["node_running"], true);
    assert_eq!(status1["forwards_supported"], true);
    assert_eq!(status1["self_node_name"], "Win-AllInOne-Test");

    let assets: Vec<Value> = client
        .get(format!("{local_base}/api/v1/assets"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        assets
            .iter()
            .any(|a| a["name"] == "Win-AllInOne-Test" && a["online"] == true),
        "joined desktop node not online in assets: {assets:?}"
    );

    // 6. Test node controls: inbound mode, autostart, stop (console stays alive!), start, unjoin, logout.
    let inbound_res: Value = client
        .post(format!("{local_base}/api/local/node/control"))
        .bearer_auth(&local_token)
        .json(&json!({ "action": "set_inbound", "inbound_mode": "confirm" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(inbound_res["ok"], true);
    assert_eq!(inbound_res["inbound_mode"], "confirm");

    let auto_on: Value = client
        .post(format!("{local_base}/api/local/node/control"))
        .bearer_auth(&local_token)
        .json(&json!({ "action": "set_autostart", "enabled": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_on["autostart_enabled"], true);
    assert!(autostart_flag.load(Ordering::Relaxed));

    let stop_res: Value = client
        .post(format!("{local_base}/api/local/node/control"))
        .bearer_auth(&local_token)
        .json(&json!({ "action": "stop" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_res["ok"], true);
    assert_eq!(stop_res["node_running"], false);

    // Local console & `/api/v1/assets` proxy MUST remain alive while node is paused!
    let still_ok = client
        .get(format!("{local_base}/api/v1/assets"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap();
    assert!(still_ok.status().is_success());

    let start_res: Value = client
        .post(format!("{local_base}/api/local/node/control"))
        .bearer_auth(&local_token)
        .json(&json!({ "action": "start" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start_res["ok"], true);
    assert_eq!(start_res["node_running"], true);

    let unjoin_res: Value = client
        .post(format!("{local_base}/api/local/node/control"))
        .bearer_auth(&local_token)
        .json(&json!({ "action": "unjoin" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unjoin_res["ok"], true);
    assert_eq!(unjoin_res["joined"], false);
    assert!(!tmp_dir.join("node.json").exists());

    let logout_res: Value = client
        .post(format!("{local_base}/api/local/logout"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(logout_res["ok"], true);
    assert!(!tmp_dir.join("profile.json").exists());

    // Cleanup
    sup_task.abort();
    http_task.abort();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

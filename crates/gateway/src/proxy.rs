//! Lightweight HTTP/HTTPS reverse proxy engine (`hyper 1` + `tokio-rustls`)
//! supporting:
//! - Exact & wildcard host routing + longest path prefix matching
//! - Direct HTTP/HTTPS upstreams, Self Control Console, and PeerLink zero-trust node tunnels
//! - Seamless WebSocket (`101 Switching Protocols`) bidirectional upgrades
//! - In-memory ACME HTTP-01 challenge interception (`/.well-known/acme-challenge/{token}`)
//! - Force HTTPS redirect, Basic Auth, and built-in MoraLink Login Gate
//! - Live hot-rebind of HTTP/HTTPS listener addresses and bounded access log ring buffer

use std::{
    collections::VecDeque,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use argon2::{Argon2, PasswordHash, PasswordVerifier};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use bytes::Bytes;
use chrono::Utc;
use http::{
    HeaderName, HeaderValue, Method, Request, Response, StatusCode, Uri,
    header::{
        AUTHORIZATION, CONNECTION, CONTENT_TYPE, COOKIE, HOST, LOCATION, SET_COOKIE, UPGRADE,
        WWW_AUTHENTICATE,
    },
};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{body::Incoming, server::conn::http1 as server_http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rustls_pki_types::ServerName;
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::JoinHandle,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tracing::{debug, info, warn};

use crate::{
    GatewayBackend,
    acme::Http01ChallengeStore,
    error::{GatewayError, GatewayResult},
    models::{
        GatewayAccessLogEntry, GatewayListenerConfig, GatewayRoute, match_route, normalize_host,
        normalize_path_prefix,
    },
    tls::{DynamicCertResolver, build_tls_server_config, build_upstream_tls_client_config},
};

pub trait AsyncIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncIo for T {}
pub type BoxedGatewayIo = Pin<Box<dyn AsyncIo>>;

type ProxyBody = BoxBody<Bytes, hyper::Error>;

const MAX_ACCESS_LOGS: usize = 500;
const MORALINK_GW_COOKIE: &str = "astmora_gw_key";

struct ListenerSlot {
    bind: String,
    bound_addr: Option<SocketAddr>,
    error: Option<String>,
    shutdown_tx: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl Default for ListenerSlot {
    fn default() -> Self {
        Self {
            bind: String::new(),
            bound_addr: None,
            error: None,
            shutdown_tx: None,
            task: None,
        }
    }
}

impl ListenerSlot {
    fn stop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.bound_addr = None;
        self.error = None;
    }
}

pub struct ProxyRuntime<B: GatewayBackend> {
    backend: Arc<B>,
    control_http_addr: RwLock<Option<SocketAddr>>,
    routes: RwLock<Vec<GatewayRoute>>,
    cert_resolver: Arc<DynamicCertResolver>,
    http01: Http01ChallengeStore,
    config: RwLock<GatewayListenerConfig>,
    http_slot: Mutex<ListenerSlot>,
    https_slot: Mutex<ListenerSlot>,
    logs: Mutex<VecDeque<GatewayAccessLogEntry>>,
    total_requests: AtomicU64,
    total_errors: AtomicU64,
}

impl<B: GatewayBackend> ProxyRuntime<B> {
    pub fn new(
        backend: Arc<B>,
        cert_resolver: Arc<DynamicCertResolver>,
        http01: Http01ChallengeStore,
    ) -> Arc<Self> {
        Arc::new(Self {
            backend,
            control_http_addr: RwLock::new(None),
            routes: RwLock::new(Vec::new()),
            cert_resolver,
            http01,
            config: RwLock::new(GatewayListenerConfig::default()),
            http_slot: Mutex::new(ListenerSlot::default()),
            https_slot: Mutex::new(ListenerSlot::default()),
            logs: Mutex::new(VecDeque::with_capacity(MAX_ACCESS_LOGS)),
            total_requests: AtomicU64::new(0),
            total_errors: AtomicU64::new(0),
        })
    }

    pub fn set_control_http_addr(&self, addr: SocketAddr) {
        if let Ok(mut g) = self.control_http_addr.write() {
            *g = Some(addr);
        }
    }

    pub fn replace_routes(&self, routes: Vec<GatewayRoute>) {
        if let Ok(mut g) = self.routes.write() {
            *g = routes;
        }
    }

    pub fn route_counts(&self) -> (usize, usize) {
        self.routes
            .read()
            .map(|r| (r.len(), r.iter().filter(|x| x.enabled).count()))
            .unwrap_or((0, 0))
    }

    pub fn recent_logs(&self, limit: usize) -> Vec<GatewayAccessLogEntry> {
        let cap = limit.clamp(1, MAX_ACCESS_LOGS);
        self.logs
            .lock()
            .map(|q| q.iter().rev().take(cap).cloned().collect())
            .unwrap_or_default()
    }

    pub fn counters(&self) -> (u64, u64) {
        (
            self.total_requests.load(Ordering::Relaxed),
            self.total_errors.load(Ordering::Relaxed),
        )
    }

    pub fn listener_state(
        &self,
    ) -> (
        GatewayListenerConfig,
        Option<SocketAddr>,
        Option<String>,
        Option<SocketAddr>,
        Option<String>,
    ) {
        let cfg = self.config.read().map(|g| g.clone()).unwrap_or_default();
        let (http_addr, http_err) = self
            .http_slot
            .lock()
            .map(|s| (s.bound_addr, s.error.clone()))
            .unwrap_or((None, None));
        let (https_addr, https_err) = self
            .https_slot
            .lock()
            .map(|s| (s.bound_addr, s.error.clone()))
            .unwrap_or((None, None));
        (cfg, http_addr, http_err, https_addr, https_err)
    }

    /// Applies listener configuration live (starts, stops, or rebinds HTTP & HTTPS ports).
    pub async fn apply_config(self: &Arc<Self>, cfg: GatewayListenerConfig) {
        if let Ok(mut g) = self.config.write() {
            *g = cfg.clone();
        }

        // Stop existing listeners first
        {
            if let Ok(mut s) = self.http_slot.lock() {
                s.stop();
                s.bind = cfg.http_bind.clone();
            }
            if let Ok(mut s) = self.https_slot.lock() {
                s.stop();
                s.bind = cfg.https_bind.clone();
            }
        }

        if !cfg.enabled {
            info!("astmora-gateway listeners disabled");
            return;
        }

        // Bind HTTP listener if configured
        let http_bind = cfg.http_bind.trim().to_owned();
        if !http_bind.is_empty() {
            match TcpListener::bind(&http_bind).await {
                Ok(listener) => {
                    let local = listener.local_addr().ok();
                    let (tx, rx) = watch::channel(false);
                    let rt = self.clone();
                    let task = tokio::spawn(async move {
                        run_http_accept_loop(rt, listener, rx).await;
                    });
                    if let Ok(mut slot) = self.http_slot.lock() {
                        slot.bound_addr = local;
                        slot.error = None;
                        slot.shutdown_tx = Some(tx);
                        slot.task = Some(task);
                    }
                    info!(addr = ?local, "astmora-gateway HTTP listener started");
                }
                Err(e) => {
                    let msg = format!("绑定 HTTP 监听 `{http_bind}` 失败: {e}");
                    warn!("{msg}");
                    if let Ok(mut slot) = self.http_slot.lock() {
                        slot.error = Some(msg);
                    }
                }
            }
        }

        // Bind HTTPS listener if configured
        let https_bind = cfg.https_bind.trim().to_owned();
        if !https_bind.is_empty() {
            match build_tls_server_config(self.cert_resolver.clone()) {
                Ok(tls_cfg) => match TcpListener::bind(&https_bind).await {
                    Ok(listener) => {
                        let local = listener.local_addr().ok();
                        let (tx, rx) = watch::channel(false);
                        let rt = self.clone();
                        let acceptor = TlsAcceptor::from(tls_cfg);
                        let task = tokio::spawn(async move {
                            run_https_accept_loop(rt, listener, acceptor, rx).await;
                        });
                        if let Ok(mut slot) = self.https_slot.lock() {
                            slot.bound_addr = local;
                            slot.error = None;
                            slot.shutdown_tx = Some(tx);
                            slot.task = Some(task);
                        }
                        info!(addr = ?local, "astmora-gateway HTTPS listener started");
                    }
                    Err(e) => {
                        let msg = format!("绑定 HTTPS 监听 `{https_bind}` 失败: {e}");
                        warn!("{msg}");
                        if let Ok(mut slot) = self.https_slot.lock() {
                            slot.error = Some(msg);
                        }
                    }
                },
                Err(e) => {
                    let msg = format!("初始化 HTTPS TLS 配置失败: {e}");
                    warn!("{msg}");
                    if let Ok(mut slot) = self.https_slot.lock() {
                        slot.error = Some(msg);
                    }
                }
            }
        }
    }

    pub fn shutdown(&self) {
        if let Ok(mut s) = self.http_slot.lock() {
            s.stop();
        }
        if let Ok(mut s) = self.https_slot.lock() {
            s.stop();
        }
    }

    fn record_log(&self, entry: GatewayAccessLogEntry) {
        self.total_requests.fetch_add(1, Ordering::Relaxed);
        if entry.status >= 400 {
            self.total_errors.fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(mut q) = self.logs.lock() {
            if q.len() >= MAX_ACCESS_LOGS {
                q.pop_front();
            }
            q.push_back(entry);
        }
    }

    fn https_listen_port(&self) -> Option<u16> {
        self.https_slot
            .lock()
            .ok()
            .and_then(|s| s.bound_addr.map(|a| a.port()))
    }
}

async fn run_http_accept_loop<B: GatewayBackend>(
    rt: Arc<ProxyRuntime<B>>,
    listener: TcpListener,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer_addr)) => {
                        let _ = stream.set_nodelay(true);
                        let rt_c = rt.clone();
                        tokio::spawn(async move {
                            let io = TokioIo::new(stream);
                            let svc = service_fn(move |req| {
                                handle_proxy_request(rt_c.clone(), req, peer_addr, false)
                            });
                            if let Err(e) = server_http1::Builder::new()
                                .preserve_header_case(true)
                                .title_case_headers(true)
                                .serve_connection(io, svc)
                                .with_upgrades()
                                .await
                            {
                                debug!("gateway HTTP conn closed: {e}");
                            }
                        });
                    }
                    Err(e) => {
                        warn!("gateway HTTP accept error: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn run_https_accept_loop<B: GatewayBackend>(
    rt: Arc<ProxyRuntime<B>>,
    listener: TcpListener,
    acceptor: TlsAcceptor,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer_addr)) => {
                        let _ = stream.set_nodelay(true);
                        let rt_c = rt.clone();
                        let acc_c = acceptor.clone();
                        tokio::spawn(async move {
                            let tls_stream = match acc_c.accept(stream).await {
                                Ok(s) => s,
                                Err(e) => {
                                    debug!(%peer_addr, "gateway TLS handshake failed: {e}");
                                    return;
                                }
                            };
                            let io = TokioIo::new(tls_stream);
                            let svc = service_fn(move |req| {
                                handle_proxy_request(rt_c.clone(), req, peer_addr, true)
                            });
                            if let Err(e) = server_http1::Builder::new()
                                .preserve_header_case(true)
                                .title_case_headers(true)
                                .serve_connection(io, svc)
                                .with_upgrades()
                                .await
                            {
                                debug!("gateway HTTPS conn closed: {e}");
                            }
                        });
                    }
                    Err(e) => {
                        warn!("gateway HTTPS accept error: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    }
                }
            }
        }
    }
}

async fn handle_proxy_request<B: GatewayBackend>(
    rt: Arc<ProxyRuntime<B>>,
    mut req: Request<Incoming>,
    peer_addr: SocketAddr,
    is_tls: bool,
) -> Result<Response<ProxyBody>, hyper::Error> {
    let started = Instant::now();
    let method = req.method().clone();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_owned())
        .unwrap_or_else(|| "/".to_owned());
    let req_path = req.uri().path().to_owned();
    let raw_host = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| req.uri().host())
        .unwrap_or("")
        .to_owned();
    let norm_host = normalize_host(&raw_host);
    let client_ip = peer_addr.ip().to_string();

    // 1. Always serve active ACME HTTP-01 challenges first
    if !is_tls && let Some(token) = req_path.strip_prefix("/.well-known/acme-challenge/") {
        if let Some(key_auth) = rt.http01.get(token) {
            let resp = text_response(StatusCode::OK, key_auth);
            rt.record_log(GatewayAccessLogEntry {
                ts: Utc::now().timestamp(),
                client_ip,
                method: method.to_string(),
                host: norm_host,
                path: req_path,
                route_id: None,
                route_name: Some("acme-http01".to_owned()),
                upstream_kind: "acme".to_owned(),
                status: 200,
                latency_ms: started.elapsed().as_millis() as u64,
                tls: false,
            });
            return Ok(resp);
        }
    }

    // 2. Match route
    let matched = {
        rt.routes
            .read()
            .ok()
            .and_then(|list| match_route(&list, &norm_host, &req_path).cloned())
    };
    let Some(route) = matched else {
        let resp = html_response(
            StatusCode::BAD_GATEWAY,
            &format!(
                "<!doctype html><html><body style='font-family:system-ui;padding:40px'><h2>502 No Gateway Route</h2><p>Host <code>{}</code> has no active route in Astmora Gateway.</p></body></html>",
                escape_html(&norm_host)
            ),
        );
        rt.record_log(GatewayAccessLogEntry {
            ts: Utc::now().timestamp(),
            client_ip,
            method: method.to_string(),
            host: norm_host,
            path: req_path,
            route_id: None,
            route_name: None,
            upstream_kind: "none".to_owned(),
            status: 502,
            latency_ms: started.elapsed().as_millis() as u64,
            tls: is_tls,
        });
        return Ok(resp);
    };

    // 3. Force HTTPS redirect when requested on HTTP and HTTPS listener is active
    if !is_tls && route.force_https {
        if let Some(https_port) = rt.https_listen_port() {
            let authority = if https_port == 443 {
                norm_host.clone()
            } else {
                format!("{norm_host}:{https_port}")
            };
            let target = format!("https://{authority}{path_and_query}");
            let mut resp = Response::new(full_body(Bytes::new()));
            *resp.status_mut() = StatusCode::MOVED_PERMANENTLY;
            if let Ok(val) = HeaderValue::from_str(&target) {
                resp.headers_mut().insert(LOCATION, val);
            }
            rt.record_log(GatewayAccessLogEntry {
                ts: Utc::now().timestamp(),
                client_ip,
                method: method.to_string(),
                host: norm_host,
                path: req_path,
                route_id: Some(route.id.clone()),
                route_name: Some(route.name.clone()),
                upstream_kind: "redirect".to_owned(),
                status: 301,
                latency_ms: started.elapsed().as_millis() as u64,
                tls: false,
            });
            return Ok(resp);
        }
    }

    // 4. Built-in MoraLink Gateway auth portal endpoints
    if route.auth_mode == "moralink" {
        if req_path == "/__astmora_gw__/logout" {
            let mut resp = Response::new(full_body(Bytes::new()));
            *resp.status_mut() = StatusCode::FOUND;
            resp.headers_mut()
                .insert(LOCATION, HeaderValue::from_static("/"));
            resp.headers_mut().insert(
                SET_COOKIE,
                HeaderValue::from_str(&format!(
                    "{MORALINK_GW_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
                ))
                .unwrap(),
            );
            return Ok(resp);
        }
        if req_path == "/__astmora_gw__/login" && method == Method::POST {
            let resp = handle_moralink_gate_login(&rt, req, is_tls).await;
            let status = resp.status().as_u16();
            rt.record_log(GatewayAccessLogEntry {
                ts: Utc::now().timestamp(),
                client_ip,
                method: method.to_string(),
                host: norm_host,
                path: req_path,
                route_id: Some(route.id.clone()),
                route_name: Some(route.name.clone()),
                upstream_kind: "auth".to_owned(),
                status,
                latency_ms: started.elapsed().as_millis() as u64,
                tls: is_tls,
            });
            return Ok(resp);
        }
    }

    // 5. Enforce route authentication gate
    if let Some(auth_resp) = check_route_auth(&rt, &route, &req, &path_and_query).await {
        let status = auth_resp.status().as_u16();
        rt.record_log(GatewayAccessLogEntry {
            ts: Utc::now().timestamp(),
            client_ip,
            method: method.to_string(),
            host: norm_host,
            path: req_path,
            route_id: Some(route.id.clone()),
            route_name: Some(route.name.clone()),
            upstream_kind: route.upstream_kind.clone(),
            status,
            latency_ms: started.elapsed().as_millis() as u64,
            tls: is_tls,
        });
        return Ok(auth_resp);
    }

    // 6. Serve static site directly or forward request (with optional WebSocket upgrade)
    let client_accepts_gzip = req
        .headers()
        .get(http::header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().contains("gzip"))
        .unwrap_or(false);
    let is_head_req = method == Method::HEAD;

    let result = if route.upstream_kind == "static" {
        serve_static_dir(&route, &req, client_accepts_gzip).await
    } else {
        forward_to_upstream(
            &rt,
            &route,
            &mut req,
            &raw_host,
            &client_ip,
            is_tls,
            client_accepts_gzip && !is_head_req,
        )
        .await
    };

    let resp = match result {
        Ok(r) => r,
        Err(e) => {
            warn!(route = %route.name, "gateway upstream error: {e}");
            text_response(StatusCode::BAD_GATEWAY, format!("502 Bad Gateway: {e}"))
        }
    };
    let status = resp.status().as_u16();
    rt.record_log(GatewayAccessLogEntry {
        ts: Utc::now().timestamp(),
        client_ip,
        method: method.to_string(),
        host: norm_host,
        path: req_path,
        route_id: Some(route.id.clone()),
        route_name: Some(route.name.clone()),
        upstream_kind: route.upstream_kind.clone(),
        status,
        latency_ms: started.elapsed().as_millis() as u64,
        tls: is_tls,
    });
    Ok(resp)
}

async fn check_route_auth<B: GatewayBackend>(
    rt: &Arc<ProxyRuntime<B>>,
    route: &GatewayRoute,
    req: &Request<Incoming>,
    original_pq: &str,
) -> Option<Response<ProxyBody>> {
    match route.auth_mode.as_str() {
        "basic" => {
            let ok = req
                .headers()
                .get(AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Basic "))
                .and_then(|b64| B64.decode(b64.trim()).ok())
                .and_then(|raw| String::from_utf8(raw).ok())
                .and_then(|pair| {
                    let (u, p) = pair.split_once(':')?;
                    let user_ok = bool::from(
                        u.as_bytes()
                            .ct_eq(route.auth_config.basic_username.as_bytes()),
                    );
                    let hash = PasswordHash::new(&route.auth_config.basic_password_hash).ok()?;
                    let pass_ok = Argon2::default()
                        .verify_password(p.as_bytes(), &hash)
                        .is_ok();
                    Some(user_ok && pass_ok)
                })
                .unwrap_or(false);
            if ok {
                None
            } else {
                let mut resp = text_response(StatusCode::UNAUTHORIZED, "401 Unauthorized".into());
                resp.headers_mut().insert(
                    WWW_AUTHENTICATE,
                    HeaderValue::from_static("Basic realm=\"Astmora Gateway\""),
                );
                Some(resp)
            }
        }
        "moralink" => {
            let token = extract_cookie(req.headers(), MORALINK_GW_COOKIE).or_else(|| {
                req.headers()
                    .get(AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.strip_prefix("Bearer "))
                    .map(|s| s.trim().to_owned())
            });
            if let Some(tok) = token
                && rt.backend.verify_access_key(&tok).await.is_ok()
            {
                return None;
            }
            let wants_html = req
                .headers()
                .get(http::header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .map(|a| a.contains("text/html"))
                .unwrap_or(false);
            if wants_html {
                Some(html_response(
                    StatusCode::UNAUTHORIZED,
                    &render_moralink_login_html(&route.name, original_pq, None),
                ))
            } else {
                Some(text_response(
                    StatusCode::UNAUTHORIZED,
                    "401 MoraLink Gateway Authentication Required".into(),
                ))
            }
        }
        _ => None,
    }
}

async fn handle_moralink_gate_login<B: GatewayBackend>(
    rt: &Arc<ProxyRuntime<B>>,
    req: Request<Incoming>,
    is_tls: bool,
) -> Response<ProxyBody> {
    let body_bytes = match req.into_body().collect().await {
        Ok(c) => c.to_bytes(),
        Err(_) => {
            return html_response(
                StatusCode::BAD_REQUEST,
                &render_moralink_login_html("Astmora Gateway", "/", Some("读取表单失败")),
            );
        }
    };
    let form = parse_url_encoded(&String::from_utf8_lossy(&body_bytes));
    let username = form.get("username").map(String::as_str).unwrap_or("");
    let password = form.get("password").map(String::as_str).unwrap_or("");
    let redirect = form
        .get("redirect")
        .map(String::as_str)
        .filter(|r| r.starts_with('/') && !r.starts_with("//"))
        .unwrap_or("/");

    match rt.backend.login_for_gateway(username, password).await {
        Ok(access_key) => {
            let mut resp = Response::new(full_body(Bytes::new()));
            *resp.status_mut() = StatusCode::FOUND;
            if let Ok(loc) = HeaderValue::from_str(redirect) {
                resp.headers_mut().insert(LOCATION, loc);
            }
            let secure = if is_tls { "; Secure" } else { "" };
            let cookie = format!(
                "{MORALINK_GW_COOKIE}={access_key}; Path=/; HttpOnly; SameSite=Lax; Max-Age=604800{secure}"
            );
            if let Ok(cv) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(SET_COOKIE, cv);
            }
            resp
        }
        Err(_) => html_response(
            StatusCode::UNAUTHORIZED,
            &render_moralink_login_html("Astmora Gateway", redirect, Some("账号或密码错误")),
        ),
    }
}

const MAX_STATIC_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MIN_GZIP_BYTES: usize = 1024;
const MAX_GZIP_BYTES: usize = 8 * 1024 * 1024;

fn is_compressible_content_type(ct: &str) -> bool {
    let base = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if base == "text/event-stream" {
        return false;
    }
    base.starts_with("text/")
        || matches!(
            base.as_str(),
            "application/javascript"
                | "application/x-javascript"
                | "application/json"
                | "application/xml"
                | "application/wasm"
                | "application/manifest+json"
                | "image/svg+xml"
        )
        || base.ends_with("+json")
        || base.ends_with("+xml")
}

fn gzip_compress_bytes(raw: &[u8]) -> Option<Bytes> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::with_capacity(raw.len() / 3), flate2::Compression::fast());
    enc.write_all(raw).ok()?;
    let compressed = enc.finish().ok()?;
    if compressed.len() < raw.len() {
        Some(Bytes::from(compressed))
    } else {
        None
    }
}

fn append_vary_accept_encoding(headers: &mut http::HeaderMap) {
    let already = headers
        .get_all(http::header::VARY)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|s| s.to_ascii_lowercase().contains("accept-encoding"));
    if !already {
        headers.append(http::header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

async fn serve_static_dir(
    route: &GatewayRoute,
    req: &Request<Incoming>,
    accepts_gzip: bool,
) -> GatewayResult<Response<ProxyBody>> {
    let method = req.method();
    if method != Method::GET && method != Method::HEAD {
        let mut resp = text_response(StatusCode::METHOD_NOT_ALLOWED, "405 Method Not Allowed".into());
        resp.headers_mut().insert(
            http::header::ALLOW,
            HeaderValue::from_static("GET, HEAD"),
        );
        return Ok(resp);
    }

    let root_raw = route.upstream_host.trim();
    if root_raw.is_empty() {
        return Err(GatewayError::Upstream("静态站点目录未配置".to_owned()));
    }
    let root = tokio::fs::canonicalize(root_raw).await.map_err(|e| {
        GatewayError::Upstream(format!("静态站点目录 `{root_raw}` 不可访问: {e}"))
    })?;
    let root_meta = tokio::fs::metadata(&root).await.map_err(|e| {
        GatewayError::Upstream(format!("读取静态站点目录失败: {e}"))
    })?;
    if !root_meta.is_dir() {
        return Err(GatewayError::Upstream(format!(
            "静态站点路径 `{root_raw}` 不是目录"
        )));
    }

    let rewritten = rewrite_path_and_query(req.uri(), &route.path_prefix, route.strip_prefix);
    let raw_path = rewritten.split('?').next().unwrap_or("/");
    let decoded = percent_decode_path(raw_path);
    if decoded.contains('\0') || decoded.contains('\\') {
        return Ok(text_response(StatusCode::BAD_REQUEST, "400 Bad Request".into()));
    }

    let mut rel = std::path::PathBuf::new();
    for seg in decoded.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Ok(text_response(StatusCode::FORBIDDEN, "403 Forbidden".into()));
        }
        rel.push(seg);
    }

    let trailing_slash = decoded.ends_with('/');
    let mut candidate = if rel.as_os_str().is_empty() {
        root.join("index.html")
    } else if trailing_slash {
        root.join(&rel).join("index.html")
    } else {
        root.join(&rel)
    };

    let mut final_path = None;
    if let Ok(meta) = tokio::fs::metadata(&candidate).await {
        if meta.is_dir() {
            candidate = candidate.join("index.html");
            if tokio::fs::metadata(&candidate)
                .await
                .map(|m| m.is_file())
                .unwrap_or(false)
            {
                final_path = Some(candidate);
            }
        } else if meta.is_file() {
            final_path = Some(candidate);
        }
    } else {
        // SPA fallback: for extensionless routes (e.g. /docs/getting-started), serve root index.html
        let has_extension = rel
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.contains('.'))
            .unwrap_or(false);
        if !has_extension {
            let spa_index = root.join("index.html");
            if tokio::fs::metadata(&spa_index)
                .await
                .map(|m| m.is_file())
                .unwrap_or(false)
            {
                final_path = Some(spa_index);
            }
        }
    }

    let Some(target) = final_path else {
        return Ok(text_response(StatusCode::NOT_FOUND, "404 Not Found".into()));
    };

    let canon = match tokio::fs::canonicalize(&target).await {
        Ok(c) if c.starts_with(&root) => c,
        _ => return Ok(text_response(StatusCode::FORBIDDEN, "403 Forbidden".into())),
    };

    let meta = tokio::fs::metadata(&canon)
        .await
        .map_err(|e| GatewayError::Upstream(format!("读取静态文件元信息失败: {e}")))?;
    if !meta.is_file() {
        return Ok(text_response(StatusCode::NOT_FOUND, "404 Not Found".into()));
    }
    if meta.len() > MAX_STATIC_FILE_BYTES {
        return Err(GatewayError::Upstream("静态文件超过 64 MiB 限制".to_owned()));
    }

    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mime = guess_static_mime(&canon);
    let cache_control = static_cache_control(&canon, &root);
    let should_gzip = accepts_gzip
        && method != Method::HEAD
        && is_compressible_content_type(mime)
        && (meta.len() as usize) >= MIN_GZIP_BYTES
        && (meta.len() as usize) <= MAX_GZIP_BYTES;
    let etag = if should_gzip {
        format!("W/\"{:x}-{:x}-gz\"", meta.len(), mtime_secs)
    } else {
        format!("W/\"{:x}-{:x}\"", meta.len(), mtime_secs)
    };

    // Handle conditional If-None-Match
    if let Some(inm) = req
        .headers()
        .get(http::header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        let matched = inm
            .split(',')
            .map(str::trim)
            .any(|tag| tag == "*" || tag == etag);
        if matched {
            let mut resp = Response::new(full_body(Bytes::new()));
            *resp.status_mut() = StatusCode::NOT_MODIFIED;
            if let Ok(hv) = HeaderValue::from_str(&etag) {
                resp.headers_mut().insert(http::header::ETAG, hv);
            }
            resp.headers_mut().insert(
                http::header::CACHE_CONTROL,
                HeaderValue::from_static(cache_control),
            );
            append_vary_accept_encoding(resp.headers_mut());
            apply_static_custom_headers(resp.headers_mut(), &route.custom_headers);
            return Ok(resp);
        }
    }

    let (body_bytes, content_len, gzipped) = if method == Method::HEAD {
        (Bytes::new(), meta.len() as usize, false)
    } else {
        let raw = tokio::fs::read(&canon)
            .await
            .map_err(|e| GatewayError::Upstream(format!("读取静态文件失败: {e}")))?;
        if should_gzip
            && let Some(gz) = gzip_compress_bytes(&raw)
        {
            let len = gz.len();
            (gz, len, true)
        } else {
            let len = raw.len();
            (Bytes::from(raw), len, false)
        }
    };

    let mut resp = Response::new(full_body(body_bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(mime));
    if gzipped {
        resp.headers_mut().insert(
            http::header::CONTENT_ENCODING,
            HeaderValue::from_static("gzip"),
        );
    }
    if is_compressible_content_type(mime) {
        append_vary_accept_encoding(resp.headers_mut());
    }
    if let Ok(hv) = HeaderValue::from_str(&content_len.to_string()) {
        resp.headers_mut().insert(http::header::CONTENT_LENGTH, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(http::header::ETAG, hv);
    }
    resp.headers_mut().insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    apply_static_custom_headers(resp.headers_mut(), &route.custom_headers);
    Ok(resp)
}

fn apply_static_custom_headers(
    headers: &mut http::HeaderMap,
    custom: &std::collections::BTreeMap<String, String>,
) {
    for (k, v) in custom {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.trim().as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(hn, hv);
        }
    }
}

fn guess_static_mime(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") | Some("mjs") => "application/javascript; charset=utf-8",
        Some("json") | Some("webmanifest") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("txt") | Some("md") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        _ => "application/octet-stream",
    }
}

fn static_cache_control(file: &std::path::Path, root: &std::path::Path) -> &'static str {
    let ext = file
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("html") | Some("htm")) {
        return "no-cache";
    }
    if let Ok(rel) = file.strip_prefix(root)
        && rel
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            == Some("assets")
    {
        return "public, max-age=31536000, immutable";
    }
    "public, max-age=3600"
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn forward_to_upstream<B: GatewayBackend>(
    rt: &Arc<ProxyRuntime<B>>,
    route: &GatewayRoute,
    client_req: &mut Request<Incoming>,
    orig_host: &str,
    client_ip: &str,
    client_is_tls: bool,
    allow_gzip_compress: bool,
) -> GatewayResult<Response<ProxyBody>> {
    let (upstream_io, upstream_host_hdr): (BoxedGatewayIo, String) =
        dial_upstream(rt, route).await?;

    let is_upgrade_req = route.websocket_enabled
        && client_req
            .headers()
            .get(UPGRADE)
            .is_some();

    // Rewrite request path if strip_prefix is enabled
    let upstream_pq = rewrite_path_and_query(
        client_req.uri(),
        &route.path_prefix,
        route.strip_prefix,
    );
    let upstream_uri: Uri = upstream_pq
        .parse()
        .map_err(|e| GatewayError::Upstream(format!("无效上游 URI `{upstream_pq}`: {e}")))?;

    let (mut sender, conn) = hyper::client::conn::http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .handshake(TokioIo::new(upstream_io))
        .await
        .map_err(|e| GatewayError::Upstream(format!("上游 HTTP 握手失败: {e}")))?;

    tokio::spawn(async move {
        if let Err(e) = conn.with_upgrades().await {
            debug!("gateway upstream conn ended: {e}");
        }
    });

    // Build outgoing request
    let method = client_req.method().clone();
    let version = http::Version::HTTP_11;
    let mut out_headers = client_req.headers().clone();

    // Remove hop-by-hop headers unless upgrading WebSocket
    if !is_upgrade_req {
        strip_hop_by_hop(&mut out_headers);
    }

    let host_val = if route.preserve_host && !orig_host.is_empty() {
        orig_host.to_owned()
    } else {
        upstream_host_hdr
    };
    if let Ok(hv) = HeaderValue::from_str(&host_val) {
        out_headers.insert(HOST, hv);
    }
    if let Ok(ip_hv) = HeaderValue::from_str(client_ip) {
        out_headers.insert(HeaderName::from_static("x-real-ip"), ip_hv.clone());
        let xff = match out_headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
        {
            Some(prev) if !prev.is_empty() => format!("{prev}, {client_ip}"),
            _ => client_ip.to_owned(),
        };
        if let Ok(xff_hv) = HeaderValue::from_str(&xff) {
            out_headers.insert(HeaderName::from_static("x-forwarded-for"), xff_hv);
        }
    }
    out_headers.insert(
        HeaderName::from_static("x-forwarded-proto"),
        HeaderValue::from_static(if client_is_tls { "https" } else { "http" }),
    );
    if !orig_host.is_empty()
        && let Ok(fh) = HeaderValue::from_str(orig_host)
    {
        out_headers.insert(HeaderName::from_static("x-forwarded-host"), fh);
    }
    for (k, v) in &route.custom_headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.trim().as_bytes()),
            HeaderValue::from_str(v),
        ) {
            out_headers.insert(hn, hv);
        }
    }

    if is_upgrade_req {
        let client_upgrade = hyper::upgrade::on(&mut *client_req);
        let mut out_req = Request::builder()
            .method(method)
            .uri(upstream_uri)
            .version(version)
            .body(Full::new(Bytes::new()))
            .map_err(|e| GatewayError::Upstream(e.to_string()))?;
        *out_req.headers_mut() = out_headers;

        let mut up_resp = sender
            .send_request(out_req)
            .await
            .map_err(|e| GatewayError::Upstream(format!("上游升级请求失败: {e}")))?;

        if up_resp.status() == StatusCode::SWITCHING_PROTOCOLS {
            let mut client_resp = Response::new(full_body(Bytes::new()));
            *client_resp.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
            *client_resp.headers_mut() = up_resp.headers().clone();

            let upstream_upgrade = hyper::upgrade::on(&mut up_resp);
            tokio::spawn(async move {
                match tokio::try_join!(client_upgrade, upstream_upgrade) {
                    Ok((c_up, u_up)) => {
                        let mut c_io = TokioIo::new(c_up);
                        let mut u_io = TokioIo::new(u_up);
                        let _ = tokio::io::copy_bidirectional(&mut c_io, &mut u_io).await;
                    }
                    Err(e) => {
                        debug!("gateway websocket upgrade bridge ended: {e}");
                    }
                }
            });
            return Ok(client_resp);
        }

        let (parts, body) = up_resp.into_parts();
        return Ok(Response::from_parts(parts, body.boxed()));
    }

    // Normal streaming HTTP request (take client body cleanly)
    let placeholder_req = Request::builder()
        .method(Method::GET)
        .uri("/")
        .body(full_body(Bytes::new()))
        .unwrap();
    let _ = placeholder_req;
    let body_bytes = client_req
        .body_mut()
        .collect()
        .await
        .map_err(|e| GatewayError::Upstream(format!("读取客户端请求体失败: {e}")))?
        .to_bytes();

    let mut out_req = Request::builder()
        .method(method)
        .uri(upstream_uri)
        .version(version)
        .body(Full::new(body_bytes))
        .map_err(|e| GatewayError::Upstream(e.to_string()))?;
    *out_req.headers_mut() = out_headers;

    let up_resp = sender
        .send_request(out_req)
        .await
        .map_err(|e| GatewayError::Upstream(format!("上游请求失败: {e}")))?;

    let (mut parts, body) = up_resp.into_parts();
    strip_hop_by_hop(&mut parts.headers);

    // Opportunistically gzip-compress finite, uncompressed compressible responses (e.g. JS/CSS/HTML/JSON)
    // to dramatically accelerate cross-border WAN loads without buffering SSE or large streams.
    let should_compress_upstream = allow_gzip_compress
        && parts.status == StatusCode::OK
        && !parts.headers.contains_key(http::header::CONTENT_ENCODING)
        && parts
            .headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(is_compressible_content_type)
            .unwrap_or(false)
        && parts
            .headers
            .get(http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
            .map(|len| (MIN_GZIP_BYTES..=MAX_GZIP_BYTES).contains(&len))
            .unwrap_or(false);

    if should_compress_upstream {
        let raw = body
            .collect()
            .await
            .map_err(|e| GatewayError::Upstream(format!("读取上游响应体失败: {e}")))?
            .to_bytes();
        if let Some(gz) = gzip_compress_bytes(&raw) {
            let gz_len = gz.len();
            parts.headers.insert(
                http::header::CONTENT_ENCODING,
                HeaderValue::from_static("gzip"),
            );
            if let Ok(hv) = HeaderValue::from_str(&gz_len.to_string()) {
                parts.headers.insert(http::header::CONTENT_LENGTH, hv);
            }
            parts.headers.remove(http::header::ETAG);
            append_vary_accept_encoding(&mut parts.headers);
            return Ok(Response::from_parts(parts, full_body(gz)));
        }
        return Ok(Response::from_parts(parts, full_body(raw)));
    }

    Ok(Response::from_parts(parts, body.boxed()))
}

async fn dial_upstream<B: GatewayBackend>(
    rt: &Arc<ProxyRuntime<B>>,
    route: &GatewayRoute,
) -> GatewayResult<(BoxedGatewayIo, String)> {
    match route.upstream_kind.as_str() {
        "self_console" => {
            // If this node is a Standby server in an HA cluster, forward Control Console traffic
            // straight to the Active leader so every edge IP serves a live Console without 503.
            if let Some(active_url) = rt.backend.active_peer_http_url()
                && let Some((scheme, host, port)) = parse_http_host_port(&active_url)
            {
                let tcp = TcpStream::connect((host.as_str(), port))
                    .await
                    .map_err(|e| {
                        GatewayError::Upstream(format!(
                            "Standby 转发 Active 控制台 ({host}:{port}) 失败: {e}"
                        ))
                    })?;
                let _ = tcp.set_nodelay(true);
                let host_hdr = format_host_port(&host, port, &scheme);
                if scheme == "https" {
                    let tls_cfg = build_upstream_tls_client_config(true)?;
                    let connector = TlsConnector::from(tls_cfg);
                    let sni = ServerName::try_from(host.clone())
                        .map_err(|e| GatewayError::Tls(format!("无效 Active SNI `{host}`: {e}")))?;
                    let tls_io = connector.connect(sni, tcp).await.map_err(|e| {
                        GatewayError::Upstream(format!("Active 控制台 TLS 握手失败: {e}"))
                    })?;
                    return Ok((Box::pin(tls_io), host_hdr));
                }
                return Ok((Box::pin(tcp), host_hdr));
            }
            let addr = rt
                .control_http_addr
                .read()
                .ok()
                .and_then(|g| *g)
                .ok_or_else(|| GatewayError::Upstream("控制面监听地址未就绪".to_owned()))?;
            let connect_addr = SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), addr.port());
            let tcp = TcpStream::connect(connect_addr)
                .await
                .map_err(|e| GatewayError::Upstream(format!("连接本地控制面失败: {e}")))?;
            let _ = tcp.set_nodelay(true);
            Ok((Box::pin(tcp), format!("127.0.0.1:{}", addr.port())))
        }
        "peerlink" => {
            let node_id = route
                .upstream_node_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    GatewayError::Upstream("PeerLink 上游缺少目标节点 ID".to_owned())
                })?;
            let host = if route.upstream_host.trim().is_empty() {
                "127.0.0.1"
            } else {
                route.upstream_host.trim()
            };
            let port = route.upstream_port;
            let raw_io = rt
                .backend
                .dial_peerlink_tcp(&route.owner_id, node_id, host, port)
                .await?;
            let host_hdr = format_host_port(host, port, &route.upstream_scheme);
            if route.upstream_scheme.eq_ignore_ascii_case("https") {
                let tls_cfg = build_upstream_tls_client_config(route.upstream_tls_insecure)?;
                let connector = TlsConnector::from(tls_cfg);
                let sni = ServerName::try_from(host.to_owned())
                    .map_err(|e| GatewayError::Tls(format!("无效上游 SNI `{host}`: {e}")))?;
                let tls_io = connector
                    .connect(sni, raw_io)
                    .await
                    .map_err(|e| GatewayError::Upstream(format!("PeerLink 上游 TLS 握手失败: {e}")))?;
                Ok((Box::pin(tls_io), host_hdr))
            } else {
                Ok((raw_io, host_hdr))
            }
        }
        _ => {
            let host = route.upstream_host.trim();
            if host.is_empty() || route.upstream_port == 0 {
                return Err(GatewayError::Upstream(
                    "上游主机地址或端口配置无效".to_owned(),
                ));
            }
            let tcp = TcpStream::connect((host, route.upstream_port))
                .await
                .map_err(|e| {
                    GatewayError::Upstream(format!(
                        "连接上游 {host}:{} 失败: {e}",
                        route.upstream_port
                    ))
                })?;
            let _ = tcp.set_nodelay(true);
            let host_hdr = format_host_port(host, route.upstream_port, &route.upstream_scheme);
            if route.upstream_scheme.eq_ignore_ascii_case("https") {
                let tls_cfg = build_upstream_tls_client_config(route.upstream_tls_insecure)?;
                let connector = TlsConnector::from(tls_cfg);
                let sni = ServerName::try_from(host.to_owned())
                    .map_err(|e| GatewayError::Tls(format!("无效上游 SNI `{host}`: {e}")))?;
                let tls_io = connector
                    .connect(sni, tcp)
                    .await
                    .map_err(|e| GatewayError::Upstream(format!("上游 HTTPS 握手失败: {e}")))?;
                Ok((Box::pin(tls_io), host_hdr))
            } else {
                Ok((Box::pin(tcp), host_hdr))
            }
        }
    }
}

fn parse_http_host_port(url: &str) -> Option<(String, String, u16)> {
    let trimmed = url.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https".to_owned(), r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http".to_owned(), r)
    } else {
        return None;
    };
    let authority = rest.split('/').next()?;
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (h, after) = inner.split_once(']')?;
        let p = after
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(default_port);
        (h.to_owned(), p)
    } else if let Some((h, p_str)) = authority.rsplit_once(':')
        && let Ok(p) = p_str.parse::<u16>()
        && p > 0
    {
        (h.to_owned(), p)
    } else {
        (authority.to_owned(), default_port)
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host, port))
}

fn format_host_port(host: &str, port: u16, scheme: &str) -> String {
    let default_port = if scheme.eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    if port == default_port {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    }
}

fn rewrite_path_and_query(uri: &Uri, path_prefix: &str, strip_prefix: bool) -> String {
    let orig_path = uri.path();
    let new_path = if strip_prefix {
        let pfx = normalize_path_prefix(path_prefix);
        if pfx != "/" {
            let rest = orig_path.strip_prefix(&pfx).unwrap_or(orig_path);
            if rest.is_empty() {
                "/".to_owned()
            } else if rest.starts_with('/') {
                rest.to_owned()
            } else {
                format!("/{rest}")
            }
        } else {
            orig_path.to_owned()
        }
    } else {
        orig_path.to_owned()
    };
    match uri.query() {
        Some(q) => format!("{new_path}?{q}"),
        None => new_path,
    }
}

fn strip_hop_by_hop(headers: &mut http::HeaderMap) {
    let extra: Vec<String> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    for name in [
        "connection",
        "keep-alive",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailers",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
    for name in extra {
        if let Ok(hn) = HeaderName::from_bytes(name.as_bytes()) {
            headers.remove(hn);
        }
    }
}

fn extract_cookie(headers: &http::HeaderMap, name: &str) -> Option<String> {
    for hv in headers.get_all(COOKIE) {
        if let Ok(raw) = hv.to_str() {
            for pair in raw.split(';') {
                if let Some((k, v)) = pair.trim().split_once('=')
                    && k.trim() == name
                    && !v.trim().is_empty()
                {
                    return Some(v.trim().to_owned());
                }
            }
        }
    }
    None
}

fn parse_url_encoded(raw: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in raw.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
                    && let Ok(val) = u8::from_str_radix(hex_str, 16)
                {
                    out.push(val);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn full_body(bytes: Bytes) -> ProxyBody {
    Full::new(bytes).map_err(|never| match never {}).boxed()
}

fn text_response(status: StatusCode, body: String) -> Response<ProxyBody> {
    let mut resp = Response::new(full_body(Bytes::from(body)));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp
}

fn html_response(status: StatusCode, body: &str) -> Response<ProxyBody> {
    let mut resp = Response::new(full_body(Bytes::from(body.to_owned())));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_moralink_login_html(route_name: &str, redirect: &str, err: Option<&str>) -> String {
    let err_block = match err {
        Some(e) => format!(
            "<div style='background:#fef2f2;color:#b91c1c;border:1px solid #fecaca;padding:10px 12px;border-radius:8px;margin-bottom:14px;font-size:13px'>{}</div>",
            escape_html(e)
        ),
        None => String::new(),
    };
    format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>MoraLink 网关认证</title></head>
<body style="margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0f172a;color:#e2e8f0;font-family:system-ui,-apple-system,sans-serif">
<form method="POST" action="/__astmora_gw__/login" style="width:100%;max-width:360px;background:#1e293b;border:1px solid #334155;border-radius:14px;padding:28px;box-shadow:0 20px 45px rgba(0,0,0,.35)">
<div style="font-size:12px;color:#38bdf8;font-weight:600;letter-spacing:.05em;margin-bottom:6px">ASTMORA LINK GATEWAY</div>
<h1 style="margin:0 0 6px;font-size:20px;font-weight:600">{}</h1>
<p style="margin:0 0 20px;font-size:13px;color:#94a3b8">此服务受 MoraLink 零信任门禁保护，请使用个人账号登录。</p>
{}
<input type="hidden" name="redirect" value="{}">
<label style="display:block;font-size:12px;color:#cbd5e1;margin-bottom:6px">用户名</label>
<input name="username" required autofocus style="width:100%;box-sizing:border-box;padding:10px 12px;border-radius:8px;border:1px solid #475569;background:#0f172a;color:#f8fafc;margin-bottom:14px;font-size:14px">
<label style="display:block;font-size:12px;color:#cbd5e1;margin-bottom:6px">密码</label>
<input type="password" name="password" required style="width:100%;box-sizing:border-box;padding:10px 12px;border-radius:8px;border:1px solid #475569;background:#0f172a;color:#f8fafc;margin-bottom:18px;font-size:14px">
<button type="submit" style="width:100%;padding:11px;border:none;border-radius:8px;background:#3b82f6;color:#fff;font-size:14px;font-weight:600;cursor:pointer">登录并继续访问</button>
</form></body></html>"#,
        escape_html(route_name),
        err_block,
        escape_html(redirect)
    )
}

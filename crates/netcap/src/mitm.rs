use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use bytes::Bytes;
use chrono::Utc;
use http::{Request, Response, StatusCode, Uri, header};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{
    body::{Body, Frame, Incoming},
    client::conn::http1 as client_http1,
    server::conn::http1 as server_http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use rustls::RootCertStore;
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf},
    net::TcpStream,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tracing::{debug, trace};

use crate::{
    ca::CaAuthority,
    models::{
        CaptureKind, CaptureSource, CapturedEntry, CapturedHeader, NetcapConfig, WsFrameRecord,
    },
    sni::parse_client_hello_sni,
    store::{CaptureStore, decode_body_preview},
};

pub trait AsyncIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncIo for T {}
pub type BoxCaptureStream = Pin<Box<dyn AsyncIo>>;

pub type UpstreamConnectFuture =
    Pin<Box<dyn Future<Output = Result<(BoxCaptureStream, String), String>> + Send>>;

pub trait UpstreamConnector: Send + Sync {
    fn connect(&self, host: String, port: u16) -> UpstreamConnectFuture;
}

/// Direct TCP upstream connector used by the standalone capture proxy listener.
#[derive(Default)]
pub struct DirectUpstreamConnector;

impl UpstreamConnector for DirectUpstreamConnector {
    fn connect(&self, host: String, port: u16) -> UpstreamConnectFuture {
        Box::pin(async move {
            let clean_host = host
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_string();
            let stream = tokio::time::timeout(
                Duration::from_secs(12),
                TcpStream::connect((clean_host.as_str(), port)),
            )
            .await
            .map_err(|_| format!("connect timeout to {host}:{port}"))?
            .map_err(|e| format!("connect {host}:{port} failed: {e}"))?;
            let _ = stream.set_nodelay(true);
            Ok((Box::pin(stream) as BoxCaptureStream, "direct".to_string()))
        })
    }
}

pub type ProxyBody = BoxBody<Bytes, hyper::Error>;

pub struct NetcapEngine {
    pub ca: Arc<CaAuthority>,
    pub store: Arc<CaptureStore>,
    pub config: Arc<RwLock<NetcapConfig>>,
    insecure_tls_connector: TlsConnector,
    strict_tls_connector: TlsConnector,
}

impl NetcapEngine {
    pub fn new(
        ca: Arc<CaAuthority>,
        store: Arc<CaptureStore>,
        config: Arc<RwLock<NetcapConfig>>,
    ) -> Self {
        let strict_tls_connector = build_upstream_tls_connector(false);
        let insecure_tls_connector = build_upstream_tls_connector(true);
        Self {
            ca,
            store,
            config,
            insecure_tls_connector,
            strict_tls_connector,
        }
    }

    fn tls_connector(&self, insecure: bool) -> TlsConnector {
        if insecure {
            self.insecure_tls_connector.clone()
        } else {
            self.strict_tls_connector.clone()
        }
    }
}

pub fn is_ca_portal_host(host: &str) -> bool {
    let lower = host.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "moralink.ca" | "ca.moralink")
}

/// Dispatches an incoming proxy TCP connection (SOCKS5, HTTP `CONNECT`, or plain HTTP)
/// through the capture / MITM pipeline using the supplied `UpstreamConnector`.
pub async fn handle_proxy_connection(
    tcp: TcpStream,
    peer_addr: SocketAddr,
    source: CaptureSource,
    engine: Arc<NetcapEngine>,
    connector: Arc<dyn UpstreamConnector>,
) -> std::io::Result<()> {
    let _ = tcp.set_nodelay(true);
    let mut head = [0u8; 16];
    let n = tcp.peek(&mut head).await?;
    if n == 0 {
        return Ok(());
    }
    if head[0] == 0x05 {
        return handle_socks5(tcp, peer_addr, source, engine, connector).await;
    }
    if head[..n.min(8)].eq_ignore_ascii_case(b"CONNECT ") {
        return handle_http_connect(tcp, peer_addr, source, engine, connector).await;
    }
    handle_plain_http_proxy(tcp, peer_addr, source, engine, connector).await
}

const HTTP_PROXY_MAX_HEADER_BYTES: usize = 64 * 1024;
const HTTP_PROXY_MAX_HEADER_LINES: usize = 128;
const HTTP_PROXY_HEADER_TIMEOUT: Duration = Duration::from_secs(15);

async fn handle_http_connect(
    tcp: TcpStream,
    peer_addr: SocketAddr,
    source: CaptureSource,
    engine: Arc<NetcapEngine>,
    connector: Arc<dyn UpstreamConnector>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(tcp);
    let mut budget = HTTP_PROXY_MAX_HEADER_BYTES;
    let mut request_line = String::new();
    let mut header_count = 0usize;

    let read_ok = tokio::time::timeout(HTTP_PROXY_HEADER_TIMEOUT, async {
        let Some(first) = read_bounded_line(&mut reader, &mut budget).await? else {
            return Ok::<bool, std::io::Error>(false);
        };
        request_line = first;
        loop {
            let Some(line) = read_bounded_line(&mut reader, &mut budget).await? else {
                break;
            };
            if line == "\r\n" || line == "\n" {
                break;
            }
            header_count += 1;
            if header_count > HTTP_PROXY_MAX_HEADER_LINES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "header limit exceeded",
                ));
            }
        }
        Ok(true)
    })
    .await;

    let leftover = reader.buffer().to_vec();
    let mut client = reader.into_inner();
    match read_ok {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return Ok(()),
        _ => {
            let _ = client
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                .await;
            return Ok(());
        }
    }

    let target_uri = request_line.split_whitespace().nth(1).unwrap_or("");
    let Some((host, port)) = parse_authority(target_uri, 443) else {
        let _ = client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            .await;
        return Ok(());
    };

    let (upstream, route_via) = match connector.connect(host.clone(), port).await {
        Ok(ok) => ok,
        Err(err) => {
            let status = if err.starts_with("denied:") {
                "403 Forbidden"
            } else {
                "502 Bad Gateway"
            };
            let resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
            let _ = client.write_all(resp.as_bytes()).await;
            return Ok(());
        }
    };

    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;

    let client_stream = PrefixedStream::new(leftover, client);
    handle_established_tunnel(
        client_stream,
        upstream,
        peer_addr,
        source,
        route_via,
        host,
        port,
        Duration::from_millis(500),
        engine,
    )
    .await
}

async fn handle_socks5(
    mut tcp: TcpStream,
    peer_addr: SocketAddr,
    source: CaptureSource,
    engine: Arc<NetcapEngine>,
    connector: Arc<dyn UpstreamConnector>,
) -> std::io::Result<()> {
    let mut hdr = [0u8; 2];
    tcp.read_exact(&mut hdr).await?;
    if hdr[0] != 0x05 {
        return Ok(());
    }
    let mut methods = vec![0u8; hdr[1] as usize];
    tcp.read_exact(&mut methods).await?;
    if !methods.contains(&0x00) {
        let _ = tcp.write_all(&[0x05, 0xFF]).await;
        return Ok(());
    }
    tcp.write_all(&[0x05, 0x00]).await?;

    let mut req = [0u8; 4];
    tcp.read_exact(&mut req).await?;
    if req[0] != 0x05 || req[1] != 0x01 {
        let _ = tcp
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Ok(());
    }
    let host = match req[3] {
        0x01 => {
            let mut octets = [0u8; 4];
            tcp.read_exact(&mut octets).await?;
            std::net::Ipv4Addr::from(octets).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            tcp.read_exact(&mut len).await?;
            let mut domain = vec![0u8; len[0] as usize];
            tcp.read_exact(&mut domain).await?;
            String::from_utf8_lossy(&domain).to_string()
        }
        0x04 => {
            let mut octets = [0u8; 16];
            tcp.read_exact(&mut octets).await?;
            std::net::Ipv6Addr::from(octets).to_string()
        }
        _ => {
            let _ = tcp
                .write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            return Ok(());
        }
    };
    let mut port_buf = [0u8; 2];
    tcp.read_exact(&mut port_buf).await?;
    let port = u16::from_be_bytes(port_buf);

    let (upstream, route_via) = match connector.connect(host.clone(), port).await {
        Ok(ok) => ok,
        Err(err) => {
            let code = if err.starts_with("denied:") {
                0x02
            } else if err.starts_with("unreachable:") {
                0x04
            } else {
                0x05
            };
            let _ = tcp
                .write_all(&[0x05, code, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
            return Ok(());
        }
    };

    tcp.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await?;

    let client_stream = PrefixedStream::new(Vec::new(), tcp);
    handle_established_tunnel(
        client_stream,
        upstream,
        peer_addr,
        source,
        route_via,
        host,
        port,
        Duration::from_millis(160),
        engine,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn handle_established_tunnel<C>(
    mut client: PrefixedStream<C>,
    mut upstream: BoxCaptureStream,
    peer_addr: SocketAddr,
    source: CaptureSource,
    route_via: String,
    host: String,
    port: u16,
    initial_peek_timeout: Duration,
    engine: Arc<NetcapEngine>,
) -> std::io::Result<()>
where
    C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut initial = vec![0u8; 4096];
    let n = match tokio::time::timeout(initial_peek_timeout, client.read(&mut initial)).await {
        Ok(Ok(n)) => n,
        Ok(Err(e)) => return Err(e),
        Err(_) => 0,
    };
    initial.truncate(n);

    if n == 0 {
        // Server-first protocol (e.g. SSH / MySQL / Redis) or idle open.
        return tunnel_and_record(
            client,
            upstream,
            peer_addr,
            source,
            route_via,
            host,
            port,
            CaptureKind::TcpTunnel,
            None,
            engine,
        )
        .await;
    }

    // TLS ClientHello (0x16 0x03 ...)
    if initial.len() >= 5 && initial[0] == 0x16 && initial[1] == 0x03 {
        let sni = parse_client_hello_sni(&initial);
        let eff_host = sni.clone().unwrap_or_else(|| host.clone());
        let cfg = engine.config.read().unwrap().clone();
        if cfg.enabled && cfg.mitm_enabled && cfg.matches_mitm_host(&eff_host) {
            let prefixed_client = PrefixedStream::new(initial, client);
            return run_tls_mitm_session(
                prefixed_client,
                upstream,
                peer_addr,
                source,
                route_via,
                eff_host,
                port,
                sni,
                cfg,
                engine,
            )
            .await;
        }
        let prefixed_client = PrefixedStream::new(initial, client);
        return tunnel_and_record(
            prefixed_client,
            upstream,
            peer_addr,
            source,
            route_via,
            eff_host,
            port,
            CaptureKind::TlsTunnel,
            sni,
            engine,
        )
        .await;
    }

    // Plain HTTP carried inside SOCKS5 or HTTP CONNECT (e.g. `curl -x socks5h://... http://...`)
    if looks_like_http_request(&initial) {
        let prefixed_client = PrefixedStream::new(initial, client);
        let slot = Arc::new(tokio::sync::Mutex::new(Some(
            handshake_plain_upstream(upstream).await?,
        )));
        let cfg = engine.config.read().unwrap().clone();
        let conn = server_http1::Builder::new()
            .preserve_header_case(true)
            .title_case_headers(true)
            .serve_connection(
                TokioIo::new(prefixed_client),
                service_fn(move |req| {
                    let eng = engine.clone();
                    let slot = slot.clone();
                    let host = host.clone();
                    let route_via = route_via.clone();
                    let cfg = cfg.clone();
                    async move {
                        proxy_single_mitm_http_request(
                            req,
                            false,
                            None,
                            host,
                            port,
                            peer_addr,
                            source,
                            route_via,
                            cfg,
                            eng,
                            UpstreamMode::FixedSlot(slot),
                        )
                        .await
                    }
                }),
            )
            .with_upgrades();
        if let Err(e) = conn.await {
            debug!("captured plain HTTP tunnel connection ended: {e}");
        }
        return Ok(());
    }

    let prefixed_client = PrefixedStream::new(initial, client);
    let _ = &mut upstream;
    tunnel_and_record(
        prefixed_client,
        upstream,
        peer_addr,
        source,
        route_via,
        host,
        port,
        CaptureKind::TcpTunnel,
        None,
        engine,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn tunnel_and_record<C>(
    mut client: C,
    mut upstream: BoxCaptureStream,
    peer_addr: SocketAddr,
    source: CaptureSource,
    route_via: String,
    host: String,
    port: u16,
    kind: CaptureKind,
    sni: Option<String>,
    engine: Arc<NetcapEngine>,
) -> std::io::Result<()>
where
    C: AsyncRead + AsyncWrite + Unpin + Send,
{
    let enabled = engine.config.read().unwrap().enabled;
    let started_at_ms = Utc::now().timestamp_millis();
    let t0 = Instant::now();
    let entry_id = if enabled {
        let scheme = if kind == CaptureKind::TlsTunnel {
            "tls"
        } else {
            "tcp"
        };
        let entry = CapturedEntry {
            id: engine.store.alloc_id(),
            kind,
            source,
            route_via: route_via.clone(),
            client_addr: peer_addr.to_string(),
            started_at_ms,
            duration_ms: 0,
            scheme: scheme.to_string(),
            method: if kind == CaptureKind::TlsTunnel {
                "TLS".to_string()
            } else {
                "TCP".to_string()
            },
            host: host.clone(),
            port,
            path: String::new(),
            url: format!("{scheme}://{host}:{port}"),
            http_version: "-".to_string(),
            sni,
            status: None,
            status_text: None,
            request_headers: Vec::new(),
            request_body_size: 0,
            request_body_truncated: false,
            request_body_text: None,
            request_body_b64: None,
            request_content_type: None,
            response_headers: Vec::new(),
            response_body_size: 0,
            response_body_truncated: false,
            response_body_text: None,
            response_body_b64: None,
            response_content_type: None,
            tx_bytes: 0,
            rx_bytes: 0,
            error: None,
            ws_frames: Vec::new(),
            ws_open: false,
        };
        Some(engine.store.insert(entry))
    } else {
        None
    };

    let res = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    if let Some(id) = entry_id {
        let dur = t0.elapsed().as_millis() as u64;
        match res {
            Ok((tx, rx)) => {
                engine.store.update(id, |e| {
                    e.tx_bytes = tx;
                    e.rx_bytes = rx;
                    e.duration_ms = dur;
                });
            }
            Err(ref err) => {
                let msg = err.to_string();
                engine.store.update(id, |e| {
                    e.duration_ms = dur;
                    e.error = Some(msg);
                });
            }
        }
    }
    res.map(|_| ())
}

#[allow(clippy::too_many_arguments)]
async fn run_tls_mitm_session<C>(
    client: PrefixedStream<C>,
    upstream: BoxCaptureStream,
    peer_addr: SocketAddr,
    source: CaptureSource,
    route_via: String,
    host: String,
    port: u16,
    sni: Option<String>,
    cfg: NetcapConfig,
    engine: Arc<NetcapEngine>,
) -> std::io::Result<()>
where
    C: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let started_at_ms = Utc::now().timestamp_millis();
    let t0 = Instant::now();

    let server_tls_cfg = match engine.ca.issue_server_config_for_host(&host) {
        Ok(c) => c,
        Err(e) => {
            record_tls_failure(
                &engine,
                peer_addr,
                source,
                &route_via,
                &host,
                port,
                sni.clone(),
                started_at_ms,
                t0.elapsed().as_millis() as u64,
                format!("issue leaf cert failed: {e}"),
            );
            return Err(std::io::Error::other(e.to_string()));
        }
    };

    let server_name = match parse_server_name(&host) {
        Ok(sn) => sn,
        Err(e) => {
            record_tls_failure(
                &engine,
                peer_addr,
                source,
                &route_via,
                &host,
                port,
                sni.clone(),
                started_at_ms,
                t0.elapsed().as_millis() as u64,
                e.clone(),
            );
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, e));
        }
    };

    let acceptor = TlsAcceptor::from(server_tls_cfg);
    let connector = engine.tls_connector(cfg.insecure_upstream);

    let (client_res, upstream_res) =
        tokio::join!(acceptor.accept(client), connector.connect(server_name, upstream));

    let client_tls = match client_res {
        Ok(s) => s,
        Err(e) => {
            record_tls_failure(
                &engine,
                peer_addr,
                source,
                &route_via,
                &host,
                port,
                sni.clone(),
                started_at_ms,
                t0.elapsed().as_millis() as u64,
                format!("client TLS handshake failed (untrusted CA or SSL pinning): {e}"),
            );
            return Err(e);
        }
    };

    let upstream_tls = match upstream_res {
        Ok(s) => s,
        Err(e) => {
            record_tls_failure(
                &engine,
                peer_addr,
                source,
                &route_via,
                &host,
                port,
                sni.clone(),
                started_at_ms,
                t0.elapsed().as_millis() as u64,
                format!("upstream TLS handshake failed: {e}"),
            );
            return Err(e);
        }
    };

    let sender = handshake_plain_upstream(Box::pin(upstream_tls)).await?;
    let slot = Arc::new(tokio::sync::Mutex::new(Some(sender)));

    let conn = server_http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .serve_connection(
            TokioIo::new(client_tls),
            service_fn(move |req| {
                let eng = engine.clone();
                let slot = slot.clone();
                let host = host.clone();
                let route_via = route_via.clone();
                let sni = sni.clone();
                let cfg = cfg.clone();
                async move {
                    proxy_single_mitm_http_request(
                        req,
                        true,
                        sni,
                        host,
                        port,
                        peer_addr,
                        source,
                        route_via,
                        cfg,
                        eng,
                        UpstreamMode::FixedSlot(slot),
                    )
                    .await
                }
            }),
        )
        .with_upgrades();

    if let Err(e) = conn.await {
        debug!("MITM HTTPS connection ended: {e}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_tls_failure(
    engine: &NetcapEngine,
    peer_addr: SocketAddr,
    source: CaptureSource,
    route_via: &str,
    host: &str,
    port: u16,
    sni: Option<String>,
    started_at_ms: i64,
    duration_ms: u64,
    error: String,
) {
    engine.store.insert(CapturedEntry {
        id: engine.store.alloc_id(),
        kind: CaptureKind::Https,
        source,
        route_via: route_via.to_string(),
        client_addr: peer_addr.to_string(),
        started_at_ms,
        duration_ms,
        scheme: "https".to_string(),
        method: "TLS".to_string(),
        host: host.to_string(),
        port,
        path: String::new(),
        url: format!("https://{host}:{port}"),
        http_version: "TLS".to_string(),
        sni,
        status: None,
        status_text: None,
        request_headers: Vec::new(),
        request_body_size: 0,
        request_body_truncated: false,
        request_body_text: None,
        request_body_b64: None,
        request_content_type: None,
        response_headers: Vec::new(),
        response_body_size: 0,
        response_body_truncated: false,
        response_body_text: None,
        response_body_b64: None,
        response_content_type: None,
        tx_bytes: 0,
        rx_bytes: 0,
        error: Some(error),
        ws_frames: Vec::new(),
        ws_open: false,
    });
}

async fn handle_plain_http_proxy(
    tcp: TcpStream,
    peer_addr: SocketAddr,
    source: CaptureSource,
    engine: Arc<NetcapEngine>,
    connector: Arc<dyn UpstreamConnector>,
) -> std::io::Result<()> {
    let slot: PlainSlot = Arc::new(tokio::sync::Mutex::new(None));
    let conn = server_http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .serve_connection(
            TokioIo::new(tcp),
            service_fn(move |req| {
                let eng = engine.clone();
                let connector = connector.clone();
                let slot = slot.clone();
                async move {
                    let cfg = eng.config.read().unwrap().clone();
                    let (host, port) = resolve_http_request_target(&req);
                    proxy_single_mitm_http_request(
                        req,
                        false,
                        None,
                        host,
                        port,
                        peer_addr,
                        source,
                        "direct".to_string(),
                        cfg,
                        eng,
                        UpstreamMode::ConnectorSlot { connector, slot },
                    )
                    .await
                }
            }),
        )
        .with_upgrades();

    if let Err(e) = conn.await {
        debug!("plain HTTP capture proxy connection ended: {e}");
    }
    Ok(())
}

type PlainSlot =
    Arc<tokio::sync::Mutex<Option<(String, u16, String, client_http1::SendRequest<ProxyBody>)>>>;

#[derive(Clone)]
enum UpstreamMode {
    FixedSlot(Arc<tokio::sync::Mutex<Option<client_http1::SendRequest<ProxyBody>>>>),
    ConnectorSlot {
        connector: Arc<dyn UpstreamConnector>,
        slot: PlainSlot,
    },
}

#[allow(clippy::too_many_arguments)]
async fn proxy_single_mitm_http_request(
    mut req: Request<Incoming>,
    is_https: bool,
    sni: Option<String>,
    default_host: String,
    default_port: u16,
    peer_addr: SocketAddr,
    source: CaptureSource,
    route_via_init: String,
    cfg: NetcapConfig,
    engine: Arc<NetcapEngine>,
    upstream_mode: UpstreamMode,
) -> Result<Response<ProxyBody>, hyper::Error> {
    let (host, port) = {
        let (h, p) = resolve_http_request_target(&req);
        if h.is_empty() {
            (default_host, default_port)
        } else {
            (h, if p == 80 && is_https { default_port } else { p })
        }
    };

    if is_ca_portal_host(&host) {
        return Ok(serve_ca_portal_response(req.uri().path(), &engine.ca));
    }

    let scheme = if is_https { "https" } else { "http" };
    let method_str = req.method().to_string();
    let origin_path = req
        .uri()
        .path_and_query()
        .map(|pq| pq.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let authority_display = if (is_https && port == 443) || (!is_https && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    let full_url = format!("{scheme}://{authority_display}{origin_path}");
    let http_version = format!("{:?}", req.version());

    let req_headers: Vec<CapturedHeader> = req
        .headers()
        .iter()
        .map(|(k, v)| CapturedHeader {
            name: k.to_string(),
            value: v.to_str().unwrap_or("<binary>").to_string(),
        })
        .collect();

    let is_ws_upgrade_req = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));

    let started_at_ms = Utc::now().timestamp_millis();
    let t0 = Instant::now();
    let capture_enabled = cfg.enabled;
    let entry_id = if capture_enabled {
        Some(engine.store.insert(CapturedEntry {
            id: engine.store.alloc_id(),
            kind: if is_https {
                CaptureKind::Https
            } else {
                CaptureKind::Http
            },
            source,
            route_via: route_via_init.clone(),
            client_addr: peer_addr.to_string(),
            started_at_ms,
            duration_ms: 0,
            scheme: scheme.to_string(),
            method: method_str.clone(),
            host: host.clone(),
            port,
            path: origin_path.clone(),
            url: full_url.clone(),
            http_version,
            sni,
            status: None,
            status_text: None,
            request_headers: req_headers.clone(),
            request_body_size: 0,
            request_body_truncated: false,
            request_body_text: None,
            request_body_b64: None,
            request_content_type: None,
            response_headers: Vec::new(),
            response_body_size: 0,
            response_body_truncated: false,
            response_body_text: None,
            response_body_b64: None,
            response_content_type: None,
            tx_bytes: 0,
            rx_bytes: 0,
            error: None,
            ws_frames: Vec::new(),
            ws_open: false,
        }))
    } else {
        None
    };

    let client_upgrade = if is_ws_upgrade_req {
        Some(hyper::upgrade::on(&mut req))
    } else {
        None
    };

    // Rewrite URI to origin-form and remove hop-by-hop Proxy-* headers.
    let (mut parts, incoming_req_body) = req.into_parts();
    parts.uri = origin_path
        .parse::<Uri>()
        .unwrap_or_else(|_| Uri::from_static("/"));
    parts.headers.remove("proxy-connection");
    parts.headers.remove("proxy-authorization");
    if !parts.headers.contains_key(header::HOST)
        && let Ok(hv) = header::HeaderValue::from_str(&authority_display)
    {
        parts.headers.insert(header::HOST, hv);
    }

    let req_body: ProxyBody = if let Some(eid) = entry_id {
        BoxBody::new(TeeBody::new(
            incoming_req_body,
            TeeFinishContext {
                store: engine.store.clone(),
                entry_id: eid,
                is_request: true,
                headers: req_headers,
                max_bytes: cfg.max_body_bytes,
                t0,
            },
        ))
    } else {
        BoxBody::new(incoming_req_body)
    };
    let out_req = Request::from_parts(parts, req_body);

    let send_res = match upstream_mode {
        UpstreamMode::FixedSlot(slot) => {
            let mut guard = slot.lock().await;
            let Some(mut sender) = guard.take() else {
                drop(guard);
                if let Some(eid) = entry_id {
                    engine.store.update(eid, |e| {
                        e.duration_ms = t0.elapsed().as_millis() as u64;
                        e.error = Some("upstream HTTP connection already closed".into());
                    });
                }
                return Ok(simple_error_response(
                    StatusCode::BAD_GATEWAY,
                    "Upstream connection closed",
                ));
            };
            if let Err(e) = sender.ready().await {
                if let Some(eid) = entry_id {
                    engine.store.update(eid, |en| {
                        en.duration_ms = t0.elapsed().as_millis() as u64;
                        en.error = Some(format!("upstream not ready: {e}"));
                    });
                }
                return Ok(simple_error_response(
                    StatusCode::BAD_GATEWAY,
                    &format!("Upstream error: {e}"),
                ));
            }
            let res = sender.send_request(out_req).await;
            if res.is_ok() && !is_ws_upgrade_req {
                *guard = Some(sender);
            }
            res.map(|r| (r, route_via_init))
                .map_err(|e| format!("upstream request failed: {e}"))
        }
        UpstreamMode::ConnectorSlot { connector, slot } => {
            let mut guard = slot.lock().await;
            let cached = guard.take();
            let mut ready_sender: Option<(String, client_http1::SendRequest<ProxyBody>)> = None;
            if let Some((ch, cp, crv, mut csender)) = cached
                && ch.eq_ignore_ascii_case(&host)
                && cp == port
                && csender.ready().await.is_ok()
            {
                ready_sender = Some((crv, csender));
            }
            let connected = match ready_sender {
                Some(pair) => Ok(pair),
                None => match connector.connect(host.clone(), port).await {
                    Ok((stream, rv)) => match handshake_plain_upstream(stream).await {
                        Ok(mut sender) => match sender.ready().await {
                            Ok(()) => Ok((rv, sender)),
                            Err(e) => Err(format!("upstream not ready: {e}")),
                        },
                        Err(e) => Err(format!("upstream HTTP handshake failed: {e}")),
                    },
                    Err(e) => Err(e),
                },
            };
            match connected {
                Ok((rv, mut sender)) => {
                    if let Some(eid) = entry_id {
                        let rv_c = rv.clone();
                        engine.store.update(eid, |e| e.route_via = rv_c);
                    }
                    let res = sender.send_request(out_req).await;
                    if res.is_ok() && !is_ws_upgrade_req {
                        *guard = Some((host.clone(), port, rv.clone(), sender));
                    }
                    res.map(|r| (r, rv))
                        .map_err(|e| format!("upstream request failed: {e}"))
                }
                Err(e) => Err(e),
            }
        }
    };

    let (mut resp, _) = match send_res {
        Ok(ok) => ok,
        Err(err) => {
            let status = if err.starts_with("denied:") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_GATEWAY
            };
            if let Some(eid) = entry_id {
                let dur = t0.elapsed().as_millis() as u64;
                engine.store.update(eid, |e| {
                    e.duration_ms = dur;
                    e.error = Some(err.clone());
                });
            }
            return Ok(simple_error_response(status, &err));
        }
    };

    let status_code = resp.status();
    let st_num = status_code.as_u16();
    let st_text = status_code.canonical_reason().map(str::to_string);
    let resp_headers: Vec<CapturedHeader> = resp
        .headers()
        .iter()
        .map(|(k, v)| CapturedHeader {
            name: k.to_string(),
            value: v.to_str().unwrap_or("<binary>").to_string(),
        })
        .collect();

    if let Some(eid) = entry_id {
        let dur = t0.elapsed().as_millis() as u64;
        let rh_c = resp_headers.clone();
        engine.store.update(eid, |e| {
            e.status = Some(st_num);
            e.status_text = st_text;
            e.response_headers = rh_c;
            e.duration_ms = dur;
            if status_code == StatusCode::SWITCHING_PROTOCOLS && is_ws_upgrade_req {
                e.kind = CaptureKind::WebSocket;
                e.ws_open = true;
            }
        });
    }

    if status_code == StatusCode::SWITCHING_PROTOCOLS
        && let Some(c_upgrade) = client_upgrade
    {
        let u_upgrade = hyper::upgrade::on(&mut resp);
        let store_c = engine.store.clone();
        tokio::spawn(async move {
            match tokio::try_join!(c_upgrade, u_upgrade) {
                Ok((c_up, u_up)) => {
                    pump_websocket_upgrade(
                        TokioIo::new(c_up),
                        TokioIo::new(u_up),
                        entry_id,
                        store_c,
                    )
                    .await;
                }
                Err(e) => {
                    debug!("WebSocket upgrade failed: {e}");
                    if let Some(eid) = entry_id {
                        store_c.update(eid, |en| {
                            en.ws_open = false;
                            en.error = Some(format!("WebSocket upgrade failed: {e}"));
                        });
                    }
                }
            }
        });
    }

    let (resp_parts, incoming_resp_body) = resp.into_parts();
    let boxed_resp_body: ProxyBody = if let Some(eid) = entry_id {
        BoxBody::new(TeeBody::new(
            incoming_resp_body,
            TeeFinishContext {
                store: engine.store.clone(),
                entry_id: eid,
                is_request: false,
                headers: resp_headers,
                max_bytes: cfg.max_body_bytes,
                t0,
            },
        ))
    } else {
        BoxBody::new(incoming_resp_body)
    };

    Ok(Response::from_parts(resp_parts, boxed_resp_body))
}

async fn handshake_plain_upstream(
    stream: BoxCaptureStream,
) -> std::io::Result<client_http1::SendRequest<ProxyBody>> {
    let (sender, conn) = client_http1::Builder::new()
        .preserve_header_case(true)
        .title_case_headers(true)
        .handshake::<_, ProxyBody>(TokioIo::new(stream))
        .await
        .map_err(|e| std::io::Error::other(format!("upstream HTTP handshake error: {e}")))?;

    tokio::spawn(async move {
        if let Err(e) = conn.with_upgrades().await {
            trace!("upstream HTTP/1.1 connection task closed: {e}");
        }
    });
    Ok(sender)
}

async fn pump_websocket_upgrade<C, U>(
    client: C,
    upstream: U,
    entry_id: Option<u64>,
    store: Arc<CaptureStore>,
) where
    C: AsyncRead + AsyncWrite + Unpin + Send,
    U: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (mut c_rd, mut c_wr) = tokio::io::split(client);
    let (mut u_rd, mut u_wr) = tokio::io::split(upstream);

    let store_c2u = store.clone();
    let c2u = async move {
        let mut buf = vec![0u8; 16 * 1024];
        let mut parser = WsFrameParser::new("client");
        let mut total = 0u64;
        loop {
            let n = c_rd.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            total += n as u64;
            u_wr.write_all(&buf[..n]).await?;
            u_wr.flush().await?;
            if let Some(eid) = entry_id {
                for frame in parser.feed(&buf[..n]) {
                    store_c2u.append_ws_frame(eid, frame);
                }
            }
        }
        let _ = u_wr.shutdown().await;
        Ok::<u64, std::io::Error>(total)
    };

    let store_u2c = store.clone();
    let u2c = async move {
        let mut buf = vec![0u8; 16 * 1024];
        let mut parser = WsFrameParser::new("server");
        let mut total = 0u64;
        loop {
            let n = u_rd.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            total += n as u64;
            c_wr.write_all(&buf[..n]).await?;
            c_wr.flush().await?;
            if let Some(eid) = entry_id {
                for frame in parser.feed(&buf[..n]) {
                    store_u2c.append_ws_frame(eid, frame);
                }
            }
        }
        let _ = c_wr.shutdown().await;
        Ok::<u64, std::io::Error>(total)
    };

    let (r1, r2) = tokio::join!(c2u, u2c);
    if let Some(eid) = entry_id {
        let tx = r1.unwrap_or(0);
        let rx = r2.unwrap_or(0);
        store.update(eid, |e| {
            e.ws_open = false;
            e.tx_bytes = e.tx_bytes.saturating_add(tx);
            e.rx_bytes = e.rx_bytes.saturating_add(rx);
        });
    }
}

struct WsFrameParser {
    direction: &'static str,
    buf: Vec<u8>,
}

impl WsFrameParser {
    fn new(direction: &'static str) -> Self {
        Self {
            direction,
            buf: Vec::new(),
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> Vec<WsFrameRecord> {
        const MAX_WS_BUF: usize = 512 * 1024;
        if self.buf.len() + chunk.len() > MAX_WS_BUF {
            self.buf.clear();
            return Vec::new();
        }
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        loop {
            if self.buf.len() < 2 {
                break;
            }
            let b0 = self.buf[0];
            let b1 = self.buf[1];
            let opcode_num = b0 & 0x0F;
            let masked = (b1 & 0x80) != 0;
            let mut len = (b1 & 0x7F) as usize;
            let mut pos = 2usize;

            if len == 126 {
                if self.buf.len() < 4 {
                    break;
                }
                len = u16::from_be_bytes([self.buf[2], self.buf[3]]) as usize;
                pos = 4;
            } else if len == 127 {
                if self.buf.len() < 10 {
                    break;
                }
                let raw_len = u64::from_be_bytes([
                    self.buf[2],
                    self.buf[3],
                    self.buf[4],
                    self.buf[5],
                    self.buf[6],
                    self.buf[7],
                    self.buf[8],
                    self.buf[9],
                ]);
                len = raw_len.min(MAX_WS_BUF as u64) as usize;
                pos = 10;
            }

            let mask_key = if masked {
                if self.buf.len() < pos + 4 {
                    break;
                }
                let k = [
                    self.buf[pos],
                    self.buf[pos + 1],
                    self.buf[pos + 2],
                    self.buf[pos + 3],
                ];
                pos += 4;
                Some(k)
            } else {
                None
            };

            if self.buf.len() < pos + len {
                break;
            }
            let mut payload = self.buf[pos..pos + len].to_vec();
            self.buf.drain(..pos + len);

            if let Some(k) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= k[i % 4];
                }
            }

            let opcode = match opcode_num {
                0x0 => "cont",
                0x1 => "text",
                0x2 => "binary",
                0x8 => "close",
                0x9 => "ping",
                0xA => "pong",
                _ => "other",
            };
            const PREVIEW_CAP: usize = 32 * 1024;
            let truncated = payload.len() > PREVIEW_CAP;
            let slice = &payload[..payload.len().min(PREVIEW_CAP)];
            let (text_preview, payload_b64) =
                if opcode == "text" || std::str::from_utf8(slice).is_ok() {
                    (
                        std::str::from_utf8(slice).ok().map(str::to_string),
                        None,
                    )
                } else {
                    (None, Some(B64.encode(slice)))
                };

            frames.push(WsFrameRecord {
                seq: 0,
                timestamp_ms: Utc::now().timestamp_millis(),
                direction: self.direction.to_string(),
                opcode: opcode.to_string(),
                payload_len: payload.len(),
                text_preview,
                payload_b64,
                truncated,
            });
        }
        frames
    }
}

// ── TeeBody ──────────────────────────────────────────────────────────────────

struct TeeFinishContext {
    store: Arc<CaptureStore>,
    entry_id: u64,
    is_request: bool,
    headers: Vec<CapturedHeader>,
    max_bytes: usize,
    t0: Instant,
}

struct TeeBody<B> {
    inner: B,
    buf: Vec<u8>,
    total_bytes: usize,
    truncated: bool,
    finished: bool,
    ctx: TeeFinishContext,
}

impl<B> TeeBody<B> {
    fn new(inner: B, ctx: TeeFinishContext) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            total_bytes: 0,
            truncated: false,
            finished: false,
            ctx,
        }
    }

    fn record_chunk(&mut self, data: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(data.len());
        let remain = self.ctx.max_bytes.saturating_sub(self.buf.len());
        if remain > 0 {
            let take = data.len().min(remain);
            self.buf.extend_from_slice(&data[..take]);
        }
        if self.total_bytes > self.buf.len() {
            self.truncated = true;
        }
    }

    fn finish(&mut self, stream_err: Option<String>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let preview = decode_body_preview(&self.buf, &self.ctx.headers, self.ctx.max_bytes);
        let dur = self.ctx.t0.elapsed().as_millis() as u64;
        let total = self.total_bytes;
        let truncated = self.truncated;
        let is_req = self.ctx.is_request;
        self.ctx.store.update(self.ctx.entry_id, |e| {
            e.duration_ms = e.duration_ms.max(dur);
            if is_req {
                e.request_body_size = total;
                e.request_body_truncated = truncated;
                e.request_body_text = preview.text;
                e.request_body_b64 = preview.b64;
                e.request_content_type = preview.content_type;
                e.tx_bytes = total as u64;
            } else {
                e.response_body_size = total;
                e.response_body_truncated = truncated;
                e.response_body_text = preview.text;
                e.response_body_b64 = preview.b64;
                e.response_content_type = preview.content_type;
                e.rx_bytes = total as u64;
            }
            if let Some(err) = stream_err
                && e.error.is_none()
            {
                e.error = Some(err);
            }
        });
    }
}

impl<B> Drop for TeeBody<B> {
    fn drop(&mut self) {
        if !self.finished {
            self.finish(None);
        }
    }
}

impl<B> Body for TeeBody<B>
where
    B: Body<Data = Bytes, Error = hyper::Error> + Unpin,
{
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let poll = Pin::new(&mut self.inner).poll_frame(cx);
        match &poll {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    self.record_chunk(data);
                }
            }
            Poll::Ready(None) => self.finish(None),
            Poll::Ready(Some(Err(e))) => self.finish(Some(e.to_string())),
            Poll::Pending => {}
        }
        poll
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}

// ── Built-in CA Portal (`http://moralink.ca`) ────────────────────────────────

fn serve_ca_portal_response(path: &str, ca: &CaAuthority) -> Response<ProxyBody> {
    let info = ca.info();
    match path {
        "/ca.crt" | "/cert.pem" | "/MoraLink-Capture-CA.crt" => {
            let pem = ca.cert_pem();
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/x-x509-ca-cert")
                .header(
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"MoraLink-Capture-CA.crt\"",
                )
                .body(full_body(pem.into_bytes()))
                .unwrap()
        }
        "/ca.der" => {
            let der = ca.cert_der();
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/pkix-cert")
                .header(
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"MoraLink-Capture-CA.der\"",
                )
                .body(full_body(der))
                .unwrap()
        }
        "/android.0" => {
            let pem = ca.cert_pem();
            let disp = format!("attachment; filename=\"{}\"", info.android_filename);
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/x-pem-file")
                .header(header::CONTENT_DISPOSITION, disp)
                .body(full_body(pem.into_bytes()))
                .unwrap()
        }
        _ => {
            let html = format!(
                r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>MoraLink Capture CA</title><style>body{{font-family:system-ui,-apple-system,sans-serif;max-width:640px;margin:24px auto;padding:0 16px;background:#0f172a;color:#e2e8f0;line-height:1.6}}a.btn{{display:inline-block;margin:6px 8px 6px 0;padding:10px 16px;background:#10b981;color:#052e16;font-weight:600;border-radius:8px;text-decoration:none}}code{{background:#1e293b;padding:2px 6px;border-radius:4px;word-break:break-all}}.card{{background:#1e293b;padding:16px;border-radius:12px;margin-top:16px}}</style></head><body><h2>MoraLink HTTPS 抓包根证书</h2><p>下载并信任此根证书后，即可在当前代理会话中查看 HTTPS 明文请求与响应。</p><div><a class="btn" href="/ca.crt">下载 PEM / CRT (通用)</a><a class="btn" href="/ca.der">下载 DER</a><a class="btn" href="/android.0">下载 Android 系统证书 ({android_file})</a></div><div class="card"><div><strong>Subject:</strong> <code>{subject}</code></div><div><strong>subject_hash_old:</strong> <code>{hash}</code></div><div><strong>SHA-256:</strong> <code>{fp}</code></div></div></body></html>"#,
                android_file = info.android_filename,
                subject = info.subject,
                hash = info.subject_hash_old,
                fp = info.sha256_fingerprint,
            );
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                .body(full_body(html.into_bytes()))
                .unwrap()
        }
    }
}

fn full_body(data: Vec<u8>) -> ProxyBody {
    BoxBody::new(
        Full::new(Bytes::from(data)).map_err(|never| match never {}),
    )
}

fn simple_error_response(status: StatusCode, msg: &str) -> Response<ProxyBody> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(full_body(msg.as_bytes().to_vec()))
        .unwrap()
}

// ── Helpers & PrefixedStream & Upstream TLS ──────────────────────────────────

pub struct PrefixedStream<S> {
    prefix: Vec<u8>,
    offset: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    pub fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            offset: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.offset < self.prefix.len() {
            let avail = &self.prefix[self.offset..];
            let take = avail.len().min(buf.remaining());
            buf.put_slice(&avail[..take]);
            self.offset += take;
            if self.offset >= self.prefix.len() {
                self.prefix.clear();
                self.offset = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    budget: &mut usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let avail = reader.fill_buf().await?;
        if avail.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(nl) = avail.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            if take > *budget {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "header too large",
                ));
            }
            *budget -= take;
            buf.extend_from_slice(&avail[..take]);
            reader.consume(take);
            break;
        }
        let take = avail.len();
        if take > *budget {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "header too large",
            ));
        }
        *budget -= take;
        buf.extend_from_slice(avail);
        reader.consume(take);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid utf8"))
}

fn parse_authority(raw: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().ok()?
        } else if after.is_empty() {
            default_port
        } else {
            return None;
        };
        return Some((host.to_string(), port));
    }
    if let Some((h, p)) = trimmed.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return Some((h.to_string(), port));
    }
    Some((trimmed.to_string(), default_port))
}

fn resolve_http_request_target(req: &Request<Incoming>) -> (String, u16) {
    if let Some(auth) = req.uri().authority() {
        return parse_authority(auth.as_str(), 80).unwrap_or_default();
    }
    if let Some(host_val) = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()) {
        return parse_authority(host_val, 80).unwrap_or_default();
    }
    (String::new(), 80)
}

fn looks_like_http_request(buf: &[u8]) -> bool {
    const PREFIXES: &[&[u8]] = &[
        b"GET ",
        b"POST ",
        b"PUT ",
        b"DELETE ",
        b"PATCH ",
        b"HEAD ",
        b"OPTIONS ",
    ];
    PREFIXES.iter().any(|p| buf.starts_with(p))
}

fn parse_server_name(host: &str) -> Result<ServerName<'static>, String> {
    let clean = host.trim().trim_start_matches('[').trim_end_matches(']');
    ServerName::try_from(clean.to_string())
        .map_err(|e| format!("invalid TLS server name '{clean}': {e}"))
}

fn build_upstream_tls_connector(insecure: bool) -> TlsConnector {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = if insecure {
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("safe TLS versions")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification))
            .with_no_client_auth()
    } else {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("safe TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth()
    };
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    TlsConnector::from(Arc::new(cfg))
}

#[derive(Debug)]
struct NoCertificateVerification;

impl rustls::client::danger::ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Manages an optional standalone capture proxy listener bound on demand when capture is enabled.
pub struct CaptureProxySlot {
    configured_addr: Option<SocketAddr>,
    bound_addr: Option<SocketAddr>,
    error: Option<String>,
    task: Option<tokio::task::JoinHandle<()>>,
    stopping: Option<Arc<AtomicBool>>,
}

impl Default for CaptureProxySlot {
    fn default() -> Self {
        Self {
            configured_addr: None,
            bound_addr: None,
            error: None,
            task: None,
            stopping: None,
        }
    }
}

impl CaptureProxySlot {
    pub fn stop(&mut self) {
        if let Some(s) = self.stopping.take() {
            s.store(true, Ordering::Release);
        }
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.configured_addr = None;
        self.bound_addr = None;
        self.error = None;
    }

    pub fn bound_addr_string(&self) -> Option<String> {
        self.bound_addr.map(|a| a.to_string())
    }

    pub fn error(&self) -> Option<String> {
        self.error.clone()
    }

    pub async fn reconcile(
        &mut self,
        enabled: bool,
        listen_addr: Option<&str>,
        engine: Arc<NetcapEngine>,
    ) {
        let desired = if enabled {
            listen_addr.map(str::trim).filter(|s| !s.is_empty())
        } else {
            None
        };

        let Some(addr_str) = desired else {
            self.stop();
            return;
        };

        let parsed: SocketAddr = match addr_str.parse() {
            Ok(a) => a,
            Err(e) => {
                self.stop();
                self.error = Some(format!("invalid proxy_listen '{addr_str}': {e}"));
                return;
            }
        };

        if self.configured_addr == Some(parsed)
            && self.task.as_ref().is_some_and(|t| !t.is_finished())
        {
            return;
        }

        self.stop();
        match tokio::net::TcpListener::bind(parsed).await {
            Ok(listener) => {
                let actual = listener.local_addr().unwrap_or(parsed);
                let stop_flag = Arc::new(AtomicBool::new(false));
                let stop_c = stop_flag.clone();
                let connector: Arc<dyn UpstreamConnector> = Arc::new(DirectUpstreamConnector);
                let task = tokio::spawn(async move {
                    while !stop_c.load(Ordering::Acquire) {
                        match listener.accept().await {
                            Ok((stream, peer)) => {
                                let eng = engine.clone();
                                let conn = connector.clone();
                                tokio::spawn(async move {
                                    if let Err(e) = handle_proxy_connection(
                                        stream,
                                        peer,
                                        CaptureSource::CaptureProxy,
                                        eng,
                                        conn,
                                    )
                                    .await
                                    {
                                        trace!(%peer, "capture proxy client closed: {e}");
                                    }
                                });
                            }
                            Err(e) => {
                                debug!("capture proxy accept error: {e}");
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                });
                self.configured_addr = Some(parsed);
                self.bound_addr = Some(actual);
                self.error = None;
                self.task = Some(task);
                self.stopping = Some(stop_flag);
            }
            Err(e) => {
                self.error = Some(format!("bind {parsed} failed: {e}"));
            }
        }
    }
}

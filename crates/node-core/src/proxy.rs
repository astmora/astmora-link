//! TUN-less pure-userspace proxy (`SOCKS5` RFC 1928 + `HTTP CONNECT` + plain HTTP proxy on one loopback port).
//!
//! Enables root-free, zero-TUN, zero-VPN-slot access to:
//! 1. Any authorized mesh peer node (`100.64.x.x` or `<node-name>` / `<node-name>.moralink`)
//!    and attached external service asset over 1-RTT Noise IK `PeerLink Ch2 (PortForward)`.
//! 2. Any public internet destination routed through the active advertised Exit Node, with
//!    smart local bypass for LAN (`geoip:private`), mainland China (`geoip:cn`), custom CIDRs,
//!    and custom domain suffixes — while foreign domains resolve DNS cleanly on the Exit Node!

use crate::client::NodeCoreError;
use crate::peer_dial::PeerDialer;
use astmora_control_proto::AssetSummary;
use astmora_identity::NodeId;
use astmora_netcap::NetcapManager;
use astmora_tun::{ExitBypassPolicy, Ipv4Cidr};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

/// Resolved destination inside the Astmora Link zero-trust fabric.
#[derive(Debug, Clone)]
pub struct ProxyRouteTarget {
    pub dst_node_id: NodeId,
    pub target_asset_id: Option<String>,
    pub remote_host: String,
    pub remote_port: u16,
    /// True when forwarding public internet traffic through an advertised Exit Node.
    pub via_exit_node: bool,
}

/// Active exit-proxy routing configuration synchronized from `ExitNetworkManager`.
#[derive(Debug, Clone, Default)]
pub struct ProxyExitConfig {
    pub exit_node_id: Option<NodeId>,
    pub ip_policy: ExitBypassPolicy,
    pub exclude_domains: Vec<String>,
}

/// Routing decision for a proxy request `(host, port)`.
#[derive(Debug, Clone)]
pub enum ProxyDecision {
    /// Route through an encrypted `PeerLink Ch2` stream (either mesh peer or exit node).
    Peer(ProxyRouteTarget),
    /// Bypass the exit tunnel and connect directly via the local host's network.
    Direct { host: String, port: u16 },
    /// Destination not found in mesh directory and exit proxy mode is disabled.
    Unreachable,
}

/// Live directory of reachable peers, service assets, and exit-proxy rules synced from `AssetCatalogSnapshot`.
#[derive(Default)]
pub struct ProxyDirectory {
    by_vip: HashMap<Ipv4Addr, NodeId>,
    by_node_name: HashMap<String, NodeId>,
    by_service_name: HashMap<String, (NodeId, String, String, Option<u16>)>,
    /// Accepted remote SD-WAN subnets (sorted longest-prefix-first) for TUN-less SOCKS5/HTTP access.
    subnet_routes: Vec<(Ipv4Cidr, NodeId)>,
    exit_cfg: ProxyExitConfig,
}

impl ProxyDirectory {
    pub fn update_from_catalog(&mut self, self_node_id: NodeId, assets: &[AssetSummary]) {
        self.by_vip.clear();
        self.by_node_name.clear();
        self.by_service_name.clear();

        for a in assets {
            let Some(host_nid) = a.host_node_id else {
                continue;
            };
            if host_nid == self_node_id {
                continue;
            }
            if a.is_primary_node {
                if let Some(vip_str) = &a.virtual_ip
                    && let Ok(vip) = vip_str.parse::<Ipv4Addr>()
                {
                    self.by_vip.insert(vip, host_nid);
                }
                let name_lc = a.name.trim().to_ascii_lowercase();
                if !name_lc.is_empty() {
                    self.by_node_name.insert(name_lc, host_nid);
                }
                let alias_lc = a.alias.trim().to_ascii_lowercase();
                if !alias_lc.is_empty() {
                    self.by_node_name.insert(alias_lc, host_nid);
                }
            } else {
                let target_host = a
                    .target_host
                    .clone()
                    .unwrap_or_else(|| "127.0.0.1".to_string());
                let name_lc = a.name.trim().to_ascii_lowercase();
                if !name_lc.is_empty() {
                    self.by_service_name.insert(
                        name_lc,
                        (host_nid, a.id.clone(), target_host.clone(), a.target_port),
                    );
                }
                let alias_lc = a.alias.trim().to_ascii_lowercase();
                if !alias_lc.is_empty() {
                    self.by_service_name.insert(
                        alias_lc,
                        (host_nid, a.id.clone(), target_host, a.target_port),
                    );
                }
            }
        }
    }

    pub fn set_exit_config(&mut self, cfg: ProxyExitConfig) {
        self.exit_cfg = cfg;
    }

    pub fn set_subnet_routes(&mut self, mut routes: Vec<(Ipv4Cidr, NodeId)>) {
        routes.sort_by(|a, b| {
            b.0.prefix_len
                .cmp(&a.0.prefix_len)
                .then_with(|| a.0.network.cmp(&b.0.network))
                .then_with(|| a.1.cmp(&b.1))
        });
        routes.dedup_by(|a, b| a.0 == b.0);
        self.subnet_routes = routes;
    }

    pub fn exit_config(&self) -> ProxyExitConfig {
        self.exit_cfg.clone()
    }

    /// Resolves a destination strictly against the mesh peer, service asset, and SD-WAN subnet directory.
    pub fn resolve(&self, host: &str, port: u16) -> Option<ProxyRouteTarget> {
        let trimmed = host.trim().trim_end_matches('.');
        if let Ok(ip) = trimmed.parse::<Ipv4Addr>() {
            if let Some(&dst_node_id) = self.by_vip.get(&ip) {
                return Some(ProxyRouteTarget {
                    dst_node_id,
                    target_asset_id: None,
                    remote_host: "127.0.0.1".to_string(),
                    remote_port: port,
                    via_exit_node: false,
                });
            }
            for &(cidr, dst_node_id) in &self.subnet_routes {
                if cidr.contains(ip) {
                    return Some(ProxyRouteTarget {
                        dst_node_id,
                        target_asset_id: None,
                        remote_host: ip.to_string(),
                        remote_port: port,
                        via_exit_node: false,
                    });
                }
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        let canonical = lower
            .strip_suffix(".moralink")
            .or_else(|| lower.strip_suffix(".astmora"))
            .unwrap_or(&lower);
        if let Some(&dst_node_id) = self.by_node_name.get(canonical) {
            return Some(ProxyRouteTarget {
                dst_node_id,
                target_asset_id: None,
                remote_host: "127.0.0.1".to_string(),
                remote_port: port,
                via_exit_node: false,
            });
        }
        if let Some((dst_node_id, asset_id, remote_host, default_port)) =
            self.by_service_name.get(canonical)
        {
            return Some(ProxyRouteTarget {
                dst_node_id: *dst_node_id,
                target_asset_id: Some(asset_id.clone()),
                remote_host: remote_host.clone(),
                remote_port: default_port.unwrap_or(port),
                via_exit_node: false,
            });
        }
        None
    }
}

/// Evaluates whether a domain matches a configured bypass suffix (exact or `.suffix`).
pub fn domain_matches_bypass(host_lc: &str, patterns: &[String]) -> bool {
    for pat in patterns {
        let p = pat.trim_matches('.');
        if p.is_empty() {
            continue;
        }
        if host_lc == p || host_lc.ends_with(&format!(".{p}")) {
            return true;
        }
    }
    false
}

fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

fn is_local_domain(host_lc: &str) -> bool {
    host_lc == "localhost"
        || host_lc.ends_with(".localhost")
        || host_lc.ends_with(".local")
        || host_lc.ends_with(".lan")
        || host_lc.ends_with(".internal")
        || !host_lc.contains('.')
}

/// Resolves full routing decision (Mesh peer vs Direct bypass vs Exit Node with remote DNS).
pub async fn resolve_proxy_decision(
    directory: &Arc<RwLock<ProxyDirectory>>,
    host: &str,
    port: u16,
) -> ProxyDecision {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if trimmed.is_empty() {
        return ProxyDecision::Unreachable;
    }

    let exit_cfg = {
        let dir = directory.read().unwrap();
        if let Some(target) = dir.resolve(trimmed, port) {
            return ProxyDecision::Peer(target);
        }
        dir.exit_config()
    };

    let Some(exit_node_id) = exit_cfg.exit_node_id else {
        return ProxyDecision::Unreachable;
    };

    // 1. Literal IPv4 / IPv6 address: deterministic O(log n) CIDR/geoip:cn check (no DNS needed).
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        let ip = ip.to_canonical();
        let bypass = match ip {
            IpAddr::V4(v4) => exit_cfg.ip_policy.should_bypass(v4),
            IpAddr::V6(v6) => {
                exit_cfg.ip_policy.bypass_lan
                    && (v6.is_loopback()
                        || v6.is_unspecified()
                        || v6.is_multicast()
                        || (v6.segments()[0] & 0xfe00) == 0xfc00
                        || (v6.segments()[0] & 0xffc0) == 0xfe80)
            }
        };
        if bypass {
            return ProxyDecision::Direct {
                host: ip.to_string(),
                port,
            };
        }
        return ProxyDecision::Peer(ProxyRouteTarget {
            dst_node_id: exit_node_id,
            target_asset_id: None,
            remote_host: ip.to_string(),
            remote_port: port,
            via_exit_node: true,
        });
    }

    let lower = trimmed.to_ascii_lowercase();

    // 2. Local / LAN hostname bypass.
    if exit_cfg.ip_policy.bypass_lan && is_local_domain(&lower) {
        return ProxyDecision::Direct {
            host: trimmed.to_string(),
            port,
        };
    }

    // 3. Explicit custom domain bypass rules (e.g. `DOMAIN-SUFFIX,qq.com`, `.corp.internal`).
    if domain_matches_bypass(&lower, &exit_cfg.exclude_domains) {
        return ProxyDecision::Direct {
            host: trimmed.to_string(),
            port,
        };
    }

    // 3b. Force-exit overseas domains bypass domestic DNS shortcuts so poisoned local DNS
    //     replies can never hijack them onto Direct.
    if astmora_tun::is_force_exit_domain(&lower) {
        return ProxyDecision::Peer(ProxyRouteTarget {
            dst_node_id: exit_node_id,
            target_asset_id: None,
            remote_host: trimmed.to_string(),
            remote_port: port,
            via_exit_node: true,
        });
    }

    // 4. `.cn` TLD shortcut when China bypass is active.
    if exit_cfg.ip_policy.bypass_china_ips && (lower == "cn" || lower.ends_with(".cn")) {
        return ProxyDecision::Direct {
            host: trimmed.to_string(),
            port,
        };
    }

    // 5. Anti-DNS-poisoning domestic-IP split check:
    //    Resolve locally with a short timeout; ONLY bypass directly when every resolved IPv4
    //    is a genuine LAN IP (if bypass_lan) or genuine geoip:cn / user-excluded CIDR
    //    (`accepts_domestic_dns_ipv4`). Foreign domains (or poisoned non-CN replies) keep the
    //    original domain name and resolve cleanly on the Exit Node!
    if exit_cfg.ip_policy.bypass_china_ips || !exit_cfg.ip_policy.exclude_routes.is_empty() {
        let lookup_target = (trimmed.to_string(), port);
        if let Ok(Ok(addrs)) =
            tokio::time::timeout(Duration::from_millis(350), tokio::net::lookup_host(lookup_target))
                .await
        {
            let v4s: Vec<Ipv4Addr> = addrs
                .filter_map(|sa| match sa {
                    SocketAddr::V4(v4) => Some(*v4.ip()),
                    SocketAddr::V6(_) => None,
                })
                .collect();
            if !v4s.is_empty()
                && v4s.iter().all(|&ip| {
                    (exit_cfg.ip_policy.bypass_lan && is_private_lan_ipv4(ip))
                        || exit_cfg.ip_policy.accepts_domestic_dns_ipv4(ip)
                })
            {
                return ProxyDecision::Direct {
                    host: trimmed.to_string(),
                    port,
                };
            }
        }
    }

    ProxyDecision::Peer(ProxyRouteTarget {
        dst_node_id: exit_node_id,
        target_asset_id: None,
        remote_host: trimmed.to_string(),
        remote_port: port,
        via_exit_node: true,
    })
}

/// Running local loopback SOCKS5 + HTTP CONNECT + HTTP userspace proxy.
pub struct UserspaceProxy {
    local_addr: SocketAddr,
    task: JoinHandle<()>,
}

struct ProxyState {
    directory: Arc<RwLock<ProxyDirectory>>,
    dialer: Arc<PeerDialer>,
    netcap: Option<Arc<NetcapManager>>,
}

struct PeerUpstreamConnector {
    directory: Arc<RwLock<ProxyDirectory>>,
    dialer: Arc<PeerDialer>,
}

impl astmora_netcap::UpstreamConnector for PeerUpstreamConnector {
    fn connect(&self, host: String, port: u16) -> astmora_netcap::UpstreamConnectFuture {
        let directory = self.directory.clone();
        let dialer = self.dialer.clone();
        Box::pin(async move {
            match resolve_proxy_decision(&directory, &host, port).await {
                ProxyDecision::Unreachable => Err(format!("unreachable: {host}:{port}")),
                ProxyDecision::Direct { host, port } => {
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
                    .map_err(|_| format!("direct connect timeout to {host}:{port}"))?
                    .map_err(|e| format!("direct connect {host}:{port} failed: {e}"))?;
                    let _ = stream.set_nodelay(true);
                    Ok((
                        Box::pin(stream) as astmora_netcap::BoxCaptureStream,
                        "direct".to_string(),
                    ))
                }
                ProxyDecision::Peer(target) => {
                    let route_via = if target.via_exit_node {
                        format!("exit:{}", target.dst_node_id)
                    } else {
                        format!("peer:{}", target.dst_node_id)
                    };
                    match dialer.open_stream(&target).await {
                        Ok(peer_stream) => Ok((
                            Box::pin(peer_stream) as astmora_netcap::BoxCaptureStream,
                            route_via,
                        )),
                        Err(NodeCoreError::ConnectDenied { reason, .. }) => {
                            Err(format!("denied: {reason}"))
                        }
                        Err(e) => Err(format!("peer dial failed: {e}")),
                    }
                }
            }
        })
    }
}

impl UserspaceProxy {
    pub async fn start(
        bind_addr: SocketAddr,
        dialer: Arc<PeerDialer>,
        directory: Arc<RwLock<ProxyDirectory>>,
    ) -> Result<Self, NodeCoreError> {
        Self::start_with_netcap(bind_addr, dialer, directory, None).await
    }

    pub async fn start_with_netcap(
        bind_addr: SocketAddr,
        dialer: Arc<PeerDialer>,
        directory: Arc<RwLock<ProxyDirectory>>,
        netcap: Option<Arc<NetcapManager>>,
    ) -> Result<Self, NodeCoreError> {
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        let state = Arc::new(ProxyState {
            directory,
            dialer,
            netcap,
        });

        info!(
            %local_addr,
            "TUN-less userspace proxy (SOCKS5 + HTTP CONNECT + Exit Proxy) listening"
        );

        let task = tokio::spawn(async move {
            while let Ok((stream, peer_addr)) = listener.accept().await {
                let st = state.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_client(stream, peer_addr, st).await {
                        debug!(%peer_addr, "userspace proxy connection closed: {e}");
                    }
                });
            }
        });

        Ok(Self { local_addr, task })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(self) {
        self.task.abort();
    }
}

async fn handle_client(
    tcp: TcpStream,
    peer_addr: SocketAddr,
    state: Arc<ProxyState>,
) -> Result<(), std::io::Error> {
    if let Some(ref netcap) = state.netcap
        && netcap.should_capture_userspace_proxy()
    {
        let connector: Arc<dyn astmora_netcap::UpstreamConnector> =
            Arc::new(PeerUpstreamConnector {
                directory: state.directory.clone(),
                dialer: state.dialer.clone(),
            });
        return netcap
            .handle_userspace_proxy_stream(tcp, peer_addr, connector)
            .await;
    }
    let _ = tcp.set_nodelay(true);
    let mut first = [0u8; 1];
    tcp.peek(&mut first).await?;
    if first[0] == 0x05 {
        handle_socks5(tcp, state).await
    } else {
        handle_http_proxy(tcp, state).await
    }
}

async fn handle_socks5(mut tcp: TcpStream, state: Arc<ProxyState>) -> Result<(), std::io::Error> {
    // 1. Greeting: VER(1) | NMETHODS(1) | METHODS(N)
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
    // Reply: No authentication required (local loopback proxy).
    tcp.write_all(&[0x05, 0x00]).await?;

    // 2. Request: VER(1) | CMD(1) | RSV(1) | ATYP(1) | DST.ADDR | DST.PORT(2)
    let mut req = [0u8; 4];
    tcp.read_exact(&mut req).await?;
    if req[0] != 0x05 || req[1] != 0x01 {
        // Only CONNECT (0x01) is supported.
        let _ = tcp
            .write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
            .await;
        return Ok(());
    }

    let host = match req[3] {
        0x01 => {
            let mut octets = [0u8; 4];
            tcp.read_exact(&mut octets).await?;
            Ipv4Addr::from(octets).to_string()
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

    match resolve_proxy_decision(&state.directory, &host, port).await {
        ProxyDecision::Unreachable => {
            debug!(%host, port, "SOCKS5 host not found in peer directory and exit proxy is off");
            let _ = tcp
                .write_all(&[0x05, 0x04, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await;
        }
        ProxyDecision::Direct { host, port } => {
            match tokio::time::timeout(
                Duration::from_secs(12),
                TcpStream::connect((host.as_str(), port)),
            )
            .await
            {
                Ok(Ok(mut upstream)) => {
                    let _ = upstream.set_nodelay(true);
                    tcp.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await?;
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut upstream).await;
                }
                Ok(Err(e)) => {
                    debug!(%host, port, "SOCKS5 direct bypass connect failed: {e}");
                    let _ = tcp
                        .write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await;
                }
                Err(_) => {
                    let _ = tcp
                        .write_all(&[0x05, 0x04, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await;
                }
            }
        }
        ProxyDecision::Peer(target) => match state.dialer.open_stream(&target).await {
            Ok(mut peer_stream) => {
                tcp.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await?;
                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut peer_stream).await;
            }
            Err(e) => {
                warn!(%host, port, via_exit = target.via_exit_node, "SOCKS5 dial denied/failed: {e}");
                let code = match e {
                    NodeCoreError::ConnectDenied { .. } => 0x02,
                    _ => 0x05,
                };
                let _ = tcp
                    .write_all(&[0x05, code, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                    .await;
            }
        },
    }
    Ok(())
}

const HTTP_PROXY_MAX_HEADER_BYTES: usize = 64 * 1024;
const HTTP_PROXY_MAX_HEADER_LINES: usize = 128;
const HTTP_PROXY_HEADER_TIMEOUT: Duration = Duration::from_secs(15);

enum HeaderReadError {
    Io(std::io::Error),
    TooLarge,
    InvalidUtf8,
}

async fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
    remaining_budget: &mut usize,
) -> Result<Option<String>, HeaderReadError> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await.map_err(HeaderReadError::Io)?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if take > *remaining_budget {
                return Err(HeaderReadError::TooLarge);
            }
            *remaining_budget -= take;
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let take = available.len();
        if take > *remaining_budget {
            return Err(HeaderReadError::TooLarge);
        }
        *remaining_budget -= take;
        buf.extend_from_slice(available);
        reader.consume(take);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| HeaderReadError::InvalidUtf8)
}

async fn handle_http_proxy(tcp: TcpStream, state: Arc<ProxyState>) -> Result<(), std::io::Error> {
    let dialer = state.dialer.clone();
    handle_http_proxy_with_dialer(tcp, &state.directory, move |target| {
        let d = dialer.clone();
        async move { d.open_stream(&target).await }
    })
    .await
}

async fn handle_http_proxy_with_dialer<S, F, Fut>(
    tcp: TcpStream,
    directory: &Arc<RwLock<ProxyDirectory>>,
    open_peer: F,
) -> Result<(), std::io::Error>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: FnOnce(ProxyRouteTarget) -> Fut,
    Fut: std::future::Future<Output = Result<S, NodeCoreError>>,
{
    let mut reader = BufReader::new(tcp);
    let mut remaining_budget = HTTP_PROXY_MAX_HEADER_BYTES;
    let mut request_line = String::new();
    let mut header_lines = Vec::new();

    let read_res = tokio::time::timeout(HTTP_PROXY_HEADER_TIMEOUT, async {
        let Some(first) = read_bounded_line(&mut reader, &mut remaining_budget).await? else {
            return Ok(false);
        };
        request_line = first;
        loop {
            let Some(line) = read_bounded_line(&mut reader, &mut remaining_budget).await? else {
                break;
            };
            if line == "\r\n" || line == "\n" {
                break;
            }
            if header_lines.len() >= HTTP_PROXY_MAX_HEADER_LINES {
                return Err(HeaderReadError::TooLarge);
            }
            header_lines.push(line);
        }
        Ok(true)
    })
    .await;

    // Preserve any request-body or pipelined bytes already buffered in `BufReader` before unwrapping!
    let leftover = reader.buffer().to_vec();
    let mut tcp = reader.into_inner();

    match read_res {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return Ok(()),
        Ok(Err(HeaderReadError::TooLarge)) => {
            let _ = tcp
                .write_all(
                    b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\n\r\n",
                )
                .await;
            return Ok(());
        }
        Ok(Err(HeaderReadError::InvalidUtf8)) => {
            let _ = tcp
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                .await;
            return Ok(());
        }
        Ok(Err(HeaderReadError::Io(e))) => return Err(e),
        Err(_) => {
            let _ = tcp
                .write_all(b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\n\r\n")
                .await;
            return Ok(());
        }
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target_uri = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("HTTP/1.1");

    // Case 1: HTTPS / arbitrary TCP tunnel via `CONNECT host:port HTTP/1.1`.
    if method.eq_ignore_ascii_case("CONNECT") {
        let Some((host, port)) = parse_authority(target_uri, 443) else {
            let _ = tcp
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                .await;
            return Ok(());
        };
        match resolve_proxy_decision(directory, &host, port).await {
            ProxyDecision::Unreachable => {
                let _ = tcp
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
            ProxyDecision::Direct { host, port } => {
                match tokio::time::timeout(
                    Duration::from_secs(12),
                    TcpStream::connect((host.as_str(), port)),
                )
                .await
                {
                    Ok(Ok(mut upstream)) => {
                        let _ = upstream.set_nodelay(true);
                        tcp.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                            .await?;
                        if !leftover.is_empty() {
                            upstream.write_all(&leftover).await?;
                        }
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut upstream).await;
                    }
                    _ => {
                        let _ = tcp
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                            .await;
                    }
                }
            }
            ProxyDecision::Peer(target) => match open_peer(target.clone()).await {
                Ok(mut peer_stream) => {
                    tcp.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await?;
                    if !leftover.is_empty() {
                        peer_stream.write_all(&leftover).await?;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut peer_stream).await;
                }
                Err(e) => {
                    warn!(%host, port, via_exit = target.via_exit_node, "HTTP CONNECT dial denied/failed: {e}");
                    let status = match e {
                        NodeCoreError::ConnectDenied { .. } => "403 Forbidden",
                        _ => "502 Bad Gateway",
                    };
                    let resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
                    let _ = tcp.write_all(resp.as_bytes()).await;
                }
            },
        }
        return Ok(());
    }

    // Case 2: Plain HTTP proxy request (`GET http://example.com/path HTTP/1.1`).
    let Some(rest) = target_uri.strip_prefix("http://") else {
        let _ = tcp
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
            .await;
        return Ok(());
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let Some((host, port)) = parse_authority(authority, 80) else {
        let _ = tcp
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            .await;
        return Ok(());
    };

    // Rewrite absolute-form proxy request to origin-form and strip hop-by-hop Proxy-* headers.
    let mut forwarded = format!("{method} {path} {version}\r\n");
    let mut has_host_header = false;
    for line in &header_lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:") || lower.starts_with("proxy-authorization:") {
            continue;
        }
        if lower.starts_with("host:") {
            has_host_header = true;
        }
        forwarded.push_str(line);
    }
    if !has_host_header {
        forwarded.push_str(&format!("Host: {authority}\r\n"));
    }
    forwarded.push_str("\r\n");

    match resolve_proxy_decision(directory, &host, port).await {
        ProxyDecision::Unreachable => {
            let _ = tcp
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await;
        }
        ProxyDecision::Direct { host, port } => {
            match tokio::time::timeout(
                Duration::from_secs(12),
                TcpStream::connect((host.as_str(), port)),
            )
            .await
            {
                Ok(Ok(mut upstream)) => {
                    let _ = upstream.set_nodelay(true);
                    upstream.write_all(forwarded.as_bytes()).await?;
                    if !leftover.is_empty() {
                        upstream.write_all(&leftover).await?;
                    }
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut upstream).await;
                }
                _ => {
                    let _ = tcp
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                        .await;
                }
            }
        }
        ProxyDecision::Peer(target) => match open_peer(target).await {
            Ok(mut peer_stream) => {
                peer_stream.write_all(forwarded.as_bytes()).await?;
                if !leftover.is_empty() {
                    peer_stream.write_all(&leftover).await?;
                }
                let _ = tokio::io::copy_bidirectional(&mut tcp, &mut peer_stream).await;
            }
            Err(e) => {
                warn!(%host, port, "HTTP forward proxy dial failed: {e}");
                let status = match e {
                    NodeCoreError::ConnectDenied { .. } => "403 Forbidden",
                    _ => "502 Bad Gateway",
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
                let _ = tcp.write_all(resp.as_bytes()).await;
            }
        },
    }
    Ok(())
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
    if let Some((h, p)) = trimmed.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return Some((h.to_string(), port));
        }
        return None;
    }
    Some((trimmed.to_string(), default_port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_identity::NodeKeypair;

    #[tokio::test]
    async fn proxy_decision_splits_lan_cn_custom_and_foreign() {
        let exit_id = NodeKeypair::generate().node_id();
        let dir = Arc::new(RwLock::new(ProxyDirectory::default()));
        dir.write().unwrap().set_exit_config(ProxyExitConfig {
            exit_node_id: Some(exit_id),
            ip_policy: ExitBypassPolicy {
                bypass_lan: true,
                bypass_china_ips: true,
                exclude_routes: vec!["203.0.114.0/24".parse().unwrap()],
            },
            exclude_domains: vec!["corp.example.org".into()],
        });

        // LAN IP -> Direct
        assert!(matches!(
            resolve_proxy_decision(&dir, "192.168.1.50", 80).await,
            ProxyDecision::Direct { .. }
        ));
        // China IP (223.5.5.5 Alibaba DNS) -> Direct
        assert!(matches!(
            resolve_proxy_decision(&dir, "223.5.5.5", 443).await,
            ProxyDecision::Direct { .. }
        ));
        // Custom CIDR -> Direct
        assert!(matches!(
            resolve_proxy_decision(&dir, "203.0.114.9", 443).await,
            ProxyDecision::Direct { .. }
        ));
        // Custom domain suffix -> Direct
        assert!(matches!(
            resolve_proxy_decision(&dir, "git.corp.example.org", 443).await,
            ProxyDecision::Direct { .. }
        ));
        // `.cn` domain -> Direct
        assert!(matches!(
            resolve_proxy_decision(&dir, "www.gov.cn", 443).await,
            ProxyDecision::Direct { .. }
        ));
        // Foreign IP (1.1.1.1) -> ExitNode!
        match resolve_proxy_decision(&dir, "1.1.1.1", 443).await {
            ProxyDecision::Peer(t) => {
                assert_eq!(t.dst_node_id, exit_id);
                assert!(t.via_exit_node);
                assert_eq!(t.remote_host, "1.1.1.1");
                assert_eq!(t.remote_port, 443);
            }
            other => panic!("expected ExitNode peer decision, got {other:?}"),
        }
        // IPv4-mapped IPv6 addresses canonicalize to IPv4 classification!
        assert!(matches!(
            resolve_proxy_decision(&dir, "::ffff:192.168.1.50", 80).await,
            ProxyDecision::Direct { .. }
        ));
        assert!(matches!(
            resolve_proxy_decision(&dir, "::ffff:223.5.5.5", 443).await,
            ProxyDecision::Direct { .. }
        ));
        match resolve_proxy_decision(&dir, "::ffff:1.1.1.1", 443).await {
            ProxyDecision::Peer(t) => {
                assert_eq!(t.dst_node_id, exit_id);
                assert!(t.via_exit_node);
                assert_eq!(t.remote_host, "1.1.1.1");
            }
            other => panic!("expected ExitNode peer for ::ffff:1.1.1.1, got {other:?}"),
        }
        // Force-exit overseas domains route directly to ExitNode without domestic DNS bypass!
        match resolve_proxy_decision(&dir, "github.com", 443).await {
            ProxyDecision::Peer(t) => {
                assert_eq!(t.dst_node_id, exit_id);
                assert!(t.via_exit_node);
                assert_eq!(t.remote_host, "github.com");
            }
            other => panic!("expected ExitNode peer for github.com, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn http_proxy_preserves_buffered_body_and_connect_leftover_and_enforces_limits() {
        let exit_id = NodeKeypair::generate().node_id();
        let dir = Arc::new(RwLock::new(ProxyDirectory::default()));
        dir.write().unwrap().set_exit_config(ProxyExitConfig {
            exit_node_id: Some(exit_id),
            ip_policy: ExitBypassPolicy::default(),
            exclude_domains: vec![],
        });

        // 1. Plain HTTP POST with body in the same TCP write -> body MUST NOT be dropped!
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let received_post = Arc::new(tokio::sync::Mutex::new(Vec::<u8>::new()));
        let received_post_c = received_post.clone();
        let up_task = tokio::spawn(async move {
            let (mut s, _) = upstream_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let mut total = Vec::new();
            loop {
                let n = s.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                total.extend_from_slice(&buf[..n]);
                if total.ends_with(b"payload-body-12345") {
                    break;
                }
            }
            *received_post_c.lock().await = total;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await;
        });

        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let dir_c = dir.clone();
        let p_task = tokio::spawn(async move {
            let (client_tcp, _) = proxy_listener.accept().await.unwrap();
            handle_http_proxy_with_dialer(client_tcp, &dir_c, |_| async {
                Err::<tokio::io::DuplexStream, _>(NodeCoreError::Closed)
            })
            .await
            .unwrap();
        });

        let mut client = TcpStream::connect(proxy_addr).await.unwrap();
        let req = format!(
            "POST http://{upstream_addr}/submit HTTP/1.1\r\nHost: {upstream_addr}\r\nContent-Length: 18\r\n\r\npayload-body-12345"
        );
        client.write_all(req.as_bytes()).await.unwrap();
        let mut resp_buf = vec![0u8; 128];
        let n = client.read(&mut resp_buf).await.unwrap();
        assert!(String::from_utf8_lossy(&resp_buf[..n]).contains("200 OK"));
        drop(client);
        p_task.await.unwrap();
        up_task.await.unwrap();
        let got_post = String::from_utf8_lossy(&received_post.lock().await).to_string();
        assert!(
            got_post.ends_with("\r\n\r\npayload-body-12345"),
            "POST body was lost: {got_post:?}"
        );

        // 2. CONNECT with pipelined post-header bytes -> MUST be forwarded after 200!
        let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_addr = echo_listener.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            let (mut s, _) = echo_listener.accept().await.unwrap();
            let mut b = [0u8; 15];
            s.read_exact(&mut b).await.unwrap();
            s.write_all(&b).await.unwrap();
        });
        let proxy_listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr2 = proxy_listener2.local_addr().unwrap();
        let dir_c2 = dir.clone();
        let p_task2 = tokio::spawn(async move {
            let (client_tcp, _) = proxy_listener2.accept().await.unwrap();
            handle_http_proxy_with_dialer(client_tcp, &dir_c2, |_| async {
                Err::<tokio::io::DuplexStream, _>(NodeCoreError::Closed)
            })
            .await
            .unwrap();
        });
        let mut client2 = TcpStream::connect(proxy_addr2).await.unwrap();
        let conn_req = format!(
            "CONNECT {echo_addr} HTTP/1.1\r\nHost: {echo_addr}\r\n\r\npipelined-bytes"
        );
        client2.write_all(conn_req.as_bytes()).await.unwrap();
        let mut resp2 = Vec::new();
        let mut tmp = [0u8; 128];
        while !resp2.ends_with(b"pipelined-bytes") {
            let n = client2.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            resp2.extend_from_slice(&tmp[..n]);
        }
        assert!(String::from_utf8_lossy(&resp2).starts_with("HTTP/1.1 200 Connection Established"));
        drop(client2);
        p_task2.await.unwrap();
        echo_task.await.unwrap();

        // 3. Oversized headers (>64 KiB) -> rejected with 431!
        let proxy_listener3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr3 = proxy_listener3.local_addr().unwrap();
        let dir_c3 = dir.clone();
        let p_task3 = tokio::spawn(async move {
            let (client_tcp, _) = proxy_listener3.accept().await.unwrap();
            handle_http_proxy_with_dialer(client_tcp, &dir_c3, |_| async {
                Err::<tokio::io::DuplexStream, _>(NodeCoreError::Closed)
            })
            .await
            .unwrap();
        });
        let mut client3 = TcpStream::connect(proxy_addr3).await.unwrap();
        let big = format!(
            "GET http://127.0.0.1/ HTTP/1.1\r\nX-Big: {}\r\n\r\n",
            "A".repeat(HTTP_PROXY_MAX_HEADER_BYTES + 1024)
        );
        let _ = client3.write_all(big.as_bytes()).await;
        let mut resp3 = vec![0u8; 128];
        let n3 = client3.read(&mut resp3).await.unwrap();
        assert!(
            String::from_utf8_lossy(&resp3[..n3]).contains("431"),
            "expected 431 response, got {:?}",
            String::from_utf8_lossy(&resp3[..n3])
        );
        p_task3.await.unwrap();
    }
}

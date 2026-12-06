//! Zero-HoL encrypted UDP datagram tunneling over `PeerLink Ch1` (`Channel::RealtimeExt`).
//!
//! Serves two critical roles on one clean, low-overhead framing layer:
//! 1. **Zero-HoL 60fps Remote Desktop Streaming** across WAN without TUN (`mode = 1`, zero extra RTT):
//!    - Both `astmora-node viewer` (native GPU) and local Web `ws_bridge` talk to a local loopback
//!      UDP socket bridged straight over Noise-encrypted `PeerLink Ch1` (with Relay head-start,
//!      automatic `Relay -> Direct` hot-upgrade, and `Direct -> Relay` failover).
//! 2. **Zero-Trust UDP Port Forwarding** (`PortProtocol::Udp`):
//!    - Loopback targets use `mode = 1` directly; arbitrary Connector LAN targets (`host:port`)
//!      bind a short `flow_id` over `Ch2` (`StreamKind::PortForward { proto: Udp }`) and pump
//!      all UDP datagrams over `Ch1` (`mode = 2`) with zero KCP head-of-line blocking.

use astmora_identity::{Capability, EffectivePermissions, PortProtocol};
use astmora_p2p::{PeerLink, StreamHeader, StreamKind, read_framed_json, write_framed_json};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

const MAGIC_0: u8 = 0x4D; // 'M'
const MAGIC_1: u8 = 0x55; // 'U'
pub const CH1_UDP_HEADER_LEN: usize = 8;
pub const MODE_LOOPBACK_PORT: u8 = 1;
pub const MODE_BOUND_FLOW: u8 = 2;
const MAX_UPSTREAM_FLOWS_PER_LINK: usize = 64;
const UPSTREAM_FLOW_IDLE_TTL: Duration = Duration::from_secs(180);
const CH1_UDP_RCVBUF_BYTES: usize = 8 * 1024 * 1024;
const CH1_UDP_SNDBUF_BYTES: usize = 4 * 1024 * 1024;
const CH1_UDP_BATCH_MAX: usize = 32;

async fn send_connected_fast(sock: &UdpSocket, payload: &[u8]) -> std::io::Result<usize> {
    match sock.try_send(payload) {
        Ok(n) => Ok(n),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => sock.send(payload).await,
        Err(e) => Err(e),
    }
}

async fn send_to_fast(
    sock: &UdpSocket,
    payload: &[u8],
    dst: SocketAddr,
) -> std::io::Result<usize> {
    match sock.try_send_to(payload, dst) {
        Ok(n) => Ok(n),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => sock.send_to(payload, dst).await,
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "windows")]
fn disable_windows_udp_connreset(sock: &std::net::UdpSocket) {
    use std::os::windows::io::AsRawSocket;
    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAIoctl(
            s: usize,
            dw_io_control_code: u32,
            lpv_in_buffer: *const std::ffi::c_void,
            cb_in_buffer: u32,
            lpv_out_buffer: *mut std::ffi::c_void,
            cb_out_buffer: u32,
            lpcb_bytes_returned: *mut u32,
            lp_overlapped: *mut std::ffi::c_void,
            lp_completion_routine: *mut std::ffi::c_void,
        ) -> i32;
    }
    let mut enable: u32 = 0;
    let mut bytes_returned: u32 = 0;
    unsafe {
        let _ = WSAIoctl(
            sock.as_raw_socket() as usize,
            SIO_UDP_CONNRESET,
            (&mut enable as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}

/// Cross-platform high-throughput UDP socket bind (8 MiB rx / 4 MiB tx) so 60fps H.264 IDR bursts
/// never overflow Windows' 64 KiB or Linux/Android's 208 KiB default loopback UDP buffers.
async fn bind_high_throughput_udp(bind_addr: SocketAddr) -> std::io::Result<UdpSocket> {
    let domain = socket2::Domain::for_address(bind_addr);
    let sock = socket2::Socket::new(domain, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    let _ = sock.set_recv_buffer_size(CH1_UDP_RCVBUF_BYTES);
    let _ = sock.set_send_buffer_size(CH1_UDP_SNDBUF_BYTES);
    sock.set_nonblocking(true)?;
    sock.bind(&bind_addr.into())?;
    let std_sock: std::net::UdpSocket = sock.into();
    #[cfg(target_os = "windows")]
    disable_windows_udp_connreset(&std_sock);
    UdpSocket::from_std(std_sock)
}

/// Decoded 8-byte `Ch1` UDP datagram envelope header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ch1UdpHeader {
    pub mode: u8,
    pub flags: u8,
    pub target_id: u16,
    pub client_tag: u16,
}

impl Ch1UdpHeader {
    pub fn encode(self, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(CH1_UDP_HEADER_LEN + payload.len());
        self.encode_into(payload, &mut out);
        out
    }

    pub fn encode_into(self, payload: &[u8], out: &mut Vec<u8>) {
        out.clear();
        out.reserve(CH1_UDP_HEADER_LEN + payload.len());
        out.push(MAGIC_0);
        out.push(MAGIC_1);
        out.push(self.mode);
        out.push(self.flags);
        out.extend_from_slice(&self.target_id.to_be_bytes());
        out.extend_from_slice(&self.client_tag.to_be_bytes());
        out.extend_from_slice(payload);
    }

    pub fn decode(packet: &[u8]) -> Option<(Self, &[u8])> {
        if packet.len() < CH1_UDP_HEADER_LEN || packet[0] != MAGIC_0 || packet[1] != MAGIC_1 {
            return None;
        }
        let mode = packet[2];
        if mode != MODE_LOOPBACK_PORT && mode != MODE_BOUND_FLOW {
            return None;
        }
        let flags = packet[3];
        let target_id = u16::from_be_bytes([packet[4], packet[5]]);
        let client_tag = u16::from_be_bytes([packet[6], packet[7]]);
        Some((
            Self {
                mode,
                flags,
                target_id,
                client_tag,
            },
            &packet[CH1_UDP_HEADER_LEN..],
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UdpFlowBindReply {
    pub ok: bool,
    pub flow_id: u16,
    #[serde(default)]
    pub error: Option<String>,
}

/// Per-`PeerLink` registry of Connector-bound UDP flows (`flow_id -> target SocketAddr`).
#[derive(Default)]
pub struct InboundUdpFlowRegistry {
    inner: Mutex<FlowRegistryInner>,
}

#[derive(Default)]
struct FlowRegistryInner {
    next_id: u16,
    flows: HashMap<u16, SocketAddr>,
}

impl InboundUdpFlowRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub async fn register(&self, target: SocketAddr) -> Option<u16> {
        let mut g = self.inner.lock().await;
        if g.flows.len() >= MAX_UPSTREAM_FLOWS_PER_LINK {
            return None;
        }
        for _ in 0..=u16::MAX {
            g.next_id = g.next_id.wrapping_add(1);
            if g.next_id == 0 {
                g.next_id = 1;
            }
            if !g.flows.contains_key(&g.next_id) {
                let id = g.next_id;
                g.flows.insert(id, target);
                return Some(id);
            }
        }
        None
    }

    pub async fn resolve(&self, flow_id: u16) -> Option<SocketAddr> {
        self.inner.lock().await.flows.get(&flow_id).copied()
    }

    pub async fn remove(&self, flow_id: u16) {
        self.inner.lock().await.flows.remove(&flow_id);
    }
}

/// Handles a `Ch2` `StreamKind::PortForward { host, proto: Udp, port }` control lease stream:
/// binds a `flow_id` in `registry` so all subsequent UDP datagrams travel over zero-HoL `Ch1`,
/// and keeps the binding alive until the control stream closes.
pub async fn handle_inbound_udp_flow_lease<S>(
    stream: S,
    host: String,
    port: u16,
    registry: Arc<InboundUdpFlowRegistry>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    handle_inbound_udp_flow_lease_with_policy(stream, host, port, registry, false).await;
}

/// Policy-aware variant of [`handle_inbound_udp_flow_lease`]. When `block_forbidden_exit` is
/// `true` (exit-node proxy mode), resolves destination IP(s) and rejects any target matching
/// [`crate::exit_network::is_forbidden_proxy_exit_ip`] to prevent UDP SSRF into loopback,
/// LAN, link-local, metadata, or overlay ranges.
pub async fn handle_inbound_udp_flow_lease_with_policy<S>(
    mut stream: S,
    host: String,
    port: u16,
    registry: Arc<InboundUdpFlowRegistry>,
    block_forbidden_exit: bool,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let resolved: Vec<SocketAddr> = match tokio::net::lookup_host((host.as_str(), port)).await {
        Ok(addrs) => addrs.collect(),
        Err(e) => {
            let _ = write_framed_json(
                &mut stream,
                &UdpFlowBindReply {
                    ok: false,
                    flow_id: 0,
                    error: Some(format!("DNS resolve {host}:{port} failed: {e}")),
                },
            )
            .await;
            return;
        }
    };
    if resolved.is_empty() {
        let _ = write_framed_json(
            &mut stream,
            &UdpFlowBindReply {
                ok: false,
                flow_id: 0,
                error: Some(format!("no address resolved for {host}:{port}")),
            },
        )
        .await;
        return;
    }
    if block_forbidden_exit
        && let Some(bad) = resolved
            .iter()
            .find(|addr| crate::exit_network::is_forbidden_proxy_exit_ip(addr.ip()))
    {
        warn!(
            %host,
            port,
            blocked_ip = %bad.ip(),
            "blocked forbidden UDP exit destination IP"
        );
        let _ = write_framed_json(
            &mut stream,
            &UdpFlowBindReply {
                ok: false,
                flow_id: 0,
                error: Some(format!(
                    "exit proxy blocked forbidden destination IP {}",
                    bad.ip()
                )),
            },
        )
        .await;
        return;
    }
    let target_addr = resolved[0];

    let Some(flow_id) = registry.register(target_addr).await else {
        let _ = write_framed_json(
            &mut stream,
            &UdpFlowBindReply {
                ok: false,
                flow_id: 0,
                error: Some("UDP flow table full on remote node".into()),
            },
        )
        .await;
        return;
    };

    if write_framed_json(
        &mut stream,
        &UdpFlowBindReply {
            ok: true,
            flow_id,
            error: None,
        },
    )
    .await
    .is_err()
    {
        registry.remove(flow_id).await;
        return;
    }

    // Hold the flow registration until the initiator closes the control stream.
    let mut drain = [0u8; 64];
    loop {
        match tokio::io::AsyncReadExt::read(&mut stream, &mut drain).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
    registry.remove(flow_id).await;
}

/// Checks whether a loopback UDP port on this node may be accessed over `Ch1`.
pub fn is_loopback_udp_allowed(
    permissions: &EffectivePermissions,
    local_stream_port: Option<u16>,
    port: u16,
) -> bool {
    if permissions.allows_target("127.0.0.1", PortProtocol::Udp, port) {
        return true;
    }
    if permissions.allowed_targets.is_empty()
        && permissions.caps.contains(Capability::PortForward)
    {
        return true;
    }
    // Allow built-in 60fps streaming UDP ports (primary + secondary + Android virtual displays).
    if permissions.caps.contains(Capability::Observe)
        && let Some(base) = local_stream_port
        && base != 0
        && (base..=base.saturating_add(8)).contains(&port)
    {
        return true;
    }
    false
}

struct UpstreamEntry {
    socket: Arc<UdpSocket>,
    last_active: Instant,
    task: JoinHandle<()>,
}

/// Spawns the remote-side `PeerLink Ch1` datagram dispatcher for one accepted `PeerLink`.
/// Each `(mode, target_id, client_tag)` gets a dedicated connected UDP socket to the authorized
/// local/LAN destination, pumping return datagrams straight back over `PeerLink Ch1`.
pub fn spawn_inbound_ch1_udp_dispatcher(
    link: Arc<PeerLink>,
    permissions: EffectivePermissions,
    local_stream_port: Option<u16>,
    flows: Arc<InboundUdpFlowRegistry>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut upstreams: HashMap<(u8, u16, u16), UpstreamEntry> = HashMap::new();
        let mut last_gc = Instant::now();
        let mut batch = Vec::with_capacity(CH1_UDP_BATCH_MAX);

        while link.recv_ext_batch(&mut batch, CH1_UDP_BATCH_MAX).await {
            let now = Instant::now();
            for raw in batch.drain(..) {
                let Some((hdr, payload)) = Ch1UdpHeader::decode(&raw) else {
                    continue;
                };
                let key = (hdr.mode, hdr.target_id, hdr.client_tag);

                if let Some(entry) = upstreams.get_mut(&key) {
                    entry.last_active = now;
                    let _ = send_connected_fast(&entry.socket, payload).await;
                } else {
                    // Authorize destination before opening any upstream UDP socket.
                    let target_addr = match hdr.mode {
                        MODE_LOOPBACK_PORT => {
                            if !is_loopback_udp_allowed(
                                &permissions,
                                local_stream_port,
                                hdr.target_id,
                            ) {
                                warn!(
                                    port = hdr.target_id,
                                    "blocked unauthorized Ch1 loopback UDP datagram"
                                );
                                continue;
                            }
                            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), hdr.target_id)
                        }
                        MODE_BOUND_FLOW => match flows.resolve(hdr.target_id).await {
                            Some(addr) => addr,
                            None => continue,
                        },
                        _ => continue,
                    };

                    // Periodic / capacity GC before inserting a new upstream socket.
                    if upstreams.len() >= MAX_UPSTREAM_FLOWS_PER_LINK
                        || now.duration_since(last_gc) > Duration::from_secs(30)
                    {
                        last_gc = now;
                        upstreams.retain(|_, v| {
                            let keep = now.duration_since(v.last_active) < UPSTREAM_FLOW_IDLE_TTL;
                            if !keep {
                                v.task.abort();
                            }
                            keep
                        });
                        if upstreams.len() >= MAX_UPSTREAM_FLOWS_PER_LINK {
                            if let Some(oldest_key) = upstreams
                                .iter()
                                .min_by_key(|(_, v)| v.last_active)
                                .map(|(k, _)| *k)
                            {
                                if let Some(evicted) = upstreams.remove(&oldest_key) {
                                    evicted.task.abort();
                                }
                            }
                        }
                    }

                    let bind_addr: SocketAddr = if target_addr.is_ipv4() {
                        if target_addr.ip().is_loopback() {
                            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
                        } else {
                            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
                        }
                    } else {
                        "[::]:0".parse().unwrap()
                    };
                    let Ok(sock) = bind_high_throughput_udp(bind_addr).await else {
                        continue;
                    };
                    if sock.connect(target_addr).await.is_err() {
                        continue;
                    }
                    let sock = Arc::new(sock);
                    let _ = send_connected_fast(&sock, payload).await;

                    let rx_sock = sock.clone();
                    let rx_link = link.clone();
                    let resp_hdr = hdr;
                    let task = tokio::spawn(async move {
                        let mut buf = vec![0u8; 65_535];
                        let mut wrapped = Vec::with_capacity(2048);
                        'outer: loop {
                            match rx_sock.recv(&mut buf).await {
                                Ok(n) if n > 0 => {
                                    resp_hdr.encode_into(&buf[..n], &mut wrapped);
                                    if rx_link.send_ext_datagram(&wrapped).await.is_err() {
                                        break 'outer;
                                    }
                                    for _ in 1..CH1_UDP_BATCH_MAX {
                                        match rx_sock.try_recv(&mut buf) {
                                            Ok(m) if m > 0 => {
                                                resp_hdr.encode_into(&buf[..m], &mut wrapped);
                                                if rx_link.send_ext_datagram(&wrapped).await.is_err()
                                                {
                                                    break 'outer;
                                                }
                                            }
                                            Ok(_) => {}
                                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                                break;
                                            }
                                            Err(e)
                                                if e.kind()
                                                    == std::io::ErrorKind::ConnectionReset =>
                                            {
                                                continue;
                                            }
                                            Err(_) => break 'outer,
                                        }
                                    }
                                }
                                Ok(_) => {}
                                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                                    continue
                                }
                                Err(_) => break,
                            }
                        }
                    });
                    debug!(
                        mode = hdr.mode,
                        target = %target_addr,
                        client_tag = hdr.client_tag,
                        "opened Ch1 UDP upstream socket"
                    );
                    upstreams.insert(
                        key,
                        UpstreamEntry {
                            socket: sock,
                            last_active: now,
                            task,
                        },
                    );
                }
            }
        }

        for (_, entry) in upstreams {
            entry.task.abort();
        }
    })
}

/// Live traffic statistics for a [`LocalCh1UdpTunnel`].
#[derive(Default)]
pub struct UdpTunnelStats {
    pub bytes_tx: AtomicU64,
    pub bytes_rx: AtomicU64,
    pub packets_tx: AtomicU64,
    pub packets_rx: AtomicU64,
}

/// Local loopback/LAN UDP socket transparently bridged over `PeerLink Ch1` (`Channel::RealtimeExt`).
pub struct LocalCh1UdpTunnel {
    local_addr: SocketAddr,
    stats: Arc<UdpTunnelStats>,
    stopped: Arc<AtomicBool>,
    tasks: Vec<JoinHandle<()>>,
    link: Arc<PeerLink>,
    close_link_on_drop: bool,
}

impl LocalCh1UdpTunnel {
    /// Opens a zero-extra-RTT `Ch1` UDP bridge targeting `127.0.0.1:<remote_port>` on the peer
    /// (ideal for 60fps streaming ports `16890..=16898` and loopback UDP services).
    pub async fn start_loopback(
        link: Arc<PeerLink>,
        listen_addr: SocketAddr,
        remote_port: u16,
        idle_timeout: Option<Duration>,
        close_link_on_drop: bool,
    ) -> std::io::Result<Self> {
        Self::start_inner(
            link,
            listen_addr,
            MODE_LOOPBACK_PORT,
            remote_port,
            idle_timeout,
            close_link_on_drop,
            None,
        )
        .await
    }

    /// Opens a Connector-bound `Ch1` UDP bridge targeting arbitrary `remote_host:remote_port`
    /// reachable from the peer node (binds a `flow_id` via `Ch2`, pumps all packets over `Ch1`).
    pub async fn start_connector_flow(
        link: Arc<PeerLink>,
        listen_addr: SocketAddr,
        remote_host: String,
        remote_port: u16,
        idle_timeout: Option<Duration>,
        close_link_on_drop: bool,
    ) -> Result<Self, String> {
        // Loopback targets take the zero-extra-RTT fast path directly!
        if matches!(remote_host.as_str(), "127.0.0.1" | "localhost" | "::1") {
            return Self::start_loopback(
                link,
                listen_addr,
                remote_port,
                idle_timeout,
                close_link_on_drop,
            )
            .await
            .map_err(|e| e.to_string());
        }

        let hdr = StreamHeader {
            stream: StreamKind::PortForward {
                host: remote_host,
                proto: PortProtocol::Udp,
                port: remote_port,
            },
        };
        let mut lease_stream = link.open_stream(hdr).await.map_err(|e| e.to_string())?;
        let reply: UdpFlowBindReply = read_framed_json(&mut lease_stream)
            .await
            .map_err(|e| format!("UDP flow bind handshake failed: {e}"))?;
        if !reply.ok || reply.flow_id == 0 {
            return Err(reply
                .error
                .unwrap_or_else(|| "remote node rejected UDP flow binding".into()));
        }

        let lease_task = tokio::spawn(async move {
            let mut buf = [0u8; 32];
            while let Ok(n) = tokio::io::AsyncReadExt::read(&mut lease_stream, &mut buf).await {
                if n == 0 {
                    break;
                }
            }
        });

        Self::start_inner(
            link,
            listen_addr,
            MODE_BOUND_FLOW,
            reply.flow_id,
            idle_timeout,
            close_link_on_drop,
            Some(lease_task),
        )
        .await
        .map_err(|e| e.to_string())
    }

    async fn start_inner(
        link: Arc<PeerLink>,
        listen_addr: SocketAddr,
        mode: u8,
        target_id: u16,
        idle_timeout: Option<Duration>,
        close_link_on_drop: bool,
        lease_task: Option<JoinHandle<()>>,
    ) -> std::io::Result<Self> {
        let sock = Arc::new(bind_high_throughput_udp(listen_addr).await?);
        let local_addr = sock.local_addr()?;
        let stats = Arc::new(UdpTunnelStats::default());
        let stopped = Arc::new(AtomicBool::new(false));
        let clients: Arc<RwLock<ClientTable>> = Arc::new(RwLock::new(ClientTable::default()));
        let started_at = Instant::now();
        let last_activity_ms = Arc::new(AtomicU64::new(0));

        // Local UDP -> PeerLink Ch1
        let tx_sock = sock.clone();
        let tx_link = link.clone();
        let tx_clients = clients.clone();
        let tx_stats = stats.clone();
        let tx_stopped = stopped.clone();
        let tx_activity = last_activity_ms.clone();
        let tx_task = tokio::spawn(async move {
            let mut buf = vec![0u8; 65_535];
            let mut wrapped = Vec::with_capacity(2048);
            let mut cached_client: Option<(SocketAddr, u16)> = None;
            let poll_step = idle_timeout
                .map(|d| d.min(Duration::from_secs(5)))
                .unwrap_or(Duration::from_secs(30));
            loop {
                if tx_stopped.load(Ordering::Relaxed) || tx_link.is_closed() {
                    break;
                }
                let recv_res = if let Some(idle) = idle_timeout {
                    match tokio::time::timeout(poll_step, tx_sock.recv_from(&mut buf)).await {
                        Ok(r) => r,
                        Err(_) => {
                            let now_ms = started_at.elapsed().as_millis() as u64;
                            let last_ms = tx_activity.load(Ordering::Relaxed);
                            if now_ms.saturating_sub(last_ms) >= idle.as_millis() as u64 {
                                tx_stopped.store(true, Ordering::Release);
                                if close_link_on_drop {
                                    tx_link.close().await;
                                }
                                break;
                            }
                            continue;
                        }
                    }
                } else {
                    tx_sock.recv_from(&mut buf).await
                };
                let (n, from) = match recv_res {
                    Ok(pair) => pair,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionRefused
                                | std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::Interrupted
                                | std::io::ErrorKind::WouldBlock
                        ) || matches!(
                            e.raw_os_error(),
                            Some(10040 | 10051 | 10052 | 10054 | 10061 | 10064 | 10065)
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                };
                let mut first = Some((n, from));
                let mut sent_bytes = 0u64;
                let mut sent_pkts = 0u64;
                let mut broken = false;
                for i in 0..CH1_UDP_BATCH_MAX {
                    let (pkt_len, pkt_from) = if let Some(pair) = first.take() {
                        pair
                    } else if i > 0 {
                        match tx_sock.try_recv_from(&mut buf) {
                            Ok(pair) => pair,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => break,
                        }
                    } else {
                        break;
                    };
                    let tag = if let Some((ca, ct)) = cached_client
                        && ca == pkt_from
                    {
                        ct
                    } else {
                        let t = tx_clients.write().unwrap().tag_for(pkt_from);
                        cached_client = Some((pkt_from, t));
                        t
                    };
                    let hdr = Ch1UdpHeader {
                        mode,
                        flags: 0,
                        target_id,
                        client_tag: tag,
                    };
                    hdr.encode_into(&buf[..pkt_len], &mut wrapped);
                    if tx_link.send_ext_datagram(&wrapped).await.is_err() {
                        broken = true;
                        break;
                    }
                    sent_bytes += pkt_len as u64;
                    sent_pkts += 1;
                }
                if sent_pkts > 0 {
                    tx_activity.store(started_at.elapsed().as_millis() as u64, Ordering::Relaxed);
                    tx_stats.bytes_tx.fetch_add(sent_bytes, Ordering::Relaxed);
                    tx_stats.packets_tx.fetch_add(sent_pkts, Ordering::Relaxed);
                }
                if broken {
                    break;
                }
            }
        });

        // PeerLink Ch1 -> Local UDP
        let rx_sock = sock.clone();
        let rx_link = link.clone();
        let rx_clients = clients.clone();
        let rx_stats = stats.clone();
        let rx_stopped = stopped.clone();
        let rx_activity = last_activity_ms;
        let rx_task = tokio::spawn(async move {
            let mut cached_dst: Option<(u16, SocketAddr)> = None;
            let mut batch = Vec::with_capacity(CH1_UDP_BATCH_MAX);
            while rx_link.recv_ext_batch(&mut batch, CH1_UDP_BATCH_MAX).await {
                if rx_stopped.load(Ordering::Relaxed) {
                    break;
                }
                let mut rx_bytes = 0u64;
                let mut rx_pkts = 0u64;
                for raw in batch.drain(..) {
                    let Some((hdr, payload)) = Ch1UdpHeader::decode(&raw) else {
                        continue;
                    };
                    if hdr.mode != mode || hdr.target_id != target_id {
                        continue;
                    }
                    let dst = if let Some((ct, addr)) = cached_dst
                        && ct == hdr.client_tag
                    {
                        Some(addr)
                    } else {
                        let resolved = rx_clients.read().unwrap().addr_for(hdr.client_tag);
                        if let Some(addr) = resolved {
                            cached_dst = Some((hdr.client_tag, addr));
                        }
                        resolved
                    };
                    if let Some(client_addr) = dst {
                        if send_to_fast(&rx_sock, payload, client_addr).await.is_ok() {
                            rx_bytes += payload.len() as u64;
                            rx_pkts += 1;
                        }
                    }
                }
                if rx_pkts > 0 {
                    rx_activity.store(started_at.elapsed().as_millis() as u64, Ordering::Relaxed);
                    rx_stats.bytes_rx.fetch_add(rx_bytes, Ordering::Relaxed);
                    rx_stats.packets_rx.fetch_add(rx_pkts, Ordering::Relaxed);
                }
            }
        });

        let mut tasks = vec![tx_task, rx_task];
        if let Some(lt) = lease_task {
            tasks.push(lt);
        }

        Ok(Self {
            local_addr,
            stats,
            stopped,
            tasks,
            link,
            close_link_on_drop,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn stats(&self) -> Arc<UdpTunnelStats> {
        self.stats.clone()
    }

    pub fn link(&self) -> &Arc<PeerLink> {
        &self.link
    }

    /// Detaches the tunnel so it lives in the background until idle timeout or `PeerLink` closes
    /// (used for spawned native GPU viewer child processes).
    pub fn detach(mut self) -> SocketAddr {
        let addr = self.local_addr;
        self.tasks.clear();
        self.close_link_on_drop = false;
        addr
    }

    pub async fn stop(mut self) {
        self.stopped.store(true, Ordering::Release);
        for t in self.tasks.drain(..) {
            t.abort();
        }
        if self.close_link_on_drop {
            self.link.close().await;
        }
    }
}

impl Drop for LocalCh1UdpTunnel {
    fn drop(&mut self) {
        if self.tasks.is_empty() {
            return;
        }
        self.stopped.store(true, Ordering::Release);
        for t in self.tasks.drain(..) {
            t.abort();
        }
        if self.close_link_on_drop {
            let link = self.link.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    link.close().await;
                });
            }
        }
    }
}

#[derive(Default)]
struct ClientTable {
    next_tag: u16,
    by_addr: HashMap<SocketAddr, (u16, Instant)>,
    by_tag: HashMap<u16, SocketAddr>,
}

impl ClientTable {
    fn tag_for(&mut self, addr: SocketAddr) -> u16 {
        let now = Instant::now();
        if let Some((tag, last)) = self.by_addr.get_mut(&addr) {
            *last = now;
            return *tag;
        }
        if self.by_addr.len() >= 64 {
            let expired: Vec<(SocketAddr, u16)> = self
                .by_addr
                .iter()
                .filter(|(_, (_, t))| now.duration_since(*t) > Duration::from_secs(120))
                .map(|(a, (tag, _))| (*a, *tag))
                .collect();
            for (a, t) in expired {
                self.by_addr.remove(&a);
                self.by_tag.remove(&t);
            }
        }
        self.next_tag = self.next_tag.wrapping_add(1).max(1);
        let tag = self.next_tag;
        if let Some(old_addr) = self.by_tag.insert(tag, addr) {
            self.by_addr.remove(&old_addr);
        }
        self.by_addr.insert(addr, (tag, now));
        tag
    }

    fn addr_for(&self, tag: u16) -> Option<SocketAddr> {
        self.by_tag.get(&tag).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use astmora_identity::{CapabilitySet, TargetRule};

    #[test]
    fn ch1_udp_header_roundtrip_and_rejection() {
        let hdr = Ch1UdpHeader {
            mode: MODE_LOOPBACK_PORT,
            flags: 0,
            target_id: 16890,
            client_tag: 7,
        };
        let pkt = hdr.encode(b"hello-video-shard");
        let (dec, body) = Ch1UdpHeader::decode(&pkt).expect("valid header");
        assert_eq!(dec, hdr);
        assert_eq!(body, b"hello-video-shard");

        assert!(Ch1UdpHeader::decode(b"short").is_none());
        assert!(Ch1UdpHeader::decode(&[0x00, 0x00, 1, 0, 0, 1, 0, 1]).is_none());
        assert!(Ch1UdpHeader::decode(&[MAGIC_0, MAGIC_1, 9, 0, 0, 1, 0, 1]).is_none());
    }

    #[test]
    fn loopback_udp_authorization_respects_stream_ports_and_target_rules() {
        let observe_only = EffectivePermissions {
            caps: CapabilitySet::from_iter([Capability::Observe]),
            allowed_targets: vec![],
            allowed_actions: None,
            virtual_display_only: false,
        };
        assert!(is_loopback_udp_allowed(&observe_only, Some(16890), 16890));
        assert!(is_loopback_udp_allowed(&observe_only, Some(16890), 16894));
        assert!(!is_loopback_udp_allowed(&observe_only, Some(16890), 53));
        assert!(!is_loopback_udp_allowed(&observe_only, None, 16890));

        let strict_rule = EffectivePermissions {
            caps: CapabilitySet::from_iter([Capability::PortForward]),
            allowed_targets: vec![TargetRule::local_port(PortProtocol::Udp, 51820).unwrap()],
            allowed_actions: None,
            virtual_display_only: false,
        };
        assert!(is_loopback_udp_allowed(&strict_rule, None, 51820));
        assert!(!is_loopback_udp_allowed(&strict_rule, None, 51821));
    }

    #[tokio::test]
    async fn udp_flow_lease_with_policy_blocks_forbidden_exit_targets() {
        let registry = InboundUdpFlowRegistry::new();

        for forbidden_host in ["127.0.0.1", "192.168.1.1", "169.254.169.254", "::ffff:127.0.0.1"] {
            let (mut client, server) = tokio::io::duplex(512);
            let reg = registry.clone();
            let host = forbidden_host.to_string();
            let task = tokio::spawn(async move {
                handle_inbound_udp_flow_lease_with_policy(server, host, 53, reg, true).await;
            });
            let reply: UdpFlowBindReply = read_framed_json(&mut client).await.unwrap();
            assert!(!reply.ok, "expected {forbidden_host} to be rejected in exit mode");
            assert_eq!(reply.flow_id, 0);
            assert!(
                reply
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("forbidden destination IP")),
                "unexpected error for {forbidden_host}: {:?}",
                reply.error
            );
            task.await.unwrap();
        }

        // Public IP is allowed in exit mode.
        let (mut client, server) = tokio::io::duplex(512);
        let reg = registry.clone();
        let task = tokio::spawn(async move {
            handle_inbound_udp_flow_lease_with_policy(server, "1.1.1.1".into(), 53, reg, true)
                .await;
        });
        let reply: UdpFlowBindReply = read_framed_json(&mut client).await.unwrap();
        assert!(reply.ok);
        assert_ne!(reply.flow_id, 0);
        assert_eq!(
            registry.resolve(reply.flow_id).await,
            Some("1.1.1.1:53".parse().unwrap())
        );
        drop(client);
        task.await.unwrap();
        assert_eq!(registry.resolve(reply.flow_id).await, None);

        // Non-exit connector mode (block_forbidden_exit = false) still permits LAN/loopback targets.
        let (mut client2, server2) = tokio::io::duplex(512);
        let reg2 = registry.clone();
        let task2 = tokio::spawn(async move {
            handle_inbound_udp_flow_lease(server2, "192.168.1.10".into(), 53, reg2).await;
        });
        let reply2: UdpFlowBindReply = read_framed_json(&mut client2).await.unwrap();
        assert!(reply2.ok);
        drop(client2);
        task2.await.unwrap();
    }
}

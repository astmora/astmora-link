//! Userspace IPv4 TCP (`smoltcp`) + UDP direct-bypass engine for mobile TUN interfaces.
//!
//! Android's `VpnService.Builder` enforces a ~450-route Binder IPC ceiling, so only the largest
//! ~426 `geoip:cn` CIDRs (~85% of China IPv4 space) can be excluded via kernel `excludeRoute()`.
//! The remaining ~5,791 smaller domestic CIDRs (`/15`–`/24`, including Tencent Cloud `119.29/16`,
//! Meituan `103.37.144/20`, `101.236/16`, etc.) still enter the TUN file descriptor.
//!
//! Because Android's `AstmoraVpnService` excludes the app itself via
//! `addDisallowedApplication(getPackageName())`, any TCP/UDP socket opened inside this process
//! traverses the phone's physical Wi-Fi / 5G interface directly without looping back into TUN.
//! `DirectBypassStack` intercepts those bypassed domestic packets at L3, terminates TCP cleanly
//! with `smoltcp` (full RFC windowing, backpressure, half-close, RST on connect failure) and
//! forwards UDP (including QUIC/HTTP3) via full-cone per-source-port NAT — delivering 100%
//! coverage across all 6,217 `geoip:cn` CIDRs and custom `exclude_routes` with zero exit detour.

use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpListenEndpoint};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tracing::{debug, trace, warn};

const INGRESS_QUEUE_CAP: usize = 1024;
const MAX_TCP_FLOWS: usize = 1024;
const MAX_UDP_FLOWS: usize = 512;
const TCP_SOCKET_BUF_BYTES: usize = 128 * 1024;
const TCP_FLOW_CHANNEL_CAP: usize = 32;
const TCP_CHUNK_BYTES: usize = 16 * 1024;
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_IDLE_PRUNE_SECS: u64 = 180;
const UDP_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_UDP_REPLY_PAYLOAD: usize = 16 * 1024;

static NEXT_IPV4_ID: AtomicU16 = AtomicU16::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct TcpTuple {
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct TcpFlow {
    tuple: TcpTuple,
    to_up_tx: Option<mpsc::Sender<Vec<u8>>>,
    from_up_rx: Option<mpsc::Receiver<Vec<u8>>>,
    pending_tx: Vec<u8>,
    pending_tx_off: usize,
    remote_eof: bool,
    last_active: Instant,
    _upstream_task: AbortOnDrop,
}

struct UdpFlow {
    sock: Arc<UdpSocket>,
    last_active: Instant,
    _task: AbortOnDrop,
}

/// Handle to the running userspace direct-bypass actor.
pub struct DirectBypassStack {
    pkt_tx: mpsc::Sender<Vec<u8>>,
    task: JoinHandle<()>,
}

impl DirectBypassStack {
    pub fn start(mtu: u16, tun_reply_tx: mpsc::Sender<Vec<u8>>) -> Self {
        let (pkt_tx, pkt_rx) = mpsc::channel(INGRESS_QUEUE_CAP);
        let eff_mtu = mtu.max(576) as usize;
        let task = tokio::spawn(run_direct_bypass_actor(eff_mtu, pkt_rx, tun_reply_tx));
        Self { pkt_tx, task }
    }

    /// Enqueues a raw IPv4 packet from TUN for local physical-interface direct forwarding.
    /// Never blocks the caller (`TunRouter` egress loop).
    pub fn handle_packet(&self, pkt: Vec<u8>) {
        if let Err(e) = self.pkt_tx.try_send(pkt) {
            trace!("direct bypass ingress queue full/closed, dropping packet: {e}");
        }
    }

    pub fn shutdown(&self) {
        self.task.abort();
    }
}

impl Drop for DirectBypassStack {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ── Minimal L3 Virtual Device for smoltcp ───────────────────────────────────

struct VirtualIpDevice {
    mtu: usize,
    rx_queue: VecDeque<Vec<u8>>,
    tx_out: Vec<Vec<u8>>,
}

impl VirtualIpDevice {
    fn new(mtu: usize) -> Self {
        Self {
            mtu,
            rx_queue: VecDeque::with_capacity(64),
            tx_out: Vec::with_capacity(64),
        }
    }
}

struct VirtualRxToken(Vec<u8>);

impl RxToken for VirtualRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct VirtualTxToken<'a>(&'a mut Vec<Vec<u8>>);

impl<'a> TxToken for VirtualTxToken<'a> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        self.0.push(buf);
        res
    }
}

impl Device for VirtualIpDevice {
    type RxToken<'a> = VirtualRxToken where Self: 'a;
    type TxToken<'a> = VirtualTxToken<'a> where Self: 'a;

    fn receive(&mut self, _timestamp: SmolInstant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let pkt = self.rx_queue.pop_front()?;
        Some((VirtualRxToken(pkt), VirtualTxToken(&mut self.tx_out)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(VirtualTxToken(&mut self.tx_out))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

// ── Main Actor Loop ─────────────────────────────────────────────────────────

fn smol_now(epoch: Instant) -> SmolInstant {
    SmolInstant::from_millis(epoch.elapsed().as_millis().min(i64::MAX as u128) as i64)
}

fn random_seed() -> u64 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x517c_c1b7_2722_0a95);
    t ^ ((&t as *const u64 as usize as u64).rotate_left(17))
}

async fn run_direct_bypass_actor(
    mtu: usize,
    mut pkt_rx: mpsc::Receiver<Vec<u8>>,
    tun_reply_tx: mpsc::Sender<Vec<u8>>,
) {
    let epoch = Instant::now();
    let mut dev = VirtualIpDevice::new(mtu);
    let mut iface_cfg = Config::new(HardwareAddress::Ip);
    iface_cfg.random_seed = random_seed();
    let mut iface = Interface::new(iface_cfg, &mut dev, smol_now(epoch));
    iface.set_any_ip(true);
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(IpAddress::v4(0, 0, 0, 1), 0));
    });
    let _ = iface
        .routes_mut()
        .add_default_ipv4_route(Ipv4Addr::new(0, 0, 0, 1));

    let mut sockets = SocketSet::new(vec![]);
    let mut flows: HashMap<SocketHandle, TcpFlow> = HashMap::new();
    let mut tuples: HashMap<TcpTuple, SocketHandle> = HashMap::new();
    let mut udp_flows: HashMap<(Ipv4Addr, u16), UdpFlow> = HashMap::new();

    let (abort_tx, mut abort_rx) = mpsc::unbounded_channel::<SocketHandle>();
    let wake_notify = Arc::new(Notify::new());
    let mut sweep_interval = tokio::time::interval(Duration::from_secs(15));
    sweep_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        let delay = compute_poll_delay(&mut iface, &sockets, epoch, !flows.is_empty());
        tokio::select! {
            biased;
            maybe_pkt = pkt_rx.recv() => {
                let Some(pkt) = maybe_pkt else {
                    break;
                };
                process_ingress_packet(
                    pkt,
                    mtu,
                    epoch,
                    &mut iface,
                    &mut dev,
                    &mut sockets,
                    &mut flows,
                    &mut tuples,
                    &mut udp_flows,
                    &abort_tx,
                    &wake_notify,
                    &tun_reply_tx,
                ).await;
                // Drain a small burst of queued packets without yielding unnecessarily.
                for _ in 0..31 {
                    match pkt_rx.try_recv() {
                        Ok(more) => {
                            process_ingress_packet(
                                more,
                                mtu,
                                epoch,
                                &mut iface,
                                &mut dev,
                                &mut sockets,
                                &mut flows,
                                &mut tuples,
                                &mut udp_flows,
                                &abort_tx,
                                &wake_notify,
                                &tun_reply_tx,
                            ).await;
                        }
                        Err(_) => break,
                    }
                }
                pump_tcp_and_flush(
                    epoch,
                    &mut iface,
                    &mut dev,
                    &mut sockets,
                    &mut flows,
                    &mut tuples,
                    &mut abort_rx,
                    &tun_reply_tx,
                ).await;
            }
            _ = wake_notify.notified() => {
                pump_tcp_and_flush(
                    epoch,
                    &mut iface,
                    &mut dev,
                    &mut sockets,
                    &mut flows,
                    &mut tuples,
                    &mut abort_rx,
                    &tun_reply_tx,
                ).await;
            }
            _ = tokio::time::sleep(delay) => {
                pump_tcp_and_flush(
                    epoch,
                    &mut iface,
                    &mut dev,
                    &mut sockets,
                    &mut flows,
                    &mut tuples,
                    &mut abort_rx,
                    &tun_reply_tx,
                ).await;
            }
            _ = sweep_interval.tick() => {
                prune_idle_udp_flows(&mut udp_flows);
                prune_stale_tcp_flows(&mut sockets, &mut flows, &mut tuples);
            }
        }
    }

    drop(udp_flows);
    drop(flows);
}

fn compute_poll_delay(
    iface: &mut Interface,
    sockets: &SocketSet<'_>,
    epoch: Instant,
    has_tcp_flows: bool,
) -> Duration {
    if !has_tcp_flows {
        return Duration::from_secs(60);
    }
    match iface.poll_delay(smol_now(epoch), sockets) {
        Some(d) => {
            let ms = d.total_millis().clamp(1, 250);
            Duration::from_millis(ms)
        }
        None => Duration::from_millis(250),
    }
}

#[allow(clippy::too_many_arguments)]
async fn process_ingress_packet(
    pkt: Vec<u8>,
    mtu: usize,
    epoch: Instant,
    iface: &mut Interface,
    dev: &mut VirtualIpDevice,
    sockets: &mut SocketSet<'_>,
    flows: &mut HashMap<SocketHandle, TcpFlow>,
    tuples: &mut HashMap<TcpTuple, SocketHandle>,
    udp_flows: &mut HashMap<(Ipv4Addr, u16), UdpFlow>,
    abort_tx: &mpsc::UnboundedSender<SocketHandle>,
    wake_notify: &Arc<Notify>,
    tun_reply_tx: &mpsc::Sender<Vec<u8>>,
) {
    if pkt.len() < 20 || (pkt[0] >> 4) != 4 {
        return;
    }
    let ihl = ((pkt[0] & 0x0f) as usize) * 4;
    if ihl < 20 || pkt.len() < ihl {
        return;
    }
    let total_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total_len < ihl || total_len > pkt.len() {
        return;
    }
    // Non-first IPv4 fragments do not carry an L4 header at `pkt[ihl..]`.
    if (u16::from_be_bytes([pkt[6], pkt[7]]) & 0x1fff) != 0 {
        return;
    }
    let proto = pkt[9];
    let src_ip = Ipv4Addr::new(pkt[12], pkt[13], pkt[14], pkt[15]);
    let dst_ip = Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]);

    match proto {
        6 => {
            // TCP
            if total_len < ihl + 20 {
                return;
            }
            let src_port = u16::from_be_bytes([pkt[ihl], pkt[ihl + 1]]);
            let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
            let flags = pkt[ihl + 13];
            let is_syn_only = (flags & 0x02 != 0) && (flags & 0x10 == 0);
            let tuple = TcpTuple {
                src_ip,
                src_port,
                dst_ip,
                dst_port,
            };

            if is_syn_only {
                // If an old connection on the exact same 4-tuple is lingering in TimeWait / closing
                // states and the OS reuses the ephemeral port, tear down the old slot cleanly first.
                if let Some(&old_h) = tuples.get(&tuple) {
                    let reusable = matches!(
                        sockets.get::<tcp::Socket>(old_h).state(),
                        tcp::State::Closed
                            | tcp::State::TimeWait
                            | tcp::State::Closing
                            | tcp::State::LastAck
                    );
                    if reusable {
                        sockets.get_mut::<tcp::Socket>(old_h).abort();
                        if let Some(old_flow) = flows.remove(&old_h) {
                            tuples.remove(&old_flow.tuple);
                        }
                        sockets.remove(old_h);
                    }
                }
            }

            if is_syn_only && !tuples.contains_key(&tuple) {
                if flows.len() >= MAX_TCP_FLOWS {
                    prune_stale_tcp_flows(sockets, flows, tuples);
                    if flows.len() >= MAX_TCP_FLOWS {
                        evict_oldest_tcp_flow(sockets, flows, tuples);
                    }
                }
                let rx_buf = tcp::SocketBuffer::new(vec![0u8; TCP_SOCKET_BUF_BYTES]);
                let tx_buf = tcp::SocketBuffer::new(vec![0u8; TCP_SOCKET_BUF_BYTES]);
                let mut sock = tcp::Socket::new(rx_buf, tx_buf);
                sock.set_nagle_enabled(false);
                sock.set_ack_delay(Some(smoltcp::time::Duration::from_millis(10)));
                sock.set_timeout(Some(smoltcp::time::Duration::from_secs(60)));
                sock.set_keep_alive(Some(smoltcp::time::Duration::from_secs(30)));
                let listen_ep = IpListenEndpoint {
                    addr: Some(IpAddress::Ipv4(dst_ip)),
                    port: dst_port,
                };
                if let Err(e) = sock.listen(listen_ep) {
                    warn!("direct bypass tcp listen({dst_ip}:{dst_port}) failed: {e:?}");
                    return;
                }
                let handle = sockets.add(sock);
                let (to_up_tx, to_up_rx) = mpsc::channel::<Vec<u8>>(TCP_FLOW_CHANNEL_CAP);
                let (from_up_tx, from_up_rx) = mpsc::channel::<Vec<u8>>(TCP_FLOW_CHANNEL_CAP);

                let upstream_task = spawn_tcp_upstream(
                    handle,
                    tuple,
                    to_up_rx,
                    from_up_tx,
                    abort_tx.clone(),
                    wake_notify.clone(),
                );

                flows.insert(
                    handle,
                    TcpFlow {
                        tuple,
                        to_up_tx: Some(to_up_tx),
                        from_up_rx: Some(from_up_rx),
                        pending_tx: Vec::new(),
                        pending_tx_off: 0,
                        remote_eof: false,
                        last_active: Instant::now(),
                        _upstream_task: AbortOnDrop(upstream_task),
                    },
                );
                tuples.insert(tuple, handle);
            } else if let Some(&h) = tuples.get(&tuple)
                && let Some(flow) = flows.get_mut(&h)
            {
                flow.last_active = Instant::now();
            }

            // Feed one packet and poll immediately so any brand-new Listen socket binds to this
            // exact 4-tuple before any subsequent SYN targeting the same dst_ip:dst_port arrives.
            dev.rx_queue.push_back(pkt[..total_len].to_vec());
            let _ = iface.poll(smol_now(epoch), dev, sockets);
            flush_tx_packets(dev, tun_reply_tx).await;
        }
        17 => {
            // UDP (QUIC/HTTP3, WeChat media, domestic UDP services)
            if total_len < ihl + 8 {
                return;
            }
            let src_port = u16::from_be_bytes([pkt[ihl], pkt[ihl + 1]]);
            let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
            let udp_len = u16::from_be_bytes([pkt[ihl + 4], pkt[ihl + 5]]) as usize;
            if udp_len < 8 || ihl + udp_len > total_len {
                return;
            }
            let payload = &pkt[ihl + 8..ihl + udp_len];
            handle_udp_packet(
                src_ip,
                src_port,
                dst_ip,
                dst_port,
                payload,
                mtu,
                udp_flows,
                tun_reply_tx,
            )
            .await;
        }
        _ => {
            // Bypassed ICMP / other IPv4 protocols are dropped locally rather than leaking to exit.
        }
    }
}

fn spawn_tcp_upstream(
    handle: SocketHandle,
    tuple: TcpTuple,
    mut to_up_rx: mpsc::Receiver<Vec<u8>>,
    from_up_tx: mpsc::Sender<Vec<u8>>,
    abort_tx: mpsc::UnboundedSender<SocketHandle>,
    wake_notify: Arc<Notify>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let remote = SocketAddrV4::new(tuple.dst_ip, tuple.dst_port);
        let stream = match tokio::time::timeout(TCP_CONNECT_TIMEOUT, TcpStream::connect(remote)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                debug!(%remote, "direct bypass TCP connect failed: {e}");
                let _ = abort_tx.send(handle);
                wake_notify.notify_one();
                return;
            }
            Err(_) => {
                debug!(%remote, "direct bypass TCP connect timed out");
                let _ = abort_tx.send(handle);
                wake_notify.notify_one();
                return;
            }
        };
        let _ = stream.set_nodelay(true);
        let (mut rd, mut wr) = stream.into_split();

        let wake_w = wake_notify.clone();
        let abort_w = abort_tx.clone();
        let writer_fut = async move {
            while let Some(chunk) = to_up_rx.recv().await {
                wake_w.notify_one();
                if wr.write_all(&chunk).await.is_err() {
                    let _ = abort_w.send(handle);
                    wake_w.notify_one();
                    return;
                }
            }
            let _ = wr.shutdown().await;
        };

        let reader_fut = async move {
            let mut buf = vec![0u8; TCP_CHUNK_BYTES];
            loop {
                match rd.read(&mut buf).await {
                    Ok(0) => {
                        // Clean remote EOF -> dropping `from_up_tx` tells actor to call `socket.close()`.
                        wake_notify.notify_one();
                        break;
                    }
                    Ok(n) => {
                        if from_up_tx.send(buf[..n].to_vec()).await.is_err() {
                            break;
                        }
                        wake_notify.notify_one();
                    }
                    Err(_) => {
                        let _ = abort_tx.send(handle);
                        wake_notify.notify_one();
                        break;
                    }
                }
            }
            drop(from_up_tx);
            wake_notify.notify_one();
        };

        tokio::join!(writer_fut, reader_fut);
    })
}

#[allow(clippy::too_many_arguments)]
async fn pump_tcp_and_flush(
    epoch: Instant,
    iface: &mut Interface,
    dev: &mut VirtualIpDevice,
    sockets: &mut SocketSet<'_>,
    flows: &mut HashMap<SocketHandle, TcpFlow>,
    tuples: &mut HashMap<TcpTuple, SocketHandle>,
    abort_rx: &mut mpsc::UnboundedReceiver<SocketHandle>,
    tun_reply_tx: &mpsc::Sender<Vec<u8>>,
) {
    while let Ok(handle) = abort_rx.try_recv() {
        if flows.contains_key(&handle) {
            let sock = sockets.get_mut::<tcp::Socket>(handle);
            sock.abort();
        }
    }

    let mut rx_scratch = [0u8; TCP_CHUNK_BYTES];
    for _ in 0..8 {
        let now = smol_now(epoch);
        let _ = iface.poll(now, dev, sockets);
        flush_tx_packets(dev, tun_reply_tx).await;

        let mut made_progress = false;
        let mut to_remove: Vec<SocketHandle> = Vec::new();
        let wall_now = Instant::now();

        for (&handle, flow) in flows.iter_mut() {
            let sock = sockets.get_mut::<tcp::Socket>(handle);

            // 1. Drain App -> Remote (smoltcp recv -> to_up_tx) with backpressure.
            while sock.can_recv() {
                let Some(tx) = flow.to_up_tx.as_ref() else {
                    break;
                };
                let Ok(permit) = tx.try_reserve() else {
                    break;
                };
                match sock.recv_slice(&mut rx_scratch) {
                    Ok(n) if n > 0 => {
                        permit.send(rx_scratch[..n].to_vec());
                        flow.last_active = wall_now;
                        made_progress = true;
                    }
                    _ => break,
                }
            }
            // Close upstream write half ONLY after the handshake has completed and the app sent FIN
            // (never during Listen / SynReceived, where smoltcp's `may_recv()` is also false).
            if !sock.can_recv()
                && flow.to_up_tx.is_some()
                && matches!(
                    sock.state(),
                    tcp::State::CloseWait
                        | tcp::State::LastAck
                        | tcp::State::Closing
                        | tcp::State::TimeWait
                        | tcp::State::Closed
                )
            {
                flow.to_up_tx = None;
                made_progress = true;
            }

            // 2. Drain Remote -> App (from_up_rx -> smoltcp send) with backpressure.
            if sock.can_send() {
                if flow.pending_tx_off < flow.pending_tx.len() {
                    if let Ok(written) = sock.send_slice(&flow.pending_tx[flow.pending_tx_off..])
                        && written > 0
                    {
                        flow.pending_tx_off += written;
                        if flow.pending_tx_off >= flow.pending_tx.len() {
                            flow.pending_tx.clear();
                            flow.pending_tx_off = 0;
                        }
                        flow.last_active = wall_now;
                        made_progress = true;
                    }
                }
                while flow.pending_tx_off == flow.pending_tx.len() && sock.can_send() {
                    let Some(rx) = flow.from_up_rx.as_mut() else {
                        break;
                    };
                    match rx.try_recv() {
                        Ok(chunk) => {
                            if chunk.is_empty() {
                                continue;
                            }
                            match sock.send_slice(&chunk) {
                                Ok(written) => {
                                    if written < chunk.len() {
                                        flow.pending_tx = chunk;
                                        flow.pending_tx_off = written;
                                    }
                                    flow.last_active = wall_now;
                                    made_progress = true;
                                }
                                Err(_) => {
                                    flow.pending_tx = chunk;
                                    flow.pending_tx_off = 0;
                                    break;
                                }
                            }
                        }
                        Err(mpsc::error::TryRecvError::Empty) => break,
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            flow.from_up_rx = None;
                            flow.remote_eof = true;
                            made_progress = true;
                            break;
                        }
                    }
                }
            }

            // 3. Remote EOF -> emit clean TCP FIN once handshake is established and all buffered
            // bytes are queued into smoltcp.
            if flow.remote_eof
                && flow.pending_tx_off == flow.pending_tx.len()
                && sock.may_send()
                && matches!(sock.state(), tcp::State::Established | tcp::State::CloseWait)
            {
                sock.close();
                made_progress = true;
            }

            // 4. Reclaim fully closed sockets.
            if sock.state() == tcp::State::Closed {
                to_remove.push(handle);
            }
        }

        for h in to_remove {
            if let Some(flow) = flows.remove(&h) {
                tuples.remove(&flow.tuple);
            }
            sockets.remove(h);
            made_progress = true;
        }

        if !made_progress {
            break;
        }
    }

    let _ = iface.poll(smol_now(epoch), dev, sockets);
    flush_tx_packets(dev, tun_reply_tx).await;
}

async fn flush_tx_packets(dev: &mut VirtualIpDevice, tun_reply_tx: &mpsc::Sender<Vec<u8>>) {
    for pkt in dev.tx_out.drain(..) {
        if tun_reply_tx.send(pkt).await.is_err() {
            break;
        }
    }
}

fn prune_stale_tcp_flows(
    sockets: &mut SocketSet<'_>,
    flows: &mut HashMap<SocketHandle, TcpFlow>,
    tuples: &mut HashMap<TcpTuple, SocketHandle>,
) {
    let now = Instant::now();
    let stale: Vec<SocketHandle> = flows
        .iter()
        .filter_map(|(&h, flow)| {
            let sock = sockets.get::<tcp::Socket>(h);
            let idle = now.duration_since(flow.last_active);
            let dead = sock.state() == tcp::State::Closed
                || (sock.state() == tcp::State::TimeWait && idle > Duration::from_secs(15))
                || idle > Duration::from_secs(TCP_IDLE_PRUNE_SECS);
            dead.then_some(h)
        })
        .collect();
    for h in stale {
        sockets.get_mut::<tcp::Socket>(h).abort();
        if let Some(flow) = flows.remove(&h) {
            tuples.remove(&flow.tuple);
        }
        sockets.remove(h);
    }
}

fn evict_oldest_tcp_flow(
    sockets: &mut SocketSet<'_>,
    flows: &mut HashMap<SocketHandle, TcpFlow>,
    tuples: &mut HashMap<TcpTuple, SocketHandle>,
) {
    if let Some((&oldest_h, _)) = flows.iter().min_by_key(|(_, f)| f.last_active) {
        sockets.get_mut::<tcp::Socket>(oldest_h).abort();
        if let Some(flow) = flows.remove(&oldest_h) {
            tuples.remove(&flow.tuple);
        }
        sockets.remove(oldest_h);
    }
}

// ── UDP Full-Cone Direct Bypass NAT ─────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
async fn handle_udp_packet(
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    payload: &[u8],
    mtu: usize,
    udp_flows: &mut HashMap<(Ipv4Addr, u16), UdpFlow>,
    tun_reply_tx: &mpsc::Sender<Vec<u8>>,
) {
    let key = (src_ip, src_port);
    let sock = if let Some(entry) = udp_flows.get_mut(&key) {
        entry.last_active = Instant::now();
        entry.sock.clone()
    } else {
        if udp_flows.len() >= MAX_UDP_FLOWS {
            prune_idle_udp_flows(udp_flows);
            if udp_flows.len() >= MAX_UDP_FLOWS
                && let Some((&oldest_key, _)) = udp_flows.iter().min_by_key(|(_, f)| f.last_active)
            {
                udp_flows.remove(&oldest_key);
            }
        }
        let Ok(bound) = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).await else {
            return;
        };
        let sock = Arc::new(bound);
        let sock_r = sock.clone();
        let reply_tx = tun_reply_tx.clone();
        let task = tokio::spawn(async move {
            let mut buf = vec![0u8; 65_535];
            loop {
                let (n, from) = match sock_r.recv_from(&mut buf).await {
                    Ok(v) => v,
                    Err(e) => {
                        // On Windows, an ICMP Port Unreachable on a prior send_to makes the next
                        // recv_from return WSAECONNRESET (10054) on an unconnected UDP socket.
                        // Ignore transient per-datagram errors so the full-cone socket stays alive!
                        let is_transient = matches!(
                            e.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionRefused
                                | std::io::ErrorKind::Interrupted
                                | std::io::ErrorKind::WouldBlock
                        ) || e.raw_os_error() == Some(10054);
                        if is_transient {
                            trace!("ignoring transient userspace UDP recv_from error: {e}");
                            continue;
                        }
                        debug!("userspace UDP recv_from loop stopped: {e}");
                        break;
                    }
                };
                let SocketAddr::V4(from_v4) = from else {
                    continue;
                };
                if n > MAX_UDP_REPLY_PAYLOAD {
                    continue;
                }
                let packets = build_ipv4_udp_packets(
                    *from_v4.ip(),
                    from_v4.port(),
                    src_ip,
                    src_port,
                    &buf[..n],
                    mtu,
                );
                let mut closed = false;
                for reply_pkt in packets {
                    if reply_tx.send(reply_pkt).await.is_err() {
                        closed = true;
                        break;
                    }
                }
                if closed {
                    break;
                }
            }
        });
        udp_flows.insert(
            key,
            UdpFlow {
                sock: sock.clone(),
                last_active: Instant::now(),
                _task: AbortOnDrop(task),
            },
        );
        sock
    };

    let dst = SocketAddrV4::new(dst_ip, dst_port);
    let _ = sock.send_to(payload, dst).await;
}

fn prune_idle_udp_flows(udp_flows: &mut HashMap<(Ipv4Addr, u16), UdpFlow>) {
    let now = Instant::now();
    let stale: Vec<(Ipv4Addr, u16)> = udp_flows
        .iter()
        .filter_map(|(&k, f)| (now.duration_since(f.last_active) > UDP_IDLE_TIMEOUT).then_some(k))
        .collect();
    for k in stale {
        udp_flows.remove(&k);
    }
}

pub(crate) fn build_ipv4_udp_packets(
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    payload: &[u8],
    mtu: usize,
) -> Vec<Vec<u8>> {
    let eff_mtu = mtu.max(68);
    let udp_len = 8 + payload.len();
    if 20 + udp_len <= eff_mtu {
        return vec![build_ipv4_udp_packet(src_ip, src_port, dst_ip, dst_port, payload)];
    }

    // Build full UDP segment once (with checksum over the complete payload), then emit RFC 791
    // 8-byte-aligned IPv4 fragments so large DNSSEC / UDP responses are never blackholed.
    let mut udp_seg = vec![0u8; udp_len];
    udp_seg[0..2].copy_from_slice(&src_port.to_be_bytes());
    udp_seg[2..4].copy_from_slice(&dst_port.to_be_bytes());
    udp_seg[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    udp_seg[8..].copy_from_slice(payload);
    let udp_cksum = udp_ipv4_checksum(src_ip, dst_ip, &udp_seg);
    udp_seg[6..8].copy_from_slice(&udp_cksum.to_be_bytes());

    let max_frag_payload = ((eff_mtu.saturating_sub(20)) / 8) * 8;
    if max_frag_payload < 8 {
        return Vec::new();
    }
    let ip_id = NEXT_IPV4_ID.fetch_add(1, Ordering::Relaxed);
    let mut out = Vec::with_capacity(udp_seg.len().div_ceil(max_frag_payload));
    let mut offset = 0usize;
    while offset < udp_seg.len() {
        let chunk_len = (udp_seg.len() - offset).min(max_frag_payload);
        let more_frags = offset + chunk_len < udp_seg.len();
        let frag_offset_units = (offset / 8) as u16;
        let flags_frag: u16 =
            (if more_frags { 0x2000 } else { 0 }) | (frag_offset_units & 0x1fff);
        let total_len = (20 + chunk_len) as u16;

        let mut pkt = vec![0u8; total_len as usize];
        pkt[0] = 0x45;
        pkt[2..4].copy_from_slice(&total_len.to_be_bytes());
        pkt[4..6].copy_from_slice(&ip_id.to_be_bytes());
        pkt[6..8].copy_from_slice(&flags_frag.to_be_bytes());
        pkt[8] = 64; // TTL
        pkt[9] = 17; // UDP
        pkt[12..16].copy_from_slice(&src_ip.octets());
        pkt[16..20].copy_from_slice(&dst_ip.octets());
        let ip_cksum = internet_checksum(&pkt[..20]);
        pkt[10..12].copy_from_slice(&ip_cksum.to_be_bytes());
        pkt[20..].copy_from_slice(&udp_seg[offset..offset + chunk_len]);
        out.push(pkt);
        offset += chunk_len;
    }
    out
}

pub(crate) fn build_ipv4_udp_packet(
    src_ip: Ipv4Addr,
    src_port: u16,
    dst_ip: Ipv4Addr,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let udp_len = 8 + payload.len();
    let total_len = 20 + udp_len;
    let mut pkt = vec![0u8; total_len];

    // IPv4 header
    pkt[0] = 0x45;
    pkt[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    pkt[6] = 0x40; // Don't Fragment
    pkt[8] = 64; // TTL
    pkt[9] = 17; // UDP
    pkt[12..16].copy_from_slice(&src_ip.octets());
    pkt[16..20].copy_from_slice(&dst_ip.octets());
    let ip_cksum = internet_checksum(&pkt[..20]);
    pkt[10..12].copy_from_slice(&ip_cksum.to_be_bytes());

    // UDP header + payload
    pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
    pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
    pkt[24..26].copy_from_slice(&(udp_len as u16).to_be_bytes());
    pkt[28..].copy_from_slice(payload);
    let udp_cksum = udp_ipv4_checksum(src_ip, dst_ip, &pkt[20..]);
    pkt[26..28].copy_from_slice(&udp_cksum.to_be_bytes());

    pkt
}

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u32::from(u16::from_be_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    if i < data.len() {
        sum += u32::from(data[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn udp_ipv4_checksum(src: Ipv4Addr, dst: Ipv4Addr, udp_segment: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let s = src.octets();
    let d = dst.octets();
    sum += u32::from(u16::from_be_bytes([s[0], s[1]]));
    sum += u32::from(u16::from_be_bytes([s[2], s[3]]));
    sum += u32::from(u16::from_be_bytes([d[0], d[1]]));
    sum += u32::from(u16::from_be_bytes([d[2], d[3]]));
    sum += 17u32;
    sum += udp_segment.len() as u32;

    let mut i = 0;
    while i + 1 < udp_segment.len() {
        sum += u32::from(u16::from_be_bytes([udp_segment[i], udp_segment[i + 1]]));
        i += 2;
    }
    if i < udp_segment.len() {
        sum += u32::from(udp_segment[i]) << 8;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let res = !(sum as u16);
    if res == 0 { 0xffff } else { res }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::{TcpListener, UdpSocket};

    fn build_ipv4_tcp_packet(
        src_ip: Ipv4Addr,
        src_port: u16,
        dst_ip: Ipv4Addr,
        dst_port: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let tcp_len = 20 + payload.len();
        let total_len = 20 + tcp_len;
        let mut pkt = vec![0u8; total_len];
        pkt[0] = 0x45;
        pkt[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
        pkt[8] = 64;
        pkt[9] = 6; // TCP
        pkt[12..16].copy_from_slice(&src_ip.octets());
        pkt[16..20].copy_from_slice(&dst_ip.octets());
        let ip_ck = internet_checksum(&pkt[..20]);
        pkt[10..12].copy_from_slice(&ip_ck.to_be_bytes());

        pkt[20..22].copy_from_slice(&src_port.to_be_bytes());
        pkt[22..24].copy_from_slice(&dst_port.to_be_bytes());
        pkt[24..28].copy_from_slice(&seq.to_be_bytes());
        pkt[28..32].copy_from_slice(&ack.to_be_bytes());
        pkt[32] = 0x50; // data offset = 5 (20 bytes)
        pkt[33] = flags;
        pkt[34..36].copy_from_slice(&65535u16.to_be_bytes());
        pkt[40..].copy_from_slice(payload);

        // TCP checksum with pseudo-header
        let mut sum: u32 = 0;
        let s = src_ip.octets();
        let d = dst_ip.octets();
        sum += u32::from(u16::from_be_bytes([s[0], s[1]]));
        sum += u32::from(u16::from_be_bytes([s[2], s[3]]));
        sum += u32::from(u16::from_be_bytes([d[0], d[1]]));
        sum += u32::from(u16::from_be_bytes([d[2], d[3]]));
        sum += 6u32;
        sum += tcp_len as u32;
        let mut i = 20;
        while i + 1 < pkt.len() {
            sum += u32::from(u16::from_be_bytes([pkt[i], pkt[i + 1]]));
            i += 2;
        }
        if i < pkt.len() {
            sum += u32::from(pkt[i]) << 8;
        }
        while (sum >> 16) != 0 {
            sum = (sum & 0xffff) + (sum >> 16);
        }
        let tcp_ck = !(sum as u16);
        pkt[36..38].copy_from_slice(&tcp_ck.to_be_bytes());
        pkt
    }

    #[tokio::test]
    async fn direct_bypass_forwards_udp_and_tcp_directly_without_exit_node() {
        // 1. Local UDP echo server
        let udp_srv = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_port = udp_srv.local_addr().unwrap().port();
        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            if let Ok((n, peer)) = udp_srv.recv_from(&mut buf).await {
                let mut reply = b"udp-echo:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = udp_srv.send_to(&reply, peer).await;
            }
        });

        // 2. Local TCP echo server
        let tcp_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_port = tcp_srv.local_addr().unwrap().port();
        let tcp_task = tokio::spawn(async move {
            if let Ok((mut s, _)) = tcp_srv.accept().await {
                let mut buf = [0u8; 1024];
                if let Ok(n) = s.read(&mut buf).await {
                    let mut reply = b"tcp-echo:".to_vec();
                    reply.extend_from_slice(&buf[..n]);
                    let _ = s.write_all(&reply).await;
                    let _ = s.shutdown().await;
                }
            }
        });

        let (reply_tx, mut reply_rx) = mpsc::channel::<Vec<u8>>(128);
        let stack = DirectBypassStack::start(1280, reply_tx);
        let client_vip = Ipv4Addr::new(10, 123, 45, 5);

        // Verify UDP direct bypass
        let udp_req = build_ipv4_udp_packet(
            client_vip,
            40001,
            Ipv4Addr::LOCALHOST,
            udp_port,
            b"hello-cn-udp",
        );
        stack.handle_packet(udp_req);
        let udp_reply = tokio::time::timeout(Duration::from_secs(2), reply_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(udp_reply[9], 17);
        assert_eq!(&udp_reply[12..16], &Ipv4Addr::LOCALHOST.octets());
        assert_eq!(&udp_reply[16..20], &client_vip.octets());
        assert_eq!(&udp_reply[28..], b"udp-echo:hello-cn-udp");

        // Verify TCP direct bypass (SYN -> SYN-ACK -> ACK+PSH -> echoed payload -> FIN)
        let syn = build_ipv4_tcp_packet(
            client_vip,
            40002,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            1000,
            0,
            0x02, // SYN
            &[],
        );
        stack.handle_packet(syn);

        let syn_ack = tokio::time::timeout(Duration::from_secs(2), reply_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(syn_ack[9], 6);
        let ihl = ((syn_ack[0] & 0x0f) as usize) * 4;
        assert_eq!(syn_ack[ihl + 13] & 0x12, 0x12, "expected SYN-ACK");
        let srv_seq = u32::from_be_bytes([
            syn_ack[ihl + 4],
            syn_ack[ihl + 5],
            syn_ack[ihl + 6],
            syn_ack[ihl + 7],
        ]);

        let ack_data = build_ipv4_tcp_packet(
            client_vip,
            40002,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            1001,
            srv_seq.wrapping_add(1),
            0x18, // PSH | ACK
            b"hello-cn-tcp",
        );
        stack.handle_packet(ack_data);

        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let Ok(Some(pkt)) = tokio::time::timeout(Duration::from_millis(500), reply_rx.recv()).await else {
                break;
            };
            if pkt.len() >= 40 && pkt[9] == 6 {
                let p_ihl = ((pkt[0] & 0x0f) as usize) * 4;
                let data_off = ((pkt[p_ihl + 12] >> 4) as usize) * 4;
                let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
                if total > p_ihl + data_off {
                    received.extend_from_slice(&pkt[p_ihl + data_off..total]);
                }
                if received == b"tcp-echo:hello-cn-tcp" {
                    break;
                }
            }
        }
        assert_eq!(received, b"tcp-echo:hello-cn-tcp");

        stack.shutdown();
        let _ = udp_task.await;
        let _ = tcp_task.await;
    }

    #[tokio::test]
    async fn direct_bypass_handles_concurrent_tcp_flows_to_same_destination_and_rst_on_refused() {
        let tcp_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_port = tcp_srv.local_addr().unwrap().port();
        let srv_task = tokio::spawn(async move {
            for _ in 0..2 {
                if let Ok((mut s, _)) = tcp_srv.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 1024];
                        if let Ok(n) = s.read(&mut buf).await {
                            let mut reply = b"ok:".to_vec();
                            reply.extend_from_slice(&buf[..n]);
                            let _ = s.write_all(&reply).await;
                            let _ = s.shutdown().await;
                        }
                    });
                }
            }
        });

        // Reserve and immediately drop a listener to get a guaranteed refused port.
        let closed_port = {
            let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };

        let (reply_tx, mut reply_rx) = mpsc::channel::<Vec<u8>>(256);
        let stack = DirectBypassStack::start(1280, reply_tx);
        let client_vip = Ipv4Addr::new(10, 123, 45, 5);

        // Send two back-to-back SYNs to the exact same 127.0.0.1:tcp_port from different src ports.
        stack.handle_packet(build_ipv4_tcp_packet(
            client_vip,
            41001,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            2000,
            0,
            0x02,
            &[],
        ));
        stack.handle_packet(build_ipv4_tcp_packet(
            client_vip,
            41002,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            3000,
            0,
            0x02,
            &[],
        ));

        let mut syn_acks: HashMap<u16, u32> = HashMap::new();
        while syn_acks.len() < 2 {
            let pkt = tokio::time::timeout(Duration::from_secs(2), reply_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(pkt[9], 6);
            let ihl = ((pkt[0] & 0x0f) as usize) * 4;
            let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
            assert_eq!(pkt[ihl + 13] & 0x12, 0x12, "expected SYN-ACK");
            let srv_seq = u32::from_be_bytes([
                pkt[ihl + 4],
                pkt[ihl + 5],
                pkt[ihl + 6],
                pkt[ihl + 7],
            ]);
            syn_acks.insert(dst_port, srv_seq);
        }

        // Complete both handshakes with distinct payloads.
        stack.handle_packet(build_ipv4_tcp_packet(
            client_vip,
            41001,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            2001,
            syn_acks[&41001].wrapping_add(1),
            0x18,
            b"flow-one",
        ));
        stack.handle_packet(build_ipv4_tcp_packet(
            client_vip,
            41002,
            Ipv4Addr::LOCALHOST,
            tcp_port,
            3001,
            syn_acks[&41002].wrapping_add(1),
            0x18,
            b"flow-two",
        ));

        let mut payloads: HashMap<u16, Vec<u8>> = HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if payloads.get(&41001).map(|v| v.as_slice()) == Some(b"ok:flow-one".as_slice())
                && payloads.get(&41002).map(|v| v.as_slice()) == Some(b"ok:flow-two".as_slice())
            {
                break;
            }
            let Ok(Some(pkt)) = tokio::time::timeout(Duration::from_millis(400), reply_rx.recv()).await else {
                break;
            };
            if pkt.len() >= 40 && pkt[9] == 6 {
                let ihl = ((pkt[0] & 0x0f) as usize) * 4;
                let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
                let data_off = ((pkt[ihl + 12] >> 4) as usize) * 4;
                let total = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
                if total > ihl + data_off {
                    payloads
                        .entry(dst_port)
                        .or_default()
                        .extend_from_slice(&pkt[ihl + data_off..total]);
                }
            }
        }
        assert_eq!(payloads.get(&41001).map(|v| v.as_slice()), Some(b"ok:flow-one".as_slice()));
        assert_eq!(payloads.get(&41002).map(|v| v.as_slice()), Some(b"ok:flow-two".as_slice()));

        // Connect-refused flow should emit RST cleanly back to the app.
        stack.handle_packet(build_ipv4_tcp_packet(
            client_vip,
            41003,
            Ipv4Addr::LOCALHOST,
            closed_port,
            4000,
            0,
            0x02,
            &[],
        ));
        let mut saw_rst = false;
        let rst_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < rst_deadline {
            let Ok(Some(pkt)) = tokio::time::timeout(Duration::from_millis(400), reply_rx.recv()).await else {
                break;
            };
            if pkt.len() >= 40 && pkt[9] == 6 {
                let ihl = ((pkt[0] & 0x0f) as usize) * 4;
                let dst_port = u16::from_be_bytes([pkt[ihl + 2], pkt[ihl + 3]]);
                if dst_port == 41003 && (pkt[ihl + 13] & 0x04) != 0 {
                    saw_rst = true;
                    break;
                }
            }
        }
        assert!(saw_rst, "expected TCP RST when direct upstream connect is refused");

        stack.shutdown();
        let _ = srv_task.await;
    }

    #[test]
    fn build_ipv4_udp_packets_fragments_oversized_replies_cleanly() {
        let src = Ipv4Addr::new(1, 1, 1, 1);
        let dst = Ipv4Addr::new(10, 123, 45, 5);
        let payload: Vec<u8> = (0..2600).map(|i| (i % 251) as u8).collect();
        let frags = build_ipv4_udp_packets(src, 53, dst, 54321, &payload, 1280);
        assert_eq!(frags.len(), 3, "2608B UDP segment at MTU 1280 should produce 3 fragments");

        let ip_id = u16::from_be_bytes([frags[0][4], frags[0][5]]);
        let mut reassembled = Vec::new();
        for (idx, f) in frags.iter().enumerate() {
            assert!(f.len() <= 1280, "fragment {idx} exceeds MTU 1280: {}", f.len());
            assert_eq!(internet_checksum(&f[..20]), 0, "fragment {idx} invalid IPv4 header checksum");
            assert_eq!(u16::from_be_bytes([f[4], f[5]]), ip_id);
            let ff = u16::from_be_bytes([f[6], f[7]]);
            let mf = (ff & 0x2000) != 0;
            let off_bytes = ((ff & 0x1fff) as usize) * 8;
            assert_eq!(off_bytes, reassembled.len());
            if idx + 1 < frags.len() {
                assert!(mf, "non-final fragment {idx} must set MF");
                assert_eq!((f.len() - 20) % 8, 0, "non-final fragment payload must be 8-byte aligned");
            } else {
                assert!(!mf, "final fragment must clear MF");
            }
            reassembled.extend_from_slice(&f[20..]);
        }
        assert_eq!(reassembled.len(), 8 + payload.len());
        assert_eq!(u16::from_be_bytes([reassembled[0], reassembled[1]]), 53);
        assert_eq!(u16::from_be_bytes([reassembled[2], reassembled[3]]), 54321);
        assert_eq!(u16::from_be_bytes([reassembled[4], reassembled[5]]) as usize, 8 + payload.len());
        assert_eq!(&reassembled[8..], payload.as_slice());
        // Verify checksum over the reassembled UDP segment.
        assert_eq!(udp_ipv4_checksum(src, dst, &reassembled), 0xffff);
    }
}

//! Session-scoped UDP reception and input injection, independent of media work.
use crate::{control, input_dispatch::PacketSender, Transport, TransportCounters, UdpTransport};
use std::collections::VecDeque;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wire::input::ReliableInput;
use wire::{feedback::Report, input::InputEvent, Kind, Opener};

pub const MAX_PENDING_REPORTS: usize = 8;
const MAX_PENDING_CONTROL: usize = 256;
const RECEIVE_TIMEOUT: Duration = Duration::from_millis(50);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostControlEvent {
    SelectDisplay {
        name: String,
    },
    SetResolution {
        w: u16,
        h: u16,
        scale: Option<u16>,
    },
    SetAudioMode {
        mode: control::AudioMode,
    },
    SetStreamParams {
        fps: Option<u32>,
        bitrate: Option<u32>,
        parity: Option<u8>,
    },
    ClipboardChunk {
        id: u32,
        idx: u16,
        total: u16,
        data: String,
    },
    ClipboardAck {
        id: u32,
    },
    PhoneControl {
        action: control::PhoneAction,
    },
    SetCaptureCursor {
        enabled: bool,
    },
}

#[derive(Clone, Debug)]
pub enum EndReason {
    Close,
    Preempted {
        from: SocketAddr,
        config: control::Msg,
        hello: control::HelloPrefs,
    },
    HeartbeatTimeout,
    SocketErrors,
    Stopped,
    WorkerFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputDisposition {
    Applied,
    Unsupported,
    Blocked,
}

#[derive(Clone, Copy, Debug)]
pub struct ReceivedReport {
    pub report: Report,
    /// Host-local clock, captured on receipt rather than after media work.
    pub received_us: u64,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct IngressCounters {
    pub input_received: u64,
    pub sink_applied: u64,
    pub sink_unsupported: u64,
    pub sink_blocked: u64,
    pub sink_errors: u64,
    pub input_malformed: u64,
    pub foreign_input_ignored: u64,
    pub final_reset_attempts: u64,
    pub final_reset_errors: u64,
    pub feedback_enqueued: u64,
    pub feedback_overflow_dropped: u64,
    pub feedback_malformed: u64,
    pub feedback_pending_high_water: usize,
    pub refresh_received: u64,
    pub nack_received: u64,
    pub nack_shards_resent: u64,
    pub pong_attempts: u64,
    pub pong_errors: u64,
    pub open_errors: u64,
    pub socket_errors: u64,
    pub reliable: crate::input_reliability::ReceiveCounters,
    pub input_ack_attempts: u64,
    pub input_ack_errors: u64,
}

#[derive(serde::Serialize)]
pub struct IngressTransportCounters {
    #[serde(flatten)]
    pub transport: TransportCounters,
    pub host_ingress: IngressCounters,
}

pub struct IngressOutcome {
    pub transport: UdpTransport,
    pub opener: Opener,
    pub counters: IngressCounters,
    pub end: EndReason,
}

impl IngressOutcome {
    pub fn transport_counters(&self) -> IngressTransportCounters {
        IngressTransportCounters {
            transport: self.transport.counters(),
            host_ingress: self.counters,
        }
    }
}

const MAX_RETRANSMIT_FRAMES: usize = 16;
const MAX_NACK_SHARDS_PER_MSG: usize = 16;

/// Bounded per-session ring cache of recently packetized video frames for sub-millisecond
/// shard-level NACK retransmission directly inside [`HostIngress`].
pub struct ShardRetransmitCache {
    frames: VecDeque<(u32, Arc<Vec<Vec<u8>>>)>,
    max_frames: usize,
}

impl Default for ShardRetransmitCache {
    fn default() -> Self {
        Self::new(MAX_RETRANSMIT_FRAMES)
    }
}

impl ShardRetransmitCache {
    pub fn new(max_frames: usize) -> Self {
        let cap = max_frames.clamp(1, 64);
        Self {
            frames: VecDeque::with_capacity(cap),
            max_frames: cap,
        }
    }

    pub fn insert(&mut self, frame_id: u32, packets: Arc<Vec<Vec<u8>>>) {
        if self.frames.len() >= self.max_frames {
            self.frames.pop_front();
        }
        self.frames.push_back((frame_id, packets));
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }

    /// Clones only the requested shard buffers (capped at `MAX_NACK_SHARDS_PER_MSG`) so the caller
    /// releases the mutex before sending UDP packets.
    pub fn fetch_shards(&self, frame_id: u32, shards: &[u16]) -> Vec<Vec<u8>> {
        let Some((_, packets)) = self.frames.iter().rev().find(|(fid, _)| *fid == frame_id) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(shards.len().min(MAX_NACK_SHARDS_PER_MSG));
        for &idx in shards.iter().take(MAX_NACK_SHARDS_PER_MSG) {
            if let Some(pkt) = packets.get(usize::from(idx)) {
                out.push(pkt.clone());
            }
        }
        out
    }
}

#[derive(Default)]
struct Inbox {
    reports: VecDeque<ReceivedReport>,
    control: VecDeque<HostControlEvent>,
    end: Option<EndReason>,
}

pub struct HostIngress {
    stop: Arc<AtomicBool>,
    inbox: Arc<Mutex<Inbox>>,
    active_config: Arc<Mutex<control::Msg>>,
    worker: Option<JoinHandle<IngressOutcome>>,
}

impl HostIngress {
    /// The input adapter runs on this OS thread and receives a final Reset on
    /// Close, preemption, timeout, socket failure, shutdown, and Drop.
    pub fn spawn(
        transport: UdpTransport,
        opener: Opener,
        packets: PacketSender,
        config: control::Msg,
        idr_hint: Arc<AtomicBool>,
        now_us: impl Fn() -> u64 + Send + 'static,
        input: impl FnMut(InputEvent) -> io::Result<InputDisposition> + Send + 'static,
    ) -> io::Result<Self> {
        Self::spawn_with_timeout(
            transport,
            opener,
            packets,
            config,
            idr_hint,
            None,
            now_us,
            input,
            HEARTBEAT_TIMEOUT,
        )
    }

    /// Spawns `HostIngress` with an attached [`ShardRetransmitCache`] so `control::Msg::Nack`
    /// requests retransmit missing video shards directly from the ingress thread (<1ms turnaround).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_retransmit(
        transport: UdpTransport,
        opener: Opener,
        packets: PacketSender,
        config: control::Msg,
        idr_hint: Arc<AtomicBool>,
        retransmit: Arc<Mutex<ShardRetransmitCache>>,
        now_us: impl Fn() -> u64 + Send + 'static,
        input: impl FnMut(InputEvent) -> io::Result<InputDisposition> + Send + 'static,
    ) -> io::Result<Self> {
        Self::spawn_with_timeout(
            transport,
            opener,
            packets,
            config,
            idr_hint,
            Some(retransmit),
            now_us,
            input,
            HEARTBEAT_TIMEOUT,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_with_timeout(
        transport: UdpTransport,
        opener: Opener,
        packets: PacketSender,
        config: control::Msg,
        idr_hint: Arc<AtomicBool>,
        retransmit: Option<Arc<Mutex<ShardRetransmitCache>>>,
        now_us: impl Fn() -> u64 + Send + 'static,
        input: impl FnMut(InputEvent) -> io::Result<InputDisposition> + Send + 'static,
        heartbeat_timeout: Duration,
    ) -> io::Result<Self> {
        if transport.peer().is_none() || !matches!(config, control::Msg::Config { .. }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "host ingress requires a configured peer",
            ));
        }
        transport.set_read_timeout(RECEIVE_TIMEOUT)?;
        let stop = Arc::new(AtomicBool::new(false));
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let active_config = Arc::new(Mutex::new(config.clone()));
        let worker = thread::Builder::new()
            .name("host-input-recv".into())
            .spawn({
                let stop = stop.clone();
                let inbox = inbox.clone();
                let active_config = active_config.clone();
                move || {
                    run(
                        transport,
                        opener,
                        packets,
                        config,
                        active_config,
                        idr_hint,
                        retransmit,
                        now_us,
                        input,
                        stop,
                        inbox,
                        heartbeat_timeout,
                    )
                }
            })?;
        Ok(Self {
            stop,
            inbox,
            active_config,
            worker: Some(worker),
        })
    }

    /// Updates the config echoed to Pong/same-peer Hello retries after dynamic
    /// display or resolution changes.
    pub fn update_config(&self, config: control::Msg) {
        if let Ok(mut guard) = self.active_config.lock() {
            *guard = config;
        }
    }

    /// Bounded control handoff only. Input injection never waits for this poll.
    pub fn poll(&self, reports: &mut Vec<ReceivedReport>) -> Option<EndReason> {
        let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
        reports.extend(inbox.reports.drain(..));
        inbox.end.clone().or_else(|| {
            self.worker
                .as_ref()
                .is_some_and(JoinHandle::is_finished)
                .then_some(EndReason::WorkerFailed)
        })
    }

    /// Drains non-input control messages (display selection, resolution, clipboard).
    pub fn drain_control(&self, events: &mut Vec<HostControlEvent>) {
        let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
        events.extend(inbox.control.drain(..));
    }

    pub fn shutdown(mut self) -> io::Result<IngressOutcome> {
        self.join()
    }

    fn join(&mut self) -> io::Result<IngressOutcome> {
        self.stop.store(true, Ordering::Relaxed);
        self.worker
            .take()
            .ok_or_else(|| io::Error::other("host ingress already joined"))?
            .join()
            .map_err(|_| io::Error::other("host ingress panicked"))
    }
}

impl Drop for HostIngress {
    fn drop(&mut self) {
        if self.worker.is_some() {
            if let Err(error) = self.join() {
                eprintln!("host ingress shutdown failed: {error}");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    mut transport: UdpTransport,
    mut opener: Opener,
    packets: PacketSender,
    config: control::Msg,
    active_config: Arc<Mutex<control::Msg>>,
    idr_hint: Arc<AtomicBool>,
    retransmit: Option<Arc<Mutex<ShardRetransmitCache>>>,
    now_us: impl Fn() -> u64,
    mut input: impl FnMut(InputEvent) -> io::Result<InputDisposition>,
    stop: Arc<AtomicBool>,
    inbox: Arc<Mutex<Inbox>>,
    heartbeat_timeout: Duration,
) -> IngressOutcome {
    let control::Msg::Config { .. } = config else {
        unreachable!()
    };
    let peer = transport.peer().expect("configured peer");
    let mut last_rx = Instant::now();
    let mut error_since = None;
    let mut counters = IngressCounters::default();
    let mut reliable = crate::input_reliability::Receiver::default();
    let mut buf = [0; 2048];
    let end = loop {
        if stop.load(Ordering::Relaxed) {
            break EndReason::Stopped;
        }
        if last_rx.elapsed() >= heartbeat_timeout {
            break EndReason::HeartbeatTimeout;
        }
        let (n, from) = match transport.recv_packet_from(&mut buf) {
            Ok(packet) => {
                error_since = None;
                packet
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                error_since = None;
                continue;
            }
            Err(_) => {
                counters.socket_errors += 1;
                if error_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(2)
                {
                    break EndReason::SocketErrors;
                }
                thread::park_timeout(Duration::from_millis(1));
                continue;
            }
        };
        if stop.load(Ordering::Relaxed) {
            break EndReason::Stopped;
        }
        let received_us = now_us();
        if from == peer {
            last_rx = Instant::now();
        }
        let Ok((kind, body)) = opener.open(&buf[..n]) else {
            counters.open_errors += 1;
            continue;
        };
        match kind {
            Kind::Input if from == peer => {
                if let Some(ReliableInput::Transition { seq, event }) = ReliableInput::decode(&body)
                {
                    counters.input_received += 1;
                    let through = reliable.receive(seq, event, |event| {
                        apply_input(event, &mut input, &mut counters)
                    });
                    counters.input_ack_attempts += 1;
                    let ack = ReliableInput::Ack { through }.encode().expect("valid ack");
                    if packets.send(Kind::Input, &ack).is_err() {
                        counters.input_ack_errors += 1;
                    }
                    continue;
                }
                let Some(event) = wire::input::decode(&body) else {
                    counters.input_malformed += 1;
                    continue;
                };
                counters.input_received += 1;
                if reliable.active && event.is_transition() {
                    reliable.counters.legacy_edges_ignored += 1;
                    continue;
                }
                apply_input(event, &mut input, &mut counters);
            }
            Kind::Input => counters.foreign_input_ignored += 1,
            Kind::Feedback if from == peer => {
                if let Some(wire::feedback::Message::Report(report)) =
                    wire::feedback::Message::decode(&body)
                {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.reports.len() == MAX_PENDING_REPORTS {
                        inbox.reports.pop_front();
                        counters.feedback_overflow_dropped += 1;
                    }
                    inbox.reports.push_back(ReceivedReport {
                        report,
                        received_us,
                    });
                    counters.feedback_enqueued += 1;
                    counters.feedback_pending_high_water = counters
                        .feedback_pending_high_water
                        .max(inbox.reports.len());
                } else {
                    counters.feedback_malformed += 1;
                }
            }
            Kind::Control => match control::decode(&body) {
                Some(control::Msg::Close { .. }) if from == peer => break EndReason::Close,
                Some(control::Msg::Refresh { .. }) if from == peer => {
                    counters.refresh_received += 1;
                    idr_hint.store(true, Ordering::Relaxed);
                }
                Some(control::Msg::Nack {
                    frame_id, shards, ..
                }) if from == peer => {
                    counters.nack_received += 1;
                    if let Some(cache) = &retransmit {
                        let to_send = cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .fetch_shards(frame_id, &shards);
                        for shard in to_send {
                            if packets.send(Kind::Video, &shard).is_ok() {
                                counters.nack_shards_resent += 1;
                            }
                        }
                    }
                }
                Some(control::Msg::Ping { .. }) => {
                    counters.pong_attempts += 1;
                    let (w, h, fps, platform) = match active_config.lock() {
                        Ok(guard) => match &*guard {
                            control::Msg::Config {
                                w,
                                h,
                                fps,
                                platform,
                                ..
                            } => (*w, *h, *fps, platform.clone()),
                            _ => (0, 0, 60, None),
                        },
                        Err(_) => (0, 0, 60, None),
                    };
                    let pong = control::Msg::pong_with_platform(w, h, fps, platform.as_deref());
                    if packets
                        .send_to(Kind::Control, &control::encode(&pong), from)
                        .is_err()
                    {
                        counters.pong_errors += 1;
                    }
                }
                Some(control::Msg::Hello {
                    fps,
                    bitrate,
                    parity,
                    display,
                    width,
                    height,
                    audio_mode,
                    virtual_display_mode,
                    virtual_displays,
                    codecs,
                    input_only,
                    ..
                }) if from != peer => {
                    let current = active_config
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_else(|_| config.clone());
                    break EndReason::Preempted {
                        from,
                        config: current,
                        hello: control::HelloPrefs {
                            fps: (fps > 0).then_some(fps),
                            bitrate: (bitrate > 0).then_some(bitrate),
                            parity: Some(parity),
                            display,
                            width,
                            height,
                            audio_mode,
                            virtual_display_mode,
                            virtual_displays,
                            codecs,
                            input_only: input_only.unwrap_or(false),
                        },
                    };
                }
                // 同一主控断流后重发的 Hello 不是新会话。拆开会把仅有的缓存帧丢掉，
                // 静止桌面又不再产帧，画面就停在这一帧。只请求 IDR 并重发当前 Config（覆盖握手回包丢失）。
                Some(control::Msg::Hello { audio_mode, .. }) => {
                    idr_hint.store(true, Ordering::Relaxed);
                    if let Some(mode) = audio_mode {
                        let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                        if inbox.control.len() < MAX_PENDING_CONTROL {
                            inbox
                                .control
                                .push_back(HostControlEvent::SetAudioMode { mode });
                        }
                    }
                    if let Ok(guard) = active_config.lock() {
                        let _ = packets.send_to(Kind::Control, &control::encode(&guard), from);
                    }
                }
                Some(control::Msg::SelectDisplay { name, .. }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox
                            .control
                            .push_back(HostControlEvent::SelectDisplay { name });
                    }
                }
                Some(control::Msg::SetResolution { w, h, scale, .. }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox
                            .control
                            .push_back(HostControlEvent::SetResolution { w, h, scale });
                    }
                }
                Some(control::Msg::SetAudioMode { mode, .. }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox
                            .control
                            .push_back(HostControlEvent::SetAudioMode { mode });
                    }
                }
                Some(control::Msg::SetStreamParams {
                    fps,
                    bitrate,
                    parity,
                    ..
                }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox.control.push_back(HostControlEvent::SetStreamParams {
                            fps,
                            bitrate,
                            parity,
                        });
                    }
                }
                Some(control::Msg::ClipboardChunk {
                    id,
                    idx,
                    total,
                    data,
                    ..
                }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox.control.push_back(HostControlEvent::ClipboardChunk {
                            id,
                            idx,
                            total,
                            data,
                        });
                    }
                }
                Some(control::Msg::ClipboardAck { id, .. }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox
                            .control
                            .push_back(HostControlEvent::ClipboardAck { id });
                    }
                }
                Some(control::Msg::PhoneControl { action, .. }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox
                            .control
                            .push_back(HostControlEvent::PhoneControl { action });
                    }
                }
                Some(control::Msg::SetCaptureCursor { enabled, .. }) if from == peer => {
                    let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                    if inbox.control.len() < MAX_PENDING_CONTROL {
                        inbox
                            .control
                            .push_back(HostControlEvent::SetCaptureCursor { enabled });
                    }
                }
                _ => {}
            },
            _ => {}
        }
    };
    counters.final_reset_attempts += 1;
    counters.reliable = reliable.counters;
    if input(InputEvent::Reset).is_err() {
        counters.final_reset_errors += 1;
        eprintln!("host input adapter final reset failed");
    }
    inbox.lock().unwrap_or_else(|e| e.into_inner()).end = Some(end.clone());
    IngressOutcome {
        transport,
        opener,
        counters,
        end,
    }
}

fn apply_input(
    event: InputEvent,
    input: &mut impl FnMut(InputEvent) -> io::Result<InputDisposition>,
    counters: &mut IngressCounters,
) -> bool {
    match input(event) {
        Ok(InputDisposition::Applied) => counters.sink_applied += 1,
        Ok(InputDisposition::Unsupported) => counters.sink_unsupported += 1,
        Ok(InputDisposition::Blocked) => counters.sink_blocked += 1,
        Err(_) => {
            counters.sink_errors += 1;
            if counters.sink_errors == 1 {
                eprintln!("host input adapter rejected an event");
            }
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heartbeat_timeout_releases_without_a_media_poll() {
        let mut transport = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        transport.learn_peer(peer.local_addr().unwrap());
        let packets = PacketSender::new(transport.sender(), wire::Sealer::plain());
        let (tx, rx) = std::sync::mpsc::channel();
        let ingress = HostIngress::spawn_with_timeout(
            transport,
            Opener::plain(),
            packets,
            control::Msg::Config {
                v: 1,
                w: 1920,
                h: 1080,
                fps: 120,
                bitrate: 32_000_000,
                parity: 8,
                platform: None,
                codec: None,
            },
            Arc::new(AtomicBool::new(false)),
            None,
            || 0,
            move |event| {
                tx.send(event).unwrap();
                Ok(InputDisposition::Applied)
            },
            Duration::from_millis(80),
        )
        .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            InputEvent::Reset
        );
        let outcome = ingress.shutdown().unwrap();
        assert!(matches!(outcome.end, EndReason::HeartbeatTimeout));
        assert_eq!(outcome.counters.final_reset_attempts, 1);
    }

    #[test]
    fn drains_phone_control_events_from_peer() {
        let mut transport = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let host_addr = transport.local_addr().unwrap();
        transport.learn_peer(peer.local_addr().unwrap());
        let packets = PacketSender::new(transport.sender(), wire::Sealer::plain());
        let ingress = HostIngress::spawn_with_timeout(
            transport,
            Opener::plain(),
            packets,
            control::Msg::Config {
                v: 1,
                w: 1088,
                h: 2400,
                fps: 60,
                bitrate: 20_000_000,
                parity: 8,
                platform: Some("android".into()),
                codec: None,
            },
            Arc::new(AtomicBool::new(false)),
            None,
            || 0,
            |_| Ok(InputDisposition::Applied),
            Duration::from_millis(500),
        )
        .unwrap();

        let mut sealer = wire::Sealer::plain();
        let mut pkt = Vec::new();
        sealer.seal(
            Kind::Control,
            &control::encode(&control::Msg::PhoneControl {
                v: 1,
                action: control::PhoneAction::ScreenOff,
            }),
            &mut pkt,
        );
        peer.send_to(&pkt, host_addr).unwrap();

        let mut drained = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            ingress.drain_control(&mut drained);
            if !drained.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            drained,
            vec![HostControlEvent::PhoneControl {
                action: control::PhoneAction::ScreenOff
            }]
        );
        let _ = ingress.shutdown();
    }

    #[test]
    fn nack_retransmits_missing_shards_from_cache() {
        let mut transport = UdpTransport::bind_local("127.0.0.1:0", 1).unwrap();
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        let host_addr = transport.local_addr().unwrap();
        transport.learn_peer(peer.local_addr().unwrap());
        let packets = PacketSender::new(transport.sender(), wire::Sealer::plain());

        let mut packetizer = wire::video::Packetizer::new();
        let au: Vec<u8> = (0..(6 * wire::video::DEFAULT_SHARD_PAYLOAD))
            .map(|i| (i % 251) as u8)
            .collect();
        packetizer.packetize(&au, 42, 1234, true, 1, 0).unwrap();
        let cached = Arc::new(packetizer.packets().to_vec());
        let cache = Arc::new(Mutex::new(ShardRetransmitCache::default()));
        cache.lock().unwrap().insert(42, Arc::clone(&cached));

        let ingress = HostIngress::spawn_with_retransmit(
            transport,
            Opener::plain(),
            packets,
            control::Msg::config(1920, 1080, 60, 16_000_000, 1),
            Arc::new(AtomicBool::new(false)),
            cache,
            || 0,
            |_| Ok(InputDisposition::Applied),
        )
        .unwrap();

        let mut sealer = wire::Sealer::plain();
        let mut opener = Opener::plain();
        let mut pkt = Vec::new();
        sealer.seal(
            Kind::Control,
            &control::encode(&control::Msg::Nack {
                v: 1,
                frame_id: 42,
                shards: vec![1, 3],
            }),
            &mut pkt,
        );
        peer.send_to(&pkt, host_addr).unwrap();

        let mut rbuf = [0u8; 2048];
        let mut resent = Vec::new();
        for _ in 0..2 {
            let (n, _) = peer.recv_from(&mut rbuf).unwrap();
            let (kind, body) = opener.open(&rbuf[..n]).unwrap();
            assert_eq!(kind, Kind::Video);
            resent.push(body);
        }
        assert_eq!(resent[0], cached[1]);
        assert_eq!(resent[1], cached[3]);

        let outcome = ingress.shutdown().unwrap();
        assert_eq!(outcome.counters.nack_received, 1);
        assert_eq!(outcome.counters.nack_shards_resent, 2);
    }
}

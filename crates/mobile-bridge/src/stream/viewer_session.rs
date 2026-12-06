//! Android 主控观看端核心：UDP 握手、FEC 组装、可靠输入、双向剪贴板与音频节拍（零 async）。

use metrics::Clock;
use serde::Serialize;
use session::clipboard::{normalize_text, ClipboardSync, MAX_CLIPBOARD_BYTES};
use session::control::{self, AudioMode, CursorShape, DisplayInfo, VirtualDisplayMode};
use session::feedback::ReceiverFeedback;
use session::input_dispatch::{InputDispatcher, InputSender, PacketSender};
use session::{Transport, UdpTransport};
use std::collections::VecDeque;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wire::feedback::{Message as FeedbackMessage, Sample as FeedbackSample, REPORT_LEN};
use wire::input::{InputEvent, MouseButton, ReliableInput};
use wire::video::{Assembler, VIDEO_HEADER_LEN};
use wire::{audio, Kind, Opener, Sealer, WireError};

const MAX_VIDEO_QUEUE: usize = 3;
const MAX_AUDIO_QUEUE: usize = 16;

#[derive(Clone, Debug)]
pub struct ViewerConnectPrefs {
    pub fps: u32,
    pub bitrate: u32,
    pub parity: u8,
    pub audio_mode: AudioMode,
    pub virtual_display_mode: VirtualDisplayMode,
    pub virtual_displays: Option<u8>,
    pub width: Option<u16>,
    pub height: Option<u16>,
    pub display: Option<String>,
    pub input_only: bool,
}

impl Default for ViewerConnectPrefs {
    fn default() -> Self {
        Self {
            fps: 60,
            bitrate: 16_000_000,
            parity: 8,
            audio_mode: AudioMode::Viewer,
            virtual_display_mode: VirtualDisplayMode::Off,
            virtual_displays: None,
            width: None,
            height: None,
            display: None,
            input_only: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct VideoAu {
    pub data: Vec<u8>,
    pub frame_id: u32,
    pub pts_us: u64,
    pub width: u16,
    pub height: u16,
    pub config_gen: u32,
    pub idr: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ViewerStats {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub config_gen: u32,
    pub received_frames: u64,
    pub decoded_frames: u64,
    pub fec_recovered_frames: u64,
    pub video_packets: u64,
    pub audio_packets: u64,
    pub rtt_ms: i32,
    pub ended: bool,
    pub cursor_shape: u32,
    pub has_remote_clipboard: bool,
}

#[derive(Serialize)]
struct DisplaysSnapshot {
    active: String,
    displays: Vec<DisplayInfo>,
}

#[derive(Default)]
struct VideoQueue {
    frames: VecDeque<VideoAu>,
    ended: bool,
}

#[derive(Default)]
struct AudioQueue {
    chunks: VecDeque<Vec<u8>>,
    ended: bool,
}

struct SharedState {
    width: u16,
    height: u16,
    fps: u32,
    config_gen: u32,
    received_frames: u64,
    decoded_frames: u64,
    decoder_call_us: u64,
    fec_recovered_frames: u64,
    video_packets: u64,
    video_bytes: u64,
    audio_packets: u64,
    skipped_waiting_idr: u64,
    rtt_ms: Option<i32>,
    ended: bool,
    cursor_shape: u32,
    displays_json: String,
    remote_clipboard: Option<String>,
}

struct ClipboardBridge {
    sync: ClipboardSync,
    pending_outgoing: Option<(u32, Instant)>,
    pending_paste_ack_id: Option<u32>,
}

impl ClipboardBridge {
    fn new() -> Self {
        Self {
            sync: ClipboardSync::new(),
            pending_outgoing: None,
            pending_paste_ack_id: None,
        }
    }
}

pub fn cursor_shape_code(shape: CursorShape) -> u32 {
    match shape {
        CursorShape::Default => 0,
        CursorShape::Hidden => 1,
        CursorShape::ContextMenu => 2,
        CursorShape::Help => 3,
        CursorShape::Pointer => 4,
        CursorShape::Progress => 5,
        CursorShape::Wait => 6,
        CursorShape::Cell => 7,
        CursorShape::Crosshair => 8,
        CursorShape::Text => 9,
        CursorShape::Move => 10,
        CursorShape::NotAllowed => 11,
        CursorShape::Grab => 12,
        CursorShape::Grabbing => 13,
        CursorShape::EwResize => 14,
        CursorShape::NsResize => 15,
        CursorShape::NeswResize => 16,
        CursorShape::NwseResize => 17,
    }
}

pub fn normalize_connect_addr(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("目标地址不能为空".into());
    }
    if let Ok(sa) = trimmed.parse::<SocketAddr>() {
        return Ok(sa);
    }
    let candidate = if trimmed.starts_with('[') {
        if trimmed.contains("]:") {
            trimmed.to_string()
        } else {
            format!("{trimmed}:5556")
        }
    } else if trimmed.contains(':') {
        if trimmed.matches(':').count() > 1 {
            format!("[{trimmed}]:5556")
        } else {
            trimmed.to_string()
        }
    } else {
        format!("{trimmed}:5556")
    };
    let addrs: Vec<SocketAddr> = candidate
        .to_socket_addrs()
        .map_err(|e| format!("解析地址 '{trimmed}' 失败: {e}"))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .copied()
        .or_else(|| addrs.into_iter().next())
        .ok_or_else(|| format!("未解析出有效地址: '{trimmed}'"))
}

pub struct MobileViewer {
    running: Arc<AtomicBool>,
    audio_enabled: Arc<AtomicBool>,
    local_needs_idr: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    clip_bridge: Arc<Mutex<ClipboardBridge>>,
    video_q: Arc<(Mutex<VideoQueue>, Condvar)>,
    audio_q: Arc<(Mutex<AudioQueue>, Condvar)>,
    packets: PacketSender,
    input_tx: InputSender,
    started_at: Instant,
    last_input_ms: Arc<AtomicU64>,
    last_refresh_tx: Mutex<Instant>,
    recv_thread: Mutex<Option<JoinHandle<()>>>,
}

impl MobileViewer {
    pub fn connect(
        addr_str: &str,
        fps: u32,
        bitrate: u32,
        parity: u8,
        audio_mode: AudioMode,
    ) -> Result<Self, String> {
        Self::connect_with_prefs(
            addr_str,
            ViewerConnectPrefs {
                fps,
                bitrate,
                parity,
                audio_mode,
                ..ViewerConnectPrefs::default()
            },
        )
    }

    pub fn connect_with_prefs(addr_str: &str, mut prefs: ViewerConnectPrefs) -> Result<Self, String> {
        let addr = normalize_connect_addr(addr_str)?;
        prefs.fps = prefs.fps.clamp(1, 240);
        prefs.bitrate = prefs.bitrate.clamp(500_000, 200_000_000);
        prefs.parity = prefs.parity.min(32);
        if prefs.input_only {
            prefs.audio_mode = AudioMode::Host;
            prefs.virtual_display_mode = VirtualDisplayMode::Off;
            prefs.virtual_displays = None;
            prefs.width = None;
            prefs.height = None;
            prefs.display = None;
        }

        let mut tp = UdpTransport::connect(addr, 3)
            .map_err(|e| format!("连接 {addr} 失败: {e}"))?;
        let mut sealer = Sealer::plain();
        let mut opener = Opener::plain();
        let hello_vmode = prefs
            .virtual_display_mode
            .is_enabled()
            .then_some(prefs.virtual_display_mode);
        let hello_vcount = prefs
            .virtual_displays
            .or_else(|| prefs.virtual_display_mode.is_enabled().then_some(1));
        let handshake_timeout = if prefs.virtual_display_mode.is_enabled() {
            Duration::from_secs(16)
        } else {
            Duration::from_secs(5)
        };
        let hello = control::Msg::Hello {
            v: 1,
            fps: prefs.fps,
            bitrate: prefs.bitrate,
            parity: prefs.parity,
            display: prefs.display.clone(),
            width: prefs.width,
            height: prefs.height,
            audio_mode: Some(prefs.audio_mode),
            virtual_display_mode: hello_vmode,
            virtual_displays: hello_vcount,
            codecs: None,
            input_only: prefs.input_only.then_some(true),
        };
        let cfg = session::client_handshake(
            &mut tp,
            &mut sealer,
            &mut opener,
            &hello,
            handshake_timeout,
        )
        .map_err(|e| format!("握手失败（对端未响应）: {e}"))?;

        let control::Msg::Config {
            w: cfg_w,
            h: cfg_h,
            fps: cfg_fps,
            ..
        } = cfg
        else {
            return Err("握手返回非 Config 消息".into());
        };

        let read_timeout = if prefs.input_only {
            Duration::from_millis(15)
        } else {
            Duration::from_millis(25)
        };
        let _ = tp.set_read_timeout(read_timeout);
        tp.reset_counters();
        let packets = PacketSender::new(tp.sender(), sealer);
        let input_worker = InputDispatcher::spawn(packets.clone())
            .map_err(|e| format!("启动输入发送线程失败: {e}"))?;
        let input_tx = input_worker.sender();

        let started_at = Instant::now();
        let last_input_ms = Arc::new(AtomicU64::new(0));
        let running = Arc::new(AtomicBool::new(true));
        let audio_enabled = Arc::new(AtomicBool::new(prefs.audio_mode.streams_to_viewer()));
        let local_needs_idr = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(SharedState {
            width: cfg_w,
            height: cfg_h,
            fps: cfg_fps,
            config_gen: 1,
            received_frames: 0,
            decoded_frames: 0,
            decoder_call_us: 0,
            fec_recovered_frames: 0,
            video_packets: 0,
            video_bytes: 0,
            audio_packets: 0,
            skipped_waiting_idr: 0,
            rtt_ms: None,
            ended: false,
            cursor_shape: 0,
            displays_json: String::new(),
            remote_clipboard: None,
        }));
        let clip_bridge = Arc::new(Mutex::new(ClipboardBridge::new()));
        let video_q = Arc::new((Mutex::new(VideoQueue::default()), Condvar::new()));
        let audio_q = Arc::new((Mutex::new(AudioQueue::default()), Condvar::new()));

        let recv_thread = std::thread::Builder::new()
            .name("moradesk-andr-vrecv".into())
            .spawn({
                let running = Arc::clone(&running);
                let audio_enabled = Arc::clone(&audio_enabled);
                let local_needs_idr = Arc::clone(&local_needs_idr);
                let shared = Arc::clone(&shared);
                let clip_bridge = Arc::clone(&clip_bridge);
                let video_q = Arc::clone(&video_q);
                let audio_q = Arc::clone(&audio_q);
                let packets = packets.clone();
                let input_tx = input_tx.clone();
                let last_input_ms = Arc::clone(&last_input_ms);
                move || {
                    recv_loop(
                        running,
                        audio_enabled,
                        local_needs_idr,
                        shared,
                        clip_bridge,
                        video_q,
                        audio_q,
                        tp,
                        opener,
                        packets,
                        input_worker,
                        input_tx,
                        started_at,
                        last_input_ms,
                        prefs,
                    );
                }
            })
            .map_err(|e| format!("启动接收线程失败: {e}"))?;

        Ok(Self {
            running,
            audio_enabled,
            local_needs_idr,
            shared,
            clip_bridge,
            video_q,
            audio_q,
            packets,
            input_tx,
            started_at,
            last_input_ms,
            last_refresh_tx: Mutex::new(Instant::now() - Duration::from_secs(1)),
            recv_thread: Mutex::new(Some(recv_thread)),
        })
    }

    pub fn pop_video(&self, timeout_ms: u32) -> Option<VideoAu> {
        let (lock, cv) = &*self.video_q;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            if let Some(frame) = q.frames.pop_front() {
                return Some(frame);
            }
            if q.ended || !self.running.load(Ordering::Acquire) {
                return None;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (guard, timeout_res) = cv
                .wait_timeout(q, remaining)
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
            if timeout_res.timed_out() && q.frames.is_empty() {
                return None;
            }
        }
    }

    pub fn mark_frame_decoded(&self, _frame_id: u32, decode_us: u64) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        s.decoded_frames += 1;
        s.decoder_call_us = s.decoder_call_us.saturating_add(decode_us);
    }

    pub fn pop_audio(&self, out: &mut [u8], timeout_ms: u32) -> usize {
        if out.is_empty() {
            return 0;
        }
        let (lock, cv) = &*self.audio_q;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            if let Some(chunk) = q.chunks.pop_front() {
                let n = chunk.len().min(out.len());
                out[..n].copy_from_slice(&chunk[..n]);
                return n;
            }
            if q.ended || !self.running.load(Ordering::Acquire) {
                return 0;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return 0;
            }
            let (guard, timeout_res) = cv
                .wait_timeout(q, remaining)
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
            if timeout_res.timed_out() && q.chunks.is_empty() {
                return 0;
            }
        }
    }

    pub fn request_idr(&self) {
        self.local_needs_idr.store(true, Ordering::Release);
        {
            let (lock, _) = &*self.video_q;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            q.frames.clear();
        }
        let mut last = self.last_refresh_tx.lock().unwrap_or_else(|e| e.into_inner());
        if last.elapsed() >= Duration::from_millis(80) {
            *last = Instant::now();
            let _ = self.packets.send(
                Kind::Control,
                &control::encode(&control::Msg::Refresh { v: 1 }),
            );
        }
    }

    fn note_input_activity(&self) {
        self.last_input_ms
            .store(self.started_at.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    pub fn send_pointer(&self, x: u16, y: u16) -> bool {
        self.note_input_activity();
        self.input_tx.send(InputEvent::Pointer { x, y }).is_ok()
    }

    pub fn send_relative_pointer(&self, dx: i32, dy: i32) -> bool {
        self.note_input_activity();
        self.input_tx
            .send(InputEvent::RelativePointer { dx, dy })
            .is_ok()
    }

    pub fn send_button(&self, button: MouseButton, pressed: bool) -> bool {
        self.note_input_activity();
        self.input_tx
            .send(InputEvent::Button { button, pressed })
            .is_ok()
    }

    pub fn send_wheel(&self, delta: i16) -> bool {
        self.note_input_activity();
        self.input_tx.send(InputEvent::Wheel { delta }).is_ok()
    }

    pub fn send_key(&self, scan_code: u16, pressed: bool) -> bool {
        self.note_input_activity();
        self.input_tx
            .send(InputEvent::Key { scan_code, pressed })
            .is_ok()
    }

    pub fn send_reset(&self) -> bool {
        self.input_tx.send(InputEvent::Reset).is_ok()
    }

    pub fn select_next_display(&self) -> bool {
        self.select_display("next")
    }

    pub fn select_display(&self, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.packets
            .send(
                Kind::Control,
                &control::encode(&control::Msg::SelectDisplay {
                    v: 1,
                    name: trimmed.to_string(),
                }),
            )
            .is_ok()
    }

    pub fn request_resolution(&self, w: u16, h: u16, scale: Option<u16>) -> bool {
        if w < 320 || h < 240 {
            return false;
        }
        let _ = self.send_reset();
        self.packets
            .send(
                Kind::Control,
                &control::encode(&control::Msg::SetResolution { v: 1, w, h, scale }),
            )
            .is_ok()
    }

    pub fn set_audio_enabled(&self, enabled: bool) -> bool {
        self.audio_enabled.store(enabled, Ordering::Release);
        if !enabled {
            let (lock, cv) = &*self.audio_q;
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            q.chunks.clear();
            cv.notify_all();
        }
        let mode = if enabled {
            AudioMode::Viewer
        } else {
            AudioMode::Host
        };
        self.packets
            .send(
                Kind::Control,
                &control::encode(&control::Msg::SetAudioMode { v: 1, mode }),
            )
            .is_ok()
    }

    pub fn set_stream_params(
        &self,
        fps: Option<u32>,
        bitrate: Option<u32>,
        parity: Option<u8>,
    ) -> bool {
        let fps = fps.filter(|&v| v > 0).map(|v| v.clamp(15, 240));
        let bitrate = bitrate
            .filter(|&v| v > 0)
            .map(|v| v.clamp(500_000, 100_000_000));
        let parity = parity.map(|v| v.min(32));
        if fps.is_none() && bitrate.is_none() && parity.is_none() {
            return false;
        }
        self.packets
            .send(
                Kind::Control,
                &control::encode(&control::Msg::SetStreamParams {
                    v: 1,
                    fps,
                    bitrate,
                    parity,
                }),
            )
            .is_ok()
    }

    pub fn offer_clipboard(&self, text: &str) -> bool {
        let msgs = {
            let mut cb = self.clip_bridge.lock().unwrap_or_else(|e| e.into_inner());
            if !cb.sync.offer_local(text) {
                return false;
            }
            let msgs = cb.sync.poll_send(Instant::now());
            if let Some(control::Msg::ClipboardChunk { id, .. }) = msgs.first() {
                cb.pending_outgoing = Some((*id, Instant::now()));
            }
            msgs
        };
        for msg in msgs {
            let _ = self.packets.send(Kind::Control, &control::encode(&msg));
        }
        true
    }

    pub fn paste_text(&self, text: &str) -> bool {
        self.note_input_activity();
        let normalized = normalize_text(text);
        if normalized.is_empty() || normalized.len() > MAX_CLIPBOARD_BYTES {
            return false;
        }
        enum PastePlan {
            SendChunks(Vec<control::Msg>),
            WaitAck,
            DirectCtrlV,
        }
        let plan = {
            let mut cb = self.clip_bridge.lock().unwrap_or_else(|e| e.into_inner());
            if cb.sync.offer_local(&normalized) {
                let msgs = cb.sync.poll_send(Instant::now());
                if let Some(control::Msg::ClipboardChunk { id, .. }) = msgs.first() {
                    cb.pending_outgoing = Some((*id, Instant::now()));
                    cb.pending_paste_ack_id = Some(*id);
                }
                PastePlan::SendChunks(msgs)
            } else if let Some((id, started)) = cb.pending_outgoing {
                if started.elapsed() < Duration::from_millis(600) {
                    cb.pending_paste_ack_id = Some(id);
                    PastePlan::WaitAck
                } else {
                    cb.pending_outgoing = None;
                    PastePlan::DirectCtrlV
                }
            } else {
                PastePlan::DirectCtrlV
            }
        };

        match plan {
            PastePlan::SendChunks(msgs) => {
                for msg in msgs {
                    let _ = self.packets.send(Kind::Control, &control::encode(&msg));
                }
                true
            }
            PastePlan::WaitAck => true,
            PastePlan::DirectCtrlV => send_ctrl_v(&self.input_tx),
        }
    }

    pub fn take_remote_clipboard(&self) -> Option<String> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remote_clipboard
            .take()
    }

    pub fn displays_json(&self) -> String {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .displays_json
            .clone()
    }

    pub fn stats(&self) -> ViewerStats {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        ViewerStats {
            width: u32::from(s.width),
            height: u32::from(s.height),
            fps: s.fps,
            config_gen: s.config_gen,
            received_frames: s.received_frames,
            decoded_frames: s.decoded_frames,
            fec_recovered_frames: s.fec_recovered_frames,
            video_packets: s.video_packets,
            audio_packets: s.audio_packets,
            rtt_ms: s.rtt_ms.unwrap_or(-1),
            ended: s.ended,
            cursor_shape: s.cursor_shape,
            has_remote_clipboard: s.remote_clipboard.is_some(),
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        {
            let (lock, cv) = &*self.video_q;
            lock.lock().unwrap_or_else(|e| e.into_inner()).ended = true;
            cv.notify_all();
        }
        {
            let (lock, cv) = &*self.audio_q;
            lock.lock().unwrap_or_else(|e| e.into_inner()).ended = true;
            cv.notify_all();
        }
        if let Some(handle) = self
            .recv_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for MobileViewer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn send_ctrl_v(input_tx: &InputSender) -> bool {
    let seq = [
        InputEvent::Key {
            scan_code: 0x001d,
            pressed: true,
        },
        InputEvent::Key {
            scan_code: 0x002f,
            pressed: true,
        },
        InputEvent::Key {
            scan_code: 0x002f,
            pressed: false,
        },
        InputEvent::Key {
            scan_code: 0x001d,
            pressed: false,
        },
    ];
    let mut all_ok = true;
    for ev in seq {
        if input_tx.send(ev).is_err() {
            all_ok = false;
        }
    }
    all_ok
}

fn open_stream_packet(
    opener: &mut Opener,
    pkt: &[u8],
) -> Result<Option<(Kind, Vec<u8>)>, WireError> {
    match opener.open(pkt) {
        Ok(m) => Ok(Some(m)),
        Err(WireError::Replay(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
fn recv_loop(
    running: Arc<AtomicBool>,
    audio_enabled: Arc<AtomicBool>,
    local_needs_idr: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    clip_bridge: Arc<Mutex<ClipboardBridge>>,
    video_q: Arc<(Mutex<VideoQueue>, Condvar)>,
    audio_q: Arc<(Mutex<AudioQueue>, Condvar)>,
    mut tp: UdpTransport,
    mut opener: Opener,
    packets: PacketSender,
    input_worker: InputDispatcher,
    input_tx: InputSender,
    started_at: Instant,
    last_input_ms: Arc<AtomicU64>,
    prefs: ViewerConnectPrefs,
) {
    let clock = Clock::shared();
    let mut asm = Assembler::with_reorder_window(3);
    let mut nack_tracker = session::NackTracker::default();
    let mut feedback = ReceiverFeedback::default();
    let mut feedback_body = Vec::with_capacity(REPORT_LEN);
    let mut rbuf = [0u8; 2048];
    let mut expected_audio_seq: Option<u32> = None;
    let mut last_heartbeat = Instant::now() - Duration::from_secs(2);
    let mut ping_sent_at: Option<Instant> = None;
    let mut last_video = Instant::now();
    let mut last_peer_rx = Instant::now();
    let mut refresh_last = Instant::now() - Duration::from_secs(1);
    let mut last_clip_poll = Instant::now() - Duration::from_millis(50);
    let clip_poll_interval = if prefs.input_only {
        Duration::from_millis(20)
    } else {
        Duration::from_millis(50)
    };

    while running.load(Ordering::Relaxed) {
        if last_clip_poll.elapsed() >= clip_poll_interval {
            last_clip_poll = Instant::now();
            let msgs = {
                let mut cb = clip_bridge.lock().unwrap_or_else(|e| e.into_inner());
                cb.sync.poll_send(Instant::now())
            };
            for msg in msgs {
                let _ = packets.send(Kind::Control, &control::encode(&msg));
            }
        }
        // In screenless input_only mode there is no continuous 60fps media traffic to keep
        // Wi-Fi radios out of DTIM power-save sleep (100ms beacon interval on Linux/Android
        // causes 50ms-3000ms wake stalls and false PeerLink Direct->Relay failovers).
        // Send a tiny (~50B) keepalive Ping every 80ms while active (200ms when idle >15s).
        let heartbeat_interval = if prefs.input_only {
            let now_ms = started_at.elapsed().as_millis() as u64;
            let last_in = last_input_ms.load(Ordering::Relaxed);
            if now_ms.saturating_sub(last_in) <= 15_000 {
                Duration::from_millis(80)
            } else {
                Duration::from_millis(200)
            }
        } else {
            Duration::from_secs(2)
        };
        if last_heartbeat.elapsed() >= heartbeat_interval
            && ping_sent_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(800))
        {
            last_heartbeat = Instant::now();
            if packets
                .send(Kind::Control, &control::encode(&control::Msg::Ping { v: 1 }))
                .is_ok()
            {
                ping_sent_at = Some(Instant::now());
            }
        }
        let need_rehello = if prefs.input_only {
            last_peer_rx.elapsed() >= Duration::from_secs(6)
        } else {
            last_video.elapsed() >= Duration::from_secs(5)
        };
        if need_rehello {
            let mode = if !prefs.input_only && audio_enabled.load(Ordering::Acquire) {
                AudioMode::Viewer
            } else {
                AudioMode::Host
            };
            let _ = packets.send(
                Kind::Control,
                &control::encode(&control::Msg::Hello {
                    v: 1,
                    fps: prefs.fps,
                    bitrate: prefs.bitrate,
                    parity: prefs.parity,
                    display: prefs.display.clone(),
                    width: prefs.width,
                    height: prefs.height,
                    audio_mode: Some(mode),
                    virtual_display_mode: prefs
                        .virtual_display_mode
                        .is_enabled()
                        .then_some(prefs.virtual_display_mode),
                    virtual_displays: prefs
                        .virtual_displays
                        .or_else(|| prefs.virtual_display_mode.is_enabled().then_some(1)),
                    codecs: None,
                    input_only: prefs.input_only.then_some(true),
                }),
            );
            let _ = input_tx.send(InputEvent::Reset);
            if !prefs.input_only {
                local_needs_idr.store(true, Ordering::Release);
            }
            last_video = Instant::now();
            last_peer_rx = Instant::now();
        }

        let n = match tp.recv_packet_from(&mut rbuf) {
            Ok((n, from)) if Some(from) == tp.peer() => n,
            Ok(_) => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Err(_) => break,
        };
        let Ok(Some((kind, body))) = open_stream_packet(&mut opener, &rbuf[..n]) else {
            continue;
        };
        last_peer_rx = Instant::now();

        match kind {
            Kind::Input => {
                if let Some(ReliableInput::Ack { through }) = ReliableInput::decode(&body) {
                    let _ = input_tx.acknowledge(through);
                }
            }
            Kind::Control => match control::decode(&body) {
                Some(control::Msg::Pong { .. }) => {
                    if let Some(t0) = ping_sent_at.take() {
                        let ms = t0.elapsed().as_millis().min(i32::MAX as u128) as i32;
                        shared.lock().unwrap_or_else(|e| e.into_inner()).rtt_ms = Some(ms);
                    }
                }
                Some(control::Msg::Config { w, h, fps, .. }) => {
                    let dims_changed = {
                        let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                        let changed = (s.width, s.height) != (w, h);
                        s.width = w;
                        s.height = h;
                        s.fps = fps;
                        if changed {
                            s.config_gen = s.config_gen.wrapping_add(1).max(1);
                        }
                        changed
                    };
                    if dims_changed {
                        asm = Assembler::with_reorder_window(3);
                        nack_tracker.clear();
                        local_needs_idr.store(true, Ordering::Release);
                        let (lock, cv) = &*video_q;
                        lock.lock().unwrap_or_else(|e| e.into_inner()).frames.clear();
                        cv.notify_all();
                    }
                }
                Some(control::Msg::Cursor { shape, .. }) => {
                    shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .cursor_shape = cursor_shape_code(shape);
                }
                Some(control::Msg::Displays {
                    displays, active, ..
                }) => {
                    if let Ok(json) = serde_json::to_string(&DisplaysSnapshot { active, displays }) {
                        shared
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .displays_json = json;
                    }
                }
                Some(control::Msg::ClipboardAck { id, .. }) => {
                    let trigger_paste = {
                        let mut cb = clip_bridge.lock().unwrap_or_else(|e| e.into_inner());
                        cb.sync.on_ack(id);
                        if cb.pending_outgoing.is_some_and(|(pid, _)| pid == id) {
                            cb.pending_outgoing = None;
                        }
                        if cb.pending_paste_ack_id == Some(id) {
                            cb.pending_paste_ack_id = None;
                            true
                        } else {
                            false
                        }
                    };
                    if trigger_paste {
                        let _ = send_ctrl_v(&input_tx);
                    }
                }
                Some(control::Msg::ClipboardChunk {
                    id,
                    idx,
                    total,
                    data,
                    ..
                }) => {
                    let (ack, done) = {
                        let mut cb = clip_bridge.lock().unwrap_or_else(|e| e.into_inner());
                        cb.sync.on_chunk(id, idx, total, data)
                    };
                    if let Some(ack_msg) = ack {
                        let _ = packets.send(Kind::Control, &control::encode(&ack_msg));
                    }
                    if let Some(full) = done {
                        shared
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remote_clipboard = Some(full);
                    }
                }
                Some(control::Msg::Close { .. }) => {
                    running.store(false, Ordering::Release);
                    break;
                }
                _ => {}
            },
            Kind::Feedback => {
                if let Some(FeedbackMessage::Probe(probe)) = FeedbackMessage::decode(&body) {
                    let c = asm.counters();
                    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let cumulative = FeedbackSample {
                        video_packets: s.video_packets,
                        video_bytes: s.video_bytes,
                        assembled_aus: c.assembled_aus,
                        abandoned_aus: c.abandoned_aus,
                        unseen_aus: c.unseen_aus,
                        fec_recovered_aus: c.fec_recovered_aus,
                        skipped_waiting_idr_aus: s.skipped_waiting_idr,
                        decoded_frames: s.decoded_frames,
                        decoder_call_us: s.decoder_call_us,
                    };
                    drop(s);
                    if let Some(report) = feedback.observe(probe, clock.now_us(), cumulative) {
                        FeedbackMessage::Report(report).encode(&mut feedback_body);
                        let _ = packets.send(Kind::Feedback, &feedback_body);
                    }
                }
            }
            Kind::Audio => {
                if prefs.input_only {
                    continue;
                }
                shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .audio_packets += 1;
                if !audio_enabled.load(Ordering::Acquire) {
                    expected_audio_seq = None;
                    continue;
                }
                let Ok(pkt) = audio::decode(&body) else {
                    continue;
                };
                if pkt.rate != audio::SAMPLE_RATE || pkt.channels != audio::CHANNELS {
                    expected_audio_seq = None;
                    continue;
                }
                let (pace, next) = audio::pace(expected_audio_seq, pkt.seq);
                if let audio::Pace::Play { silence_packets } = pace {
                    expected_audio_seq = next;
                    let (lock, cv) = &*audio_q;
                    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                    for _ in 0..silence_packets {
                        if q.chunks.len() >= MAX_AUDIO_QUEUE {
                            q.chunks.pop_front();
                        }
                        q.chunks.push_back(vec![0u8; audio::PCM_BYTES]);
                    }
                    if q.chunks.len() >= MAX_AUDIO_QUEUE {
                        q.chunks.pop_front();
                    }
                    q.chunks.push_back(pkt.pcm.to_vec());
                    cv.notify_one();
                }
            }
            Kind::Video if body.len() >= VIDEO_HEADER_LEN => {
                if prefs.input_only {
                    continue;
                }
                {
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    s.video_packets += 1;
                    s.video_bytes += n as u64;
                }
                last_video = Instant::now();
                let Ok(assembled) = asm.push(&body) else {
                    continue;
                };
                if let Some(first_au) = assembled {
                    let mut ready_aus = Vec::with_capacity(2);
                    ready_aus.push(first_au);
                    while let Some(extra) = asm.pop_ready() {
                        ready_aus.push(extra);
                    }
                    for au in ready_aus {
                        if au.idr {
                            local_needs_idr.store(false, Ordering::Release);
                        }
                        if asm.needs_idr() || local_needs_idr.load(Ordering::Acquire) {
                            shared
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .skipped_waiting_idr += 1;
                            send_throttled_refresh(&packets, &mut refresh_last);
                            continue;
                        }
                        let (w, h, config_gen) = {
                            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                            s.received_frames += 1;
                            if au.recovered {
                                s.fec_recovered_frames += 1;
                            }
                            (s.width, s.height, s.config_gen)
                        };
                        let frame = VideoAu {
                            data: au.data,
                            frame_id: au.frame_id,
                            pts_us: au.pts_us,
                            width: w,
                            height: h,
                            config_gen,
                            idr: au.idr,
                        };
                        let (lock, cv) = &*video_q;
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        // Fresh IDR supersedes any older queued frames -> jump directly to live edge.
                        if frame.idr && !q.frames.is_empty() {
                            q.frames.clear();
                        }
                        if q.frames.len() >= MAX_VIDEO_QUEUE {
                            q.frames.clear();
                            if frame.idr {
                                q.frames.push_back(frame);
                                cv.notify_one();
                            } else {
                                local_needs_idr.store(true, Ordering::Release);
                                drop(q);
                                send_throttled_refresh(&packets, &mut refresh_last);
                            }
                        } else {
                            q.frames.push_back(frame);
                            cv.notify_one();
                        }
                    }
                } else {
                    let missing = asm.missing_shards_for_nack(2, 16);
                    if !missing.is_empty() {
                        for nack in nack_tracker.collect_nacks(&missing, Instant::now()) {
                            let _ = packets.send(Kind::Control, &control::encode(&nack));
                        }
                    }
                    if asm.needs_idr() || local_needs_idr.load(Ordering::Acquire) {
                        send_throttled_refresh(&packets, &mut refresh_last);
                    }
                }
            }
            _ => {}
        }
    }

    running.store(false, Ordering::Release);
    shared.lock().unwrap_or_else(|e| e.into_inner()).ended = true;
    {
        let (lock, cv) = &*video_q;
        lock.lock().unwrap_or_else(|e| e.into_inner()).ended = true;
        cv.notify_all();
    }
    {
        let (lock, cv) = &*audio_q;
        lock.lock().unwrap_or_else(|e| e.into_inner()).ended = true;
        cv.notify_all();
    }

    let _ = input_worker.shutdown_receiving(&mut tp, &mut opener);
    let _ = packets.send(
        Kind::Control,
        &control::encode(&control::Msg::Close {
            reason: "viewer exit".into(),
        }),
    );
}

fn send_throttled_refresh(packets: &PacketSender, last: &mut Instant) {
    if last.elapsed() >= Duration::from_millis(180) {
        *last = Instant::now();
        let _ = packets.send(
            Kind::Control,
            &control::encode(&control::Msg::Refresh { v: 1 }),
        );
    }
}

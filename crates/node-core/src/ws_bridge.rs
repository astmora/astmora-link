#![allow(clippy::all, dead_code)]
//! WebSocket ↔ 原生 UDP 跳板桥接模块。
//!
//! 保持媒体热路径零 async：每个 Web 远控会话在独立 OS 线程运行原生
//! `UdpTransport` + FEC 重组 + `InputDispatcher` + `ClipboardSync` + `ReceiverFeedback`，
//! 通过有界非阻塞通道将 H.264 Annex-B AU、48 kHz PCM 音频及控制事件桥接到浏览器 WebSocket。

use crate::qoa::{QOA_FRAME_LEN, QOA_MAX_CHANNELS, QoaEncoder, qoa_frame_size};
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use metrics::Clock;
use session::clipboard::ClipboardSync;
use session::control;
use session::input_dispatch::{InputDispatcher, InputSender, PacketSender};
use session::{Transport, UdpTransport};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use wire::input::{InputEvent, MouseButton, ReliableInput};
use wire::video::Assembler;
use wire::{Kind, Opener, Sealer};

pub const WS_BIN_VIDEO: u8 = 0x01;
pub const WS_BIN_AUDIO: u8 = 0x02;
pub const WS_BIN_AUDIO_QOA: u8 = 0x04;

const WS_IN_POINTER: u8 = 0x01;
const WS_IN_RELATIVE: u8 = 0x02;
const WS_IN_BUTTON: u8 = 0x03;
const WS_IN_WHEEL: u8 = 0x04;
const WS_IN_KEY: u8 = 0x05;
const WS_IN_RESET: u8 = 0x06;

const VIDEO_FLAG_IDR: u8 = 0x01;
const VIDEO_FLAG_FEC_RECOVERED: u8 = 0x02;

#[derive(Clone)]
pub struct WebSessionRecord {
    pub target_host: String,
    pub is_self: bool,
    pub stop: Arc<AtomicBool>,
    pub stop_notify: Arc<tokio::sync::Notify>,
}

pub struct WebSessionRegistry {
    next_id: AtomicU64,
    sessions: Mutex<HashMap<u64, WebSessionRecord>>,
}

impl WebSessionRegistry {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn register(
        &self,
        target_host: String,
        is_self: bool,
        stop: Arc<AtomicBool>,
        stop_notify: Arc<tokio::sync::Notify>,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let rec = WebSessionRecord {
            target_host: target_host.to_ascii_lowercase(),
            is_self,
            stop,
            stop_notify,
        };
        self.sessions.lock().unwrap().insert(id, rec);
        id
    }

    pub fn remove(&self, id: u64) {
        self.sessions.lock().unwrap().remove(&id);
    }

    pub fn count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    pub fn active_hosts(&self) -> HashSet<String> {
        let g = self.sessions.lock().unwrap();
        let mut out = HashSet::with_capacity(g.len());
        for s in g.values() {
            if !s.target_host.is_empty() {
                out.insert(s.target_host.clone());
            }
            if s.is_self {
                out.insert("127.0.0.1".to_string());
            }
        }
        out
    }

    pub fn stop_for_hosts(&self, hosts: &HashSet<String>, include_self: bool) -> bool {
        let g = self.sessions.lock().unwrap();
        let mut stopped = false;
        for s in g.values() {
            if hosts.contains(&s.target_host) || (include_self && s.is_self) {
                s.stop.store(true, Ordering::Relaxed);
                s.stop_notify.notify_waiters();
                stopped = true;
            }
        }
        stopped
    }

    pub fn stop_all(&self) {
        let g = self.sessions.lock().unwrap();
        for s in g.values() {
            s.stop.store(true, Ordering::Relaxed);
            s.stop_notify.notify_waiters();
        }
    }
}

pub struct BridgeTarget {
    pub udp_addr: SocketAddr,
    pub display_addr: String,
    pub host_key: String,
    pub is_self: bool,
    pub is_android_hint: bool,
    pub fps: u32,
    pub bitrate: u32,
    pub parity: u8,
    pub audio_mode: control::AudioMode,
    pub display: Option<String>,
    pub virtual_display_mode: control::VirtualDisplayMode,
    pub virtual_displays: Option<u8>,
    pub init_width: Option<u16>,
    pub init_height: Option<u16>,
    pub adaptive_summary: Option<String>,
    pub need_start_self_host: bool,
}

#[derive(Debug)]
enum PendingBridgeAction {
    ClipboardLocal(String),
    ImeCommit(String),
    SetAudioMode(control::AudioMode),
    SetAudioMuted(bool),
    SetCaptureCursor(bool),
    SelectDisplay(String),
    SetResolution {
        w: u16,
        h: u16,
        scale: Option<u16>,
    },
    SetStreamParams {
        fps: Option<u32>,
        bitrate: Option<u32>,
        parity: Option<u8>,
    },
    PhoneControl(control::PhoneAction),
    Refresh,
}

struct LiveHandles {
    input: InputSender,
    actions: Arc<Mutex<VecDeque<PendingBridgeAction>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WsAudioCodec {
    Pcm = 0,
    Qoa = 1,
}

impl WsAudioCodec {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "qoa" => Some(Self::Qoa),
            "pcm" => Some(Self::Pcm),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pcm => "pcm",
            Self::Qoa => "qoa",
        }
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Qoa,
            _ => Self::Pcm,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ClientJsonMsg {
    SelectDisplay {
        name: String,
    },
    SetResolution {
        w: u16,
        h: u16,
        #[serde(default)]
        scale: Option<u16>,
    },
    SetAudioMode {
        mode: String,
    },
    SetAudioCodec {
        codec: String,
    },
    SetAudioMuted {
        muted: bool,
    },
    SetCaptureCursor {
        enabled: bool,
    },
    SetStreamParams {
        #[serde(default)]
        fps: Option<u32>,
        #[serde(default)]
        bitrate_mbps: Option<u32>,
        #[serde(default)]
        bitrate: Option<u32>,
        #[serde(default)]
        parity: Option<u8>,
    },
    Clipboard {
        text: String,
    },
    ImeCommit {
        text: String,
    },
    PhoneControl {
        action: control::PhoneAction,
    },
    Refresh,
    Ping {
        ts: f64,
    },
    Close,
}

fn parse_client_json_msg(txt: &str) -> Option<ClientJsonMsg> {
    if let Ok(cmd) = serde_json::from_str::<ClientJsonMsg>(txt) {
        return Some(cmd);
    }
    // Compatibility fallback for clients using `"type": "set_audio_codec"` instead of `"t"`.
    let val = serde_json::from_str::<serde_json::Value>(txt).ok()?;
    if val.get("type").and_then(|v| v.as_str()) == Some("set_audio_codec") {
        let codec = val.get("codec").and_then(|v| v.as_str())?.to_string();
        return Some(ClientJsonMsg::SetAudioCodec { codec });
    }
    None
}

/// 解析浏览器发送的紧凑二进制输入事件（零 JSON 开销）。
pub fn decode_ws_input_binary(data: &[u8]) -> Option<InputEvent> {
    match data {
        [WS_IN_POINTER, x0, x1, y0, y1] => Some(InputEvent::Pointer {
            x: u16::from_le_bytes([*x0, *x1]),
            y: u16::from_le_bytes([*y0, *y1]),
        }),
        [WS_IN_RELATIVE, dx0, dx1, dx2, dx3, dy0, dy1, dy2, dy3] => {
            Some(InputEvent::RelativePointer {
                dx: i32::from_le_bytes([*dx0, *dx1, *dx2, *dx3]),
                dy: i32::from_le_bytes([*dy0, *dy1, *dy2, *dy3]),
            })
        }
        [WS_IN_BUTTON, btn, pressed] if *pressed <= 1 => Some(InputEvent::Button {
            button: MouseButton::try_from(*btn).ok()?,
            pressed: *pressed != 0,
        }),
        [WS_IN_WHEEL, d0, d1] => Some(InputEvent::Wheel {
            delta: i16::from_le_bytes([*d0, *d1]),
        }),
        [WS_IN_KEY, sc0, sc1, pressed] if *pressed <= 1 => {
            let scan_code = u16::from_le_bytes([*sc0, *sc1]);
            let prefix = scan_code & 0xff00;
            let code = scan_code & 0x00ff;
            (code != 0 && (prefix == 0 || prefix == 0xe000)).then_some(InputEvent::Key {
                scan_code,
                pressed: *pressed != 0,
            })
        }
        [WS_IN_RESET] => Some(InputEvent::Reset),
        _ => None,
    }
}

/// 打包服务端下发的二进制视频帧头 + Annex-B H.264 载荷。
pub fn encode_ws_video_frame(
    au: &[u8],
    width: u16,
    height: u16,
    frame_id: u32,
    pts_us: u64,
    idr: bool,
    recovered: bool,
) -> Vec<u8> {
    let mut flags = 0u8;
    if idr {
        flags |= VIDEO_FLAG_IDR;
    }
    if recovered {
        flags |= VIDEO_FLAG_FEC_RECOVERED;
    }
    let mut out = Vec::with_capacity(18 + au.len());
    out.push(WS_BIN_VIDEO);
    out.push(flags);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&frame_id.to_le_bytes());
    out.extend_from_slice(&pts_us.to_le_bytes());
    out.extend_from_slice(au);
    out
}

/// 打包服务端下发的二进制音频帧头 + s16le PCM 载荷。
pub fn encode_ws_audio_frame(seq: u32, rate: u32, channels: u8, pcm: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + pcm.len());
    out.push(WS_BIN_AUDIO);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.push(channels);
    out.extend_from_slice(pcm);
    out
}

/// 打包服务端下发的二进制音频帧头 + QOA 压缩帧载荷。
pub fn encode_ws_audio_qoa_frame(seq: u32, rate: u32, channels: u8, qoa_frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(10 + qoa_frame.len());
    out.push(WS_BIN_AUDIO_QOA);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.push(channels);
    out.extend_from_slice(qoa_frame);
    out
}

fn pcm_s16le_is_silent(pcm: &[u8]) -> bool {
    for chunk in pcm.chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]);
        if s.unsigned_abs() > 2 {
            return false;
        }
    }
    true
}

/// 将高频 WASAPI 小包合并为 ~20 ms 块并在持续静音（>200 ms）时静默抑制，
/// 避免空闲桌面下 176 包/秒的空 PCM 持续占用浏览器主线程与 TCP 带宽；
/// 协商启用 QOA 后直接将 20 ms 块压缩为自包含 QOA 帧（~5× 带宽节省）。
struct AudioCoalescer {
    rate: u32,
    channels: u8,
    seq: u32,
    buf: Vec<u8>,
    buf_since: Option<Instant>,
    last_audible: Option<Instant>,
    codec: WsAudioCodec,
    qoa: Option<QoaEncoder>,
}

impl AudioCoalescer {
    fn new() -> Self {
        Self::with_codec(WsAudioCodec::Pcm)
    }

    fn with_codec(codec: WsAudioCodec) -> Self {
        Self {
            rate: 0,
            channels: 0,
            seq: 0,
            buf: Vec::with_capacity(8192),
            buf_since: None,
            last_audible: None,
            codec,
            qoa: None,
        }
    }

    fn set_codec(&mut self, codec: WsAudioCodec) {
        if self.codec != codec {
            self.codec = codec;
            self.buf.clear();
            self.buf_since = None;
            self.qoa = None;
        }
    }

    fn codec(&self) -> WsAudioCodec {
        self.codec
    }

    /// 清空缓冲并重置 QOA LMS 预测器状态（静音/切流恢复时避免旧状态爆音），保留当前协商编解码器。
    fn reset(&mut self) {
        self.buf.clear();
        self.buf_since = None;
        self.last_audible = None;
        if let Some(enc) = self.qoa.as_mut() {
            enc.reset();
        }
    }

    fn emit_buffered(&mut self) -> Option<Vec<u8>> {
        if self.buf.is_empty() || self.channels == 0 || self.rate == 0 {
            self.buf.clear();
            self.buf_since = None;
            return None;
        }
        let frame_bytes = usize::from(self.channels) * 2;
        let aligned_len = self.buf.len() - (self.buf.len() % frame_bytes);
        if aligned_len == 0 {
            self.buf.clear();
            self.buf_since = None;
            return None;
        }

        let out = if self.codec == WsAudioCodec::Qoa {
            let samples_per_ch = aligned_len / frame_bytes;
            let qoa_compatible = usize::from(self.channels) <= QOA_MAX_CHANNELS
                && self.rate <= 0x00ff_ffff
                && samples_per_ch > 0
                && samples_per_ch <= QOA_FRAME_LEN;
            if qoa_compatible {
                let needs_new = self
                    .qoa
                    .as_ref()
                    .is_none_or(|e| e.rate() != self.rate || e.channels() != self.channels);
                if needs_new {
                    self.qoa = QoaEncoder::new(self.rate, self.channels).ok();
                }
                if let Some(enc) = self.qoa.as_mut() {
                    let qoa_len = qoa_frame_size(usize::from(self.channels), samples_per_ch);
                    let mut framed = Vec::with_capacity(10 + qoa_len);
                    framed.push(WS_BIN_AUDIO_QOA);
                    framed.extend_from_slice(&self.seq.to_le_bytes());
                    framed.extend_from_slice(&self.rate.to_le_bytes());
                    framed.push(self.channels);
                    if enc
                        .encode_s16le_into(&self.buf[..aligned_len], &mut framed)
                        .is_ok()
                    {
                        framed
                    } else {
                        encode_ws_audio_frame(
                            self.seq,
                            self.rate,
                            self.channels,
                            &self.buf[..aligned_len],
                        )
                    }
                } else {
                    encode_ws_audio_frame(
                        self.seq,
                        self.rate,
                        self.channels,
                        &self.buf[..aligned_len],
                    )
                }
            } else {
                encode_ws_audio_frame(
                    self.seq,
                    self.rate,
                    self.channels,
                    &self.buf[..aligned_len],
                )
            }
        } else {
            encode_ws_audio_frame(
                self.seq,
                self.rate,
                self.channels,
                &self.buf[..aligned_len],
            )
        };

        self.buf.clear();
        self.buf_since = None;
        Some(out)
    }

    fn push(&mut self, seq: u32, rate: u32, channels: u8, pcm: &[u8], now: Instant) -> Option<Vec<u8>> {
        if pcm.is_empty() || rate < 8000 || channels == 0 {
            return None;
        }
        if self.rate != rate || self.channels != channels {
            self.buf.clear();
            self.buf_since = None;
            self.rate = rate;
            self.channels = channels;
            self.qoa = None;
        }
        if !pcm_s16le_is_silent(pcm) {
            let recovering_from_silence = self
                .last_audible
                .is_none_or(|t| now.saturating_duration_since(t) > Duration::from_millis(200));
            if recovering_from_silence {
                if let Some(enc) = self.qoa.as_mut() {
                    enc.reset();
                }
            }
            self.last_audible = Some(now);
        }
        let keep_sending = self
            .last_audible
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(200));
        if !keep_sending {
            self.buf.clear();
            self.buf_since = None;
            if let Some(enc) = self.qoa.as_mut() {
                enc.reset();
            }
            return None;
        }
        if self.buf.is_empty() {
            self.seq = seq;
            self.buf_since = Some(now);
        }
        self.buf.extend_from_slice(pcm);
        let frame_bytes = usize::from(channels) * 2;
        let target_bytes = ((rate as usize / 50).max(160)) * frame_bytes;
        if self.buf.len() >= target_bytes {
            return self.emit_buffered();
        }
        None
    }

    fn flush_if_due(&mut self, now: Instant) -> Option<Vec<u8>> {
        if !self.buf.is_empty()
            && self
                .buf_since
                .is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_millis(20))
        {
            return self.emit_buffered();
        }
        None
    }
}

fn find_annexb_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some((i, 3));
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some((i, 4));
            }
        }
        i += 1;
    }
    None
}

fn iter_annexb_nals(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut nals = Vec::new();
    let Some((first_pos, first_len)) = find_annexb_start_code(data, 0) else {
        return nals;
    };
    let mut nal_start = first_pos + first_len;
    loop {
        match find_annexb_start_code(data, nal_start) {
            Some((next_pos, next_len)) => {
                if next_pos > nal_start {
                    let body = &data[nal_start..next_pos];
                    nals.push((body[0] & 0x1f, body));
                }
                nal_start = next_pos + next_len;
            }
            None => {
                if nal_start < data.len() {
                    let body = &data[nal_start..];
                    nals.push((body[0] & 0x1f, body));
                }
                break;
            }
        }
    }
    nals
}

/// 单次分配融合版：按需更新 SPS/PPS 并在关键帧前补齐配置头，同时直接写入 18B WS 二进制视频头，
/// 彻底省去 P 帧的逐字节 Annex-B 扫描与二次全帧拷贝。
fn encode_ws_video_frame_with_csd(
    cached_csd: &mut Vec<u8>,
    au: &[u8],
    width: u16,
    height: u16,
    frame_id: u32,
    pts_us: u64,
    idr: bool,
    recovered: bool,
) -> (Vec<u8>, u64) {
    let mut prepend_csd = false;
    let mut need_start_code = false;
    if idr || cached_csd.is_empty() {
        let nals = iter_annexb_nals(au);
        let mut sps: Option<&[u8]> = None;
        let mut pps: Option<&[u8]> = None;
        for &(nt, body) in &nals {
            if nt == 7 && sps.is_none() {
                sps = Some(body);
            } else if nt == 8 && pps.is_none() {
                pps = Some(body);
            }
        }
        if let (Some(s), Some(p)) = (sps, pps) {
            cached_csd.clear();
            cached_csd.reserve(8 + s.len() + p.len());
            cached_csd.extend_from_slice(&[0, 0, 0, 1]);
            cached_csd.extend_from_slice(s);
            cached_csd.extend_from_slice(&[0, 0, 0, 1]);
            cached_csd.extend_from_slice(p);
        }
        let has_both = sps.is_some() && pps.is_some();
        if idr && !has_both && !cached_csd.is_empty() {
            prepend_csd = true;
            need_start_code =
                find_annexb_start_code(au, 0).is_none_or(|(p, _)| p != 0) && !au.is_empty();
        }
    }
    let payload_len = (if prepend_csd { cached_csd.len() } else { 0 })
        + (if need_start_code { 4 } else { 0 })
        + au.len();
    let mut flags = 0u8;
    if idr {
        flags |= VIDEO_FLAG_IDR;
    }
    if recovered {
        flags |= VIDEO_FLAG_FEC_RECOVERED;
    }
    let mut out = Vec::with_capacity(18 + payload_len);
    out.push(WS_BIN_VIDEO);
    out.push(flags);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&frame_id.to_le_bytes());
    out.extend_from_slice(&pts_us.to_le_bytes());
    if prepend_csd {
        out.extend_from_slice(cached_csd);
    }
    if need_start_code {
        out.extend_from_slice(&[0, 0, 0, 1]);
    }
    out.extend_from_slice(au);
    (out, payload_len as u64)
}

/// 缓存并规范化 SPS(7) + PPS(8)，确保发往浏览器的每个关键帧都自带配置头。
pub fn update_csd_and_ensure_idr(cached_csd: &mut Vec<u8>, au: &[u8], is_idr: bool) -> Vec<u8> {
    let nals = iter_annexb_nals(au);
    let mut sps: Option<&[u8]> = None;
    let mut pps: Option<&[u8]> = None;
    for &(nt, body) in &nals {
        if nt == 7 && sps.is_none() {
            sps = Some(body);
        } else if nt == 8 && pps.is_none() {
            pps = Some(body);
        }
    }
    if let (Some(s), Some(p)) = (sps, pps) {
        cached_csd.clear();
        cached_csd.reserve(8 + s.len() + p.len());
        cached_csd.extend_from_slice(&[0, 0, 0, 1]);
        cached_csd.extend_from_slice(s);
        cached_csd.extend_from_slice(&[0, 0, 0, 1]);
        cached_csd.extend_from_slice(p);
    }
    let has_both = sps.is_some() && pps.is_some();
    if is_idr && !has_both && !cached_csd.is_empty() {
        let mut out = Vec::with_capacity(cached_csd.len() + au.len() + 4);
        out.extend_from_slice(cached_csd);
        if find_annexb_start_code(au, 0).is_none_or(|(p, _)| p != 0) && !au.is_empty() {
            out.extend_from_slice(&[0, 0, 0, 1]);
        }
        out.extend_from_slice(au);
        out
    } else {
        au.to_vec()
    }
}

fn send_ctrl_v(sender: &InputSender) {
    for ev in [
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
    ] {
        let _ = sender.send(ev);
    }
}

fn send_json(tx: &mpsc::Sender<Message>, val: serde_json::Value) -> bool {
    match tx.try_send(Message::Text(val.to_string().into())) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => true,
        Err(TrySendError::Closed(_)) => false,
    }
}

/// 处理单个浏览器 WebSocket 远控会话，将其跳板转发到目标 UDP 节点（含本机 127.0.0.1）。
pub async fn handle_ws_stream(
    socket: WebSocket,
    target: BridgeTarget,
    registry: Arc<WebSessionRegistry>,
    start_self_host: Option<Box<dyn FnOnce() + Send>>,
    on_connected: Option<Box<dyn FnOnce(u16, u16, u32) + Send>>,
) {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_notify = Arc::new(tokio::sync::Notify::new());
    let session_id = registry.register(
        target.host_key.clone(),
        target.is_self,
        Arc::clone(&stop),
        Arc::clone(&stop_notify),
    );

    let (mut ws_sink, mut ws_stream) = socket.split();
    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<Message>(64);
    // Bounded low-latency video queue (4 frames ≈ 66ms @ 60fps): absorbs minor TCP jitter
    // without triggering false IDR storms while preventing multi-frame LAN/WAN bufferbloat.
    let (video_tx, mut video_rx) = mpsc::channel::<Vec<u8>>(4);
    let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(4);
    let (pong_tx, mut pong_rx) = mpsc::channel::<Message>(16);

    let live_handles: Arc<Mutex<Option<LiveHandles>>> = Arc::new(Mutex::new(None));
    let writer_stop = Arc::clone(&stop);
    let writer_notify = Arc::clone(&stop_notify);

    let writer_task = tokio::spawn(async move {
        loop {
            // Prioritize control + tiny 20ms audio frames over video bursts so input/cursor/audio
            // never starve, and batch-feed any immediately queued messages before a single flush.
            let first = tokio::select! {
                biased;
                Some(m) = pong_rx.recv() => m,
                Some(m) = ctrl_rx.recv() => m,
                Some(a) = audio_rx.recv() => Message::Binary(a.into()),
                Some(v) = video_rx.recv() => Message::Binary(v.into()),
                else => break,
            };
            if ws_sink.feed(first).await.is_err() {
                writer_stop.store(true, Ordering::Relaxed);
                writer_notify.notify_waiters();
                break;
            }
            let mut fed = 0usize;
            while fed < 8 {
                let next = if let Ok(m) = pong_rx.try_recv() {
                    Some(m)
                } else if let Ok(m) = ctrl_rx.try_recv() {
                    Some(m)
                } else if let Ok(a) = audio_rx.try_recv() {
                    Some(Message::Binary(a.into()))
                } else {
                    None
                };
                let Some(m) = next else { break };
                if ws_sink.feed(m).await.is_err() {
                    writer_stop.store(true, Ordering::Relaxed);
                    writer_notify.notify_waiters();
                    let _ = ws_sink.close().await;
                    return;
                }
                fed += 1;
            }
            if ws_sink.flush().await.is_err() {
                writer_stop.store(true, Ordering::Relaxed);
                writer_notify.notify_waiters();
                break;
            }
        }
        let _ = ws_sink.close().await;
    });

    if target.need_start_self_host {
        let _ = ctrl_tx
            .send(Message::Text(
                serde_json::json!({
                    "t": "status",
                    "phase": "starting_self_host",
                    "message": "本机被控服务尚未开启，正在自动启动并建立回环连接…",
                })
                .to_string().into(),
            ))
            .await;
        if let Some(starter) = start_self_host {
            starter();
        }
        tokio::time::sleep(Duration::from_millis(260)).await;
    } else {
        let msg = if target.virtual_display_mode.is_enabled() {
            format!("正在 {} 上创建虚拟屏幕并建立连接…", target.display_addr)
        } else if target.is_self {
            "正在连接本机桌面…".to_string()
        } else {
            format!("正在经本机跳板连接 {}…", target.display_addr)
        };
        let _ = ctrl_tx
            .send(Message::Text(
                serde_json::json!({
                    "t": "status",
                    "phase": "connecting",
                    "message": msg,
                })
                .to_string().into(),
            ))
            .await;
    }

    let preferred_audio_codec = Arc::new(AtomicU8::new(WsAudioCodec::Pcm as u8));
    let worker_stop = Arc::clone(&stop);
    let worker_notify = Arc::clone(&stop_notify);
    let worker_handles = Arc::clone(&live_handles);
    let worker_audio_codec = Arc::clone(&preferred_audio_codec);
    let worker_ctrl = ctrl_tx.clone();
    let worker_join = std::thread::Builder::new()
        .name(format!("ws-udp-{session_id}"))
        .spawn(move || {
            run_udp_bridge_worker(
                target,
                worker_stop,
                worker_handles,
                worker_audio_codec,
                worker_ctrl,
                video_tx,
                audio_tx,
                on_connected,
            );
            // Always wake the async WebSocket read loop as soon as the UDP worker exits
            // (e.g. remote host Close or socket failure) so idle sessions never leak.
            worker_notify.notify_waiters();
        });

    if let Err(e) = worker_join {
        let _ = ctrl_tx
            .send(Message::Text(
                serde_json::json!({
                    "t": "error",
                    "message": format!("启动跳板媒体线程失败: {e}"),
                    "fatal": true,
                })
                .to_string().into(),
            ))
            .await;
        stop.store(true, Ordering::Relaxed);
        drop(ctrl_tx);
        drop(pong_tx);
        let _ = writer_task.await;
        registry.remove(session_id);
        return;
    }
    let worker_handle = worker_join.unwrap();

    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let next_msg = tokio::select! {
            _ = stop_notify.notified() => break,
            res = tokio::time::timeout(Duration::from_secs(35), ws_stream.next()) => {
                match res {
                    Ok(Some(msg)) => msg,
                    Ok(None) | Err(_) => {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match next_msg {
            Ok(Message::Binary(bin)) => {
                if let Some(ev) = decode_ws_input_binary(&bin) {
                    if let Ok(guard) = live_handles.lock() {
                        if let Some(ref handles) = *guard {
                            let _ = handles.input.send(ev);
                        }
                    }
                }
            }
            Ok(Message::Text(txt)) => {
                let Some(cmd) = parse_client_json_msg(&txt) else {
                    continue;
                };
                match cmd {
                    ClientJsonMsg::Ping { ts } => {
                        let _ = pong_tx.try_send(Message::Text(
                            serde_json::json!({ "t": "pong", "ts": ts }).to_string().into(),
                        ));
                    }
                    ClientJsonMsg::Close => {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    ClientJsonMsg::SelectDisplay { name } => {
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                let _ = handles.input.send(InputEvent::Reset);
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::SelectDisplay(name));
                            }
                        }
                    }
                    ClientJsonMsg::SetResolution { w, h, scale } => {
                        let w = (w.clamp(640, 3840)) & !1;
                        let h = (h.clamp(480, 2160)) & !1;
                        let scale = scale.map(|s| s.clamp(100, 350));
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                let _ = handles.input.send(InputEvent::Reset);
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::SetResolution { w, h, scale });
                            }
                        }
                    }
                    ClientJsonMsg::SetAudioMode { mode } => {
                        if let Ok(parsed) = control::AudioMode::parse_cli(&mode) {
                            if let Ok(guard) = live_handles.lock() {
                                if let Some(ref handles) = *guard {
                                    handles
                                        .actions
                                        .lock()
                                        .unwrap()
                                        .push_back(PendingBridgeAction::SetAudioMode(parsed));
                                }
                            }
                        }
                    }
                    ClientJsonMsg::SetAudioCodec { codec } => {
                        if let Some(parsed) = WsAudioCodec::parse(&codec) {
                            preferred_audio_codec.store(parsed as u8, Ordering::Release);
                            let _ = send_json(
                                &ctrl_tx,
                                serde_json::json!({
                                    "t": "audio_codec",
                                    "codec": parsed.as_str(),
                                }),
                            );
                        }
                    }
                    ClientJsonMsg::SetAudioMuted { muted } => {
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::SetAudioMuted(muted));
                            }
                        }
                    }
                    ClientJsonMsg::SetCaptureCursor { enabled } => {
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::SetCaptureCursor(enabled));
                            }
                        }
                    }
                    ClientJsonMsg::SetStreamParams {
                        fps,
                        bitrate_mbps,
                        bitrate,
                        parity,
                    } => {
                        let fps = fps.filter(|&v| v > 0).map(|v| v.clamp(15, 240));
                        let bitrate = bitrate
                            .or_else(|| bitrate_mbps.map(|m| m.saturating_mul(1_000_000)))
                            .filter(|&v| v > 0)
                            .map(|v| v.clamp(500_000, 100_000_000));
                        let parity = parity.map(|v| v.min(32));
                        if fps.is_some() || bitrate.is_some() || parity.is_some() {
                            if let Ok(guard) = live_handles.lock() {
                                if let Some(ref handles) = *guard {
                                    handles.actions.lock().unwrap().push_back(
                                        PendingBridgeAction::SetStreamParams {
                                            fps,
                                            bitrate,
                                            parity,
                                        },
                                    );
                                }
                            }
                        }
                    }
                    ClientJsonMsg::Clipboard { text } => {
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::ClipboardLocal(text));
                            }
                        }
                    }
                    ClientJsonMsg::ImeCommit { text } => {
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::ImeCommit(text));
                            }
                        }
                    }
                    ClientJsonMsg::PhoneControl { action } => {
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::PhoneControl(action));
                            }
                        }
                    }
                    ClientJsonMsg::Refresh => {
                        if let Ok(guard) = live_handles.lock() {
                            if let Some(ref handles) = *guard {
                                handles
                                    .actions
                                    .lock()
                                    .unwrap()
                                    .push_back(PendingBridgeAction::Refresh);
                            }
                        }
                    }
                }
            }
            Ok(Message::Ping(payload)) => {
                let _ = pong_tx.try_send(Message::Pong(payload));
            }
            Ok(Message::Pong(_)) => {}
            Ok(Message::Close(_)) | Err(_) => {
                stop.store(true, Ordering::Relaxed);
                break;
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    *live_handles.lock().unwrap() = None;
    let _ = tokio::task::spawn_blocking(move || {
        let _ = worker_handle.join();
    })
    .await;
    drop(ctrl_tx);
    drop(pong_tx);
    let _ = writer_task.await;
    registry.remove(session_id);
}

#[allow(clippy::too_many_arguments)]
fn run_udp_bridge_worker(
    target: BridgeTarget,
    stop: Arc<AtomicBool>,
    live_handles: Arc<Mutex<Option<LiveHandles>>>,
    preferred_audio_codec: Arc<AtomicU8>,
    ctrl_tx: mpsc::Sender<Message>,
    video_tx: mpsc::Sender<Vec<u8>>,
    audio_tx: mpsc::Sender<Vec<u8>>,
    on_connected: Option<Box<dyn FnOnce(u16, u16, u32) + Send>>,
) {
    let mut tp = match UdpTransport::connect(target.udp_addr, 7) {
        Ok(tp) => tp,
        Err(e) => {
            send_json(
                &ctrl_tx,
                serde_json::json!({
                    "t": "error",
                    "message": format!("创建 UDP 连接失败 ({}): {e}", target.udp_addr),
                    "fatal": true,
                }),
            );
            return;
        }
    };
    let mut sealer = Sealer::plain();
    let mut opener = Opener::plain();

    let hello_vmode = target
        .virtual_display_mode
        .is_enabled()
        .then_some(target.virtual_display_mode);
    let hello_vcount = target
        .virtual_displays
        .or_else(|| target.virtual_display_mode.is_enabled().then_some(1));
    let hello = control::Msg::Hello {
        v: 1,
        fps: target.fps,
        bitrate: target.bitrate,
        parity: target.parity,
        display: target.display.clone(),
        width: target.init_width,
        height: target.init_height,
        audio_mode: Some(target.audio_mode),
        virtual_display_mode: hello_vmode,
        virtual_displays: hello_vcount,
        codecs: None,
        input_only: None,
    };

    let handshake_timeout = if target.virtual_display_mode.is_enabled() {
        Duration::from_secs(26)
    } else if target.need_start_self_host {
        Duration::from_secs(12)
    } else {
        Duration::from_secs(6)
    };

    let cfg = match client_handshake_cancelable(
        &mut tp,
        &mut sealer,
        &mut opener,
        &hello,
        handshake_timeout,
        &stop,
    ) {
        Ok(cfg) => cfg,
        Err(msg) => {
            if !stop.load(Ordering::Relaxed) {
                send_json(
                    &ctrl_tx,
                    serde_json::json!({
                        "t": "error",
                        "message": msg,
                        "fatal": true,
                    }),
                );
            }
            return;
        }
    };

    let control::Msg::Config {
        w: cfg_w,
        h: cfg_h,
        fps: cfg_fps,
        bitrate: cfg_bitrate,
        parity: cfg_parity,
        platform: cfg_platform,
        ..
    } = cfg
    else {
        send_json(
            &ctrl_tx,
            serde_json::json!({
                "t": "error",
                "message": "握手返回非 Config 消息",
                "fatal": true,
            }),
        );
        return;
    };

    let is_android = cfg_platform
        .as_deref()
        .and_then(session::identity::normalize_platform)
        .map(|p| p == "android")
        .unwrap_or(target.is_android_hint || cfg_h > cfg_w);

    if let Some(cb) = on_connected {
        cb(cfg_w, cfg_h, cfg_fps);
    }

    let _ = tp.set_read_timeout(Duration::from_millis(3));
    tp.reset_counters();
    let packets = PacketSender::new(tp.sender(), sealer);
    let input_worker = match InputDispatcher::spawn(packets.clone()) {
        Ok(w) => w,
        Err(e) => {
            send_json(
                &ctrl_tx,
                serde_json::json!({
                    "t": "error",
                    "message": format!("启动输入分发线程失败: {e}"),
                    "fatal": true,
                }),
            );
            return;
        }
    };
    let input_sender = input_worker.sender();
    let actions = Arc::new(Mutex::new(VecDeque::<PendingBridgeAction>::new()));
    *live_handles.lock().unwrap() = Some(LiveHandles {
        input: input_sender.clone(),
        actions: Arc::clone(&actions),
    });

    let mut audio_mode = target.audio_mode;
    let mut active_audio_codec = WsAudioCodec::from_u8(preferred_audio_codec.load(Ordering::Acquire));
    let mut capture_cursor = false;
    let mut current_dims = (cfg_w, cfg_h);
    let mut current_fps = cfg_fps;
    let mut current_bitrate = cfg_bitrate;
    let mut current_parity = cfg_parity;
    let mut active_display = target.display.clone();

    if !send_json(
        &ctrl_tx,
        serde_json::json!({
            "t": "ready",
            "addr": target.display_addr,
            "is_self": target.is_self,
            "w": cfg_w,
            "h": cfg_h,
            "fps": cfg_fps,
            "bitrate": cfg_bitrate,
            "parity": cfg_parity,
            "platform": cfg_platform,
            "is_android": is_android,
            "audio_mode": audio_mode.as_str(),
            "audio_codec": active_audio_codec.as_str(),
            "adaptive": target.adaptive_summary.is_some(),
            "adaptive_summary": target.adaptive_summary,
        }),
    ) {
        stop.store(true, Ordering::Relaxed);
    }

    let clock = Clock::shared();
    let mut asm = Assembler::with_reorder_window(4);
    let mut nack_tracker = session::NackTracker::default();
    let mut clip_sync = ClipboardSync::new();
    let mut feedback = session::feedback::ReceiverFeedback::default();
    let mut feedback_body = Vec::with_capacity(wire::feedback::REPORT_LEN);
    let mut cached_csd: Vec<u8> = Vec::new();
    let mut audio_coalescer = AudioCoalescer::with_codec(active_audio_codec);
    let mut rbuf = vec![0u8; 2048];
    let mut pending_ime_paste: Option<(u32, Instant)> = None;
    let mut refresh_last = Instant::now() - Duration::from_secs(1);
    let mut last_clip_poll = Instant::now() - Duration::from_millis(50);
    let mut last_heartbeat = Instant::now();
    let mut last_video = Instant::now();
    let mut starved = false;
    let mut ws_wait_idr = false;
    let mut client_audio_muted = false;

    let mut video_rx_packets = 0u64;
    let mut video_rx_bytes = 0u64;
    let mut skipped_waiting_idr_aus = 0u64;
    let mut ws_full_drops = 0u64;
    let mut ws_wait_idr_skips = 0u64;
    let mut sent_frames_total = 0u64;
    let mut stat_window_start = Instant::now();
    let mut stat_frames = 0u64;
    let mut stat_bytes = 0u64;

    while !stop.load(Ordering::Relaxed) {
        let desired_audio_codec =
            WsAudioCodec::from_u8(preferred_audio_codec.load(Ordering::Acquire));
        if desired_audio_codec != active_audio_codec {
            active_audio_codec = desired_audio_codec;
            audio_coalescer.set_codec(active_audio_codec);
        }

        // 1) 处理来自浏览器的控制/剪贴板/输入法动作
        loop {
            let next_act = actions.lock().unwrap().pop_front();
            let Some(act) = next_act else { break };
            match act {
                PendingBridgeAction::ClipboardLocal(text) => {
                    if clip_sync.offer_local(&text) {
                        for msg in clip_sync.poll_send(Instant::now()) {
                            let _ = packets.send(Kind::Control, &control::encode(&msg));
                        }
                    }
                }
                PendingBridgeAction::ImeCommit(text) => {
                    if clip_sync.offer_local(&text) {
                        let msgs = clip_sync.poll_send(Instant::now());
                        if let Some(control::Msg::ClipboardChunk { id, .. }) = msgs.first() {
                            pending_ime_paste = Some((*id, Instant::now()));
                        }
                        for msg in msgs {
                            let _ = packets.send(Kind::Control, &control::encode(&msg));
                        }
                    } else {
                        send_ctrl_v(&input_sender);
                    }
                }
                PendingBridgeAction::SetAudioMode(mode) => {
                    audio_mode = mode;
                    let _ = packets.send(
                        Kind::Control,
                        &control::encode(&control::Msg::SetAudioMode { v: 1, mode }),
                    );
                    let _ = send_json(
                        &ctrl_tx,
                        serde_json::json!({
                            "t": "audio_mode",
                            "mode": audio_mode.as_str(),
                        }),
                    );
                }
                PendingBridgeAction::SetAudioMuted(muted) => {
                    client_audio_muted = muted;
                    if muted {
                        audio_coalescer.reset();
                    }
                }
                PendingBridgeAction::SetCaptureCursor(enabled) => {
                    capture_cursor = enabled;
                    let _ = packets.send(
                        Kind::Control,
                        &control::encode(&control::Msg::SetCaptureCursor { v: 1, enabled }),
                    );
                }
                PendingBridgeAction::SelectDisplay(name) => {
                    active_display = Some(name.clone());
                    let _ = packets.send(
                        Kind::Control,
                        &control::encode(&control::Msg::SelectDisplay { v: 1, name }),
                    );
                }
                PendingBridgeAction::SetResolution { w, h, scale } => {
                    let _ = packets.send(
                        Kind::Control,
                        &control::encode(&control::Msg::SetResolution { v: 1, w, h, scale }),
                    );
                }
                PendingBridgeAction::SetStreamParams {
                    fps,
                    bitrate,
                    parity,
                } => {
                    if let Some(f) = fps {
                        current_fps = f;
                    }
                    if let Some(b) = bitrate {
                        current_bitrate = b;
                    }
                    if let Some(p) = parity {
                        current_parity = p;
                    }
                    let _ = packets.send(
                        Kind::Control,
                        &control::encode(&control::Msg::SetStreamParams {
                            v: 1,
                            fps,
                            bitrate,
                            parity,
                        }),
                    );
                }
                PendingBridgeAction::PhoneControl(action) => {
                    let _ = packets.send(
                        Kind::Control,
                        &control::encode(&control::Msg::PhoneControl { v: 1, action }),
                    );
                }
                PendingBridgeAction::Refresh => {
                    refresh_last = Instant::now();
                    let _ = packets.send(
                        Kind::Control,
                        &control::encode(&control::Msg::Refresh { v: 1 }),
                    );
                }
            }
        }

        if pending_ime_paste
            .is_some_and(|(_, since)| since.elapsed() >= Duration::from_millis(600))
        {
            pending_ime_paste = None;
        }
        if last_clip_poll.elapsed() >= Duration::from_millis(50) {
            last_clip_poll = Instant::now();
            for msg in clip_sync.poll_send(Instant::now()) {
                let _ = packets.send(Kind::Control, &control::encode(&msg));
            }
        }
        if !client_audio_muted {
            if let Some(framed) = audio_coalescer.flush_if_due(Instant::now()) {
                if matches!(audio_tx.try_send(framed), Err(TrySendError::Closed(_))) {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }

        // 2) 保活心跳与断流自愈
        if last_heartbeat.elapsed() >= Duration::from_secs(2) {
            last_heartbeat = Instant::now();
            let _ = packets.send(
                Kind::Control,
                &control::encode(&control::Msg::Ping { v: 1 }),
            );
        }
        if last_video.elapsed() >= Duration::from_secs(5) {
            if !starved {
                starved = true;
                let _ = send_json(
                    &ctrl_tx,
                    serde_json::json!({
                        "t": "status",
                        "phase": "reconnecting",
                        "message": "画面中断，正在自动重连…",
                    }),
                );
            }
            let _ = packets.send(
                Kind::Control,
                &control::encode(&control::Msg::Hello {
                    v: 1,
                    fps: current_fps,
                    bitrate: current_bitrate,
                    parity: current_parity,
                    display: active_display.clone().or_else(|| target.display.clone()),
                    width: None,
                    height: None,
                    audio_mode: Some(audio_mode),
                    virtual_display_mode: hello_vmode,
                    virtual_displays: hello_vcount,
                    codecs: None,
                    input_only: None,
                }),
            );
            if capture_cursor {
                let _ = packets.send(
                    Kind::Control,
                    &control::encode(&control::Msg::SetCaptureCursor {
                        v: 1,
                        enabled: true,
                    }),
                );
            }
            let _ = input_sender.send(InputEvent::Reset);
            last_video = Instant::now();
        }

        // 3) 周期统计回报给浏览器 HUD
        let stat_elapsed = stat_window_start.elapsed();
        if stat_elapsed >= Duration::from_secs(1) {
            let secs = stat_elapsed.as_secs_f64().max(0.001);
            let fps_now = (stat_frames as f64 / secs) as f32;
            let kbps_now = ((stat_bytes as f64 * 8.0 / 1000.0) / secs) as u32;
            let c = asm.counters();
            if !send_json(
                &ctrl_tx,
                serde_json::json!({
                    "t": "stats",
                    "fps": (fps_now * 10.0).round() / 10.0,
                    "kbps": kbps_now,
                    "fec_recovered": c.fec_recovered_aus,
                    "dropped_aus": ws_full_drops + ws_wait_idr_skips + c.abandoned_aus,
                    "w": current_dims.0,
                    "h": current_dims.1,
                }),
            ) {
                stop.store(true, Ordering::Relaxed);
                break;
            }
            stat_window_start = Instant::now();
            stat_frames = 0;
            stat_bytes = 0;
        }

        // 4) 接收原生 UDP 数据报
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
            Err(e) => {
                let _ = send_json(
                    &ctrl_tx,
                    serde_json::json!({
                        "t": "error",
                        "message": format!("UDP 接收中断: {e}"),
                        "fatal": true,
                    }),
                );
                break;
            }
        };

        let (kind, body) = match opener.open(&rbuf[..n]) {
            Ok(v) => v,
            Err(wire::WireError::Replay(_)) => continue,
            Err(_) => continue,
        };

        match kind {
            Kind::Input => {
                if let Some(ReliableInput::Ack { through }) = ReliableInput::decode(&body) {
                    let _ = input_sender.acknowledge(through);
                }
            }
            Kind::Control => match control::decode(&body) {
                Some(control::Msg::Config { w, h, fps, .. }) => {
                    let dims_changed = (w, h) != current_dims;
                    let fps_changed = fps != current_fps;
                    if dims_changed || fps_changed {
                        current_dims = (w, h);
                        current_fps = fps;
                        if dims_changed {
                            asm = Assembler::with_reorder_window(4);
                            nack_tracker.clear();
                            ws_wait_idr = true;
                        }
                        let _ = send_json(
                            &ctrl_tx,
                            serde_json::json!({
                                "t": "config",
                                "w": w,
                                "h": h,
                                "fps": fps,
                            }),
                        );
                    }
                }
                Some(control::Msg::Displays {
                    displays, active, ..
                }) => {
                    active_display = if active.is_empty() {
                        None
                    } else {
                        Some(active.clone())
                    };
                    let _ = send_json(
                        &ctrl_tx,
                        serde_json::json!({
                            "t": "displays",
                            "displays": displays,
                            "active": active,
                        }),
                    );
                }
                Some(control::Msg::Cursor { shape, .. }) => {
                    let _ = send_json(
                        &ctrl_tx,
                        serde_json::json!({
                            "t": "cursor",
                            "shape": shape,
                        }),
                    );
                }
                Some(control::Msg::ClipboardAck { id, .. }) => {
                    clip_sync.on_ack(id);
                    if pending_ime_paste.is_some_and(|(pid, _)| pid == id) {
                        pending_ime_paste = None;
                        send_ctrl_v(&input_sender);
                    }
                }
                Some(control::Msg::ClipboardChunk {
                    id,
                    idx,
                    total,
                    data,
                    ..
                }) => {
                    let (ack, done) = clip_sync.on_chunk(id, idx, total, data);
                    if let Some(ack_msg) = ack {
                        let _ = packets.send(Kind::Control, &control::encode(&ack_msg));
                    }
                    if let Some(full) = done {
                        let _ = send_json(
                            &ctrl_tx,
                            serde_json::json!({
                                "t": "clipboard",
                                "text": full,
                            }),
                        );
                    }
                }
                Some(control::Msg::Close { reason }) => {
                    let _ = send_json(
                        &ctrl_tx,
                        serde_json::json!({
                            "t": "closed",
                            "reason": reason,
                        }),
                    );
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
                _ => {}
            },
            Kind::Feedback => {
                if let Some(wire::feedback::Message::Probe(probe)) =
                    wire::feedback::Message::decode(&body)
                {
                    let c = asm.counters();
                    // Propagate WebSocket queue-full drops into `abandoned_aus` so host ABR
                    // detects browser/TCP congestion and lowers bitrate smoothly instead of
                    // saturating the pipe and triggering IDR storms.
                    let cumulative = wire::feedback::Sample {
                        video_packets: video_rx_packets,
                        video_bytes: video_rx_bytes,
                        assembled_aus: c.assembled_aus,
                        abandoned_aus: c.abandoned_aus.saturating_add(ws_full_drops),
                        unseen_aus: c.unseen_aus,
                        fec_recovered_aus: c.fec_recovered_aus,
                        skipped_waiting_idr_aus: skipped_waiting_idr_aus
                            .saturating_add(ws_wait_idr_skips),
                        decoded_frames: sent_frames_total,
                        decoder_call_us: 0,
                    };
                    if let Some(report) = feedback.observe(probe, clock.now_us(), cumulative) {
                        wire::feedback::Message::Report(report).encode(&mut feedback_body);
                        let _ = packets.send(Kind::Feedback, &feedback_body);
                    }
                }
            }
            Kind::Audio => {
                if audio_mode.streams_to_viewer() && !client_audio_muted {
                    if let Ok(pkt) = wire::audio::decode(&body) {
                        if let Some(framed) = audio_coalescer.push(
                            pkt.seq,
                            pkt.rate,
                            pkt.channels,
                            pkt.pcm,
                            Instant::now(),
                        ) {
                            if matches!(audio_tx.try_send(framed), Err(TrySendError::Closed(_))) {
                                stop.store(true, Ordering::Relaxed);
                                break;
                            }
                        }
                    }
                }
            }
            Kind::Video if body.len() >= wire::video::VIDEO_HEADER_LEN => {
                video_rx_packets += 1;
                video_rx_bytes += n as u64;
                last_video = Instant::now();
                starved = false;
                let first_au = match asm.push(&body) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let mut ready_aus = Vec::with_capacity(2);
                if let Some(au) = first_au {
                    ready_aus.push(au);
                    while let Some(extra) = asm.pop_ready() {
                        ready_aus.push(extra);
                    }
                }
                if ready_aus.is_empty() {
                    let missing = asm.missing_shards_for_nack(2, 16);
                    if !missing.is_empty() {
                        for nack in nack_tracker.collect_nacks(&missing, Instant::now()) {
                            let _ = packets.send(Kind::Control, &control::encode(&nack));
                        }
                    }
                    if asm.needs_idr() && refresh_last.elapsed() >= Duration::from_millis(180) {
                        refresh_last = Instant::now();
                        let _ = packets.send(
                            Kind::Control,
                            &control::encode(&control::Msg::Refresh { v: 1 }),
                        );
                    }
                    continue;
                }
                let mut closed_ws = false;
                for au in ready_aus {
                    if asm.needs_idr() && !au.idr {
                        skipped_waiting_idr_aus += 1;
                        if refresh_last.elapsed() >= Duration::from_millis(180) {
                            refresh_last = Instant::now();
                            let _ = packets.send(
                                Kind::Control,
                                &control::encode(&control::Msg::Refresh { v: 1 }),
                            );
                        }
                        continue;
                    }
                    if ws_wait_idr && !au.idr {
                        ws_wait_idr_skips += 1;
                        if refresh_last.elapsed() >= Duration::from_millis(650) {
                            refresh_last = Instant::now();
                            let _ = packets.send(
                                Kind::Control,
                                &control::encode(&control::Msg::Refresh { v: 1 }),
                            );
                        }
                        continue;
                    }
                    let (framed, au_len) = encode_ws_video_frame_with_csd(
                        &mut cached_csd,
                        &au.data,
                        current_dims.0,
                        current_dims.1,
                        au.frame_id,
                        au.pts_us,
                        au.idr,
                        au.recovered,
                    );
                    match video_tx.try_send(framed) {
                        Ok(()) => {
                            ws_wait_idr = false;
                            sent_frames_total += 1;
                            stat_frames += 1;
                            stat_bytes += au_len;
                        }
                        Err(TrySendError::Full(_)) => {
                            // 浏览器消费慢于编码速率时放弃后续 P 帧并节流请求 IDR（同时由 ABR 降码率，避免 IDR 风暴）
                            ws_wait_idr = true;
                            ws_full_drops += 1;
                            if refresh_last.elapsed() >= Duration::from_millis(650) {
                                refresh_last = Instant::now();
                                let _ = packets.send(
                                    Kind::Control,
                                    &control::encode(&control::Msg::Refresh { v: 1 }),
                                );
                            }
                        }
                        Err(TrySendError::Closed(_)) => {
                            stop.store(true, Ordering::Relaxed);
                            closed_ws = true;
                            break;
                        }
                    }
                }
                if closed_ws {
                    break;
                }
            }
            _ => {}
        }
    }

    *live_handles.lock().unwrap() = None;
    let _ = input_worker.shutdown_receiving(&mut tp, &mut opener);
    let _ = packets.send(
        Kind::Control,
        &control::encode(&control::Msg::Close {
            reason: "web viewer exit".into(),
        }),
    );
}

fn client_handshake_cancelable(
    tp: &mut UdpTransport,
    sealer: &mut Sealer,
    opener: &mut Opener,
    hello: &control::Msg,
    timeout: Duration,
    stop: &AtomicBool,
) -> Result<control::Msg, String> {
    let deadline = Instant::now() + timeout;
    let mut rbuf = vec![0u8; 2048];
    let mut pkt = Vec::with_capacity(256);
    let mut last_send = Instant::now() - Duration::from_secs(1);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err("连接已取消".into());
        }
        if Instant::now() > deadline {
            return Err("握手超时（目标被控端无响应，请确认目标已开启被控服务且端口可达）".into());
        }
        if last_send.elapsed() >= Duration::from_millis(200) {
            last_send = Instant::now();
            pkt.clear();
            sealer.seal(Kind::Control, &control::encode(hello), &mut pkt);
            if let Err(e) = tp.send_packet(&pkt) {
                return Err(format!("发送握手包失败: {e}"));
            }
        }
        match tp.recv_packet(&mut rbuf) {
            Ok(n) => {
                let Ok((kind, body)) = opener.open(&rbuf[..n]) else {
                    continue;
                };
                if kind == Kind::Control {
                    match control::decode(&body) {
                        Some(cfg @ control::Msg::Config { .. }) => return Ok(cfg),
                        Some(control::Msg::Close { reason }) => {
                            return Err(if reason.trim().is_empty() {
                                "被控端拒绝了连接".into()
                            } else {
                                reason
                            });
                        }
                        _ => {}
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(e) => return Err(format!("接收握手响应失败: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_binary_ws_input_variants_and_rejects_malformed() {
        let mut ptr = vec![WS_IN_POINTER];
        ptr.extend_from_slice(&12345u16.to_le_bytes());
        ptr.extend_from_slice(&54321u16.to_le_bytes());
        assert_eq!(
            decode_ws_input_binary(&ptr),
            Some(InputEvent::Pointer { x: 12345, y: 54321 })
        );

        let mut rel = vec![WS_IN_RELATIVE];
        rel.extend_from_slice(&(-17i32).to_le_bytes());
        rel.extend_from_slice(&42i32.to_le_bytes());
        assert_eq!(
            decode_ws_input_binary(&rel),
            Some(InputEvent::RelativePointer { dx: -17, dy: 42 })
        );

        assert_eq!(
            decode_ws_input_binary(&[WS_IN_BUTTON, 2, 1]),
            Some(InputEvent::Button {
                button: MouseButton::Right,
                pressed: true
            })
        );
        assert_eq!(decode_ws_input_binary(&[WS_IN_BUTTON, 9, 1]), None);
        assert_eq!(decode_ws_input_binary(&[WS_IN_BUTTON, 1, 2]), None);

        let mut wh = vec![WS_IN_WHEEL];
        wh.extend_from_slice(&(-120i16).to_le_bytes());
        assert_eq!(
            decode_ws_input_binary(&wh),
            Some(InputEvent::Wheel { delta: -120 })
        );

        let mut key = vec![WS_IN_KEY];
        key.extend_from_slice(&0xe048u16.to_le_bytes());
        key.push(1);
        assert_eq!(
            decode_ws_input_binary(&key),
            Some(InputEvent::Key {
                scan_code: 0xe048,
                pressed: true
            })
        );
        assert_eq!(decode_ws_input_binary(&[WS_IN_KEY, 0x00, 0x00, 1]), None);
        assert_eq!(decode_ws_input_binary(&[WS_IN_KEY, 0x1e, 0x01, 1]), None);
        assert_eq!(decode_ws_input_binary(&[WS_IN_RESET]), Some(InputEvent::Reset));
        assert_eq!(decode_ws_input_binary(&[]), None);
    }

    #[test]
    fn encodes_video_and_audio_ws_binary_headers_consistently() {
        let v = encode_ws_video_frame(&[0, 0, 0, 1, 0x65], 1920, 1080, 99, 123456, true, true);
        assert_eq!(v[0], WS_BIN_VIDEO);
        assert_eq!(v[1], VIDEO_FLAG_IDR | VIDEO_FLAG_FEC_RECOVERED);
        assert_eq!(u16::from_le_bytes([v[2], v[3]]), 1920);
        assert_eq!(u16::from_le_bytes([v[4], v[5]]), 1080);
        assert_eq!(u32::from_le_bytes(v[6..10].try_into().unwrap()), 99);
        assert_eq!(u64::from_le_bytes(v[10..18].try_into().unwrap()), 123456);
        assert_eq!(&v[18..], &[0, 0, 0, 1, 0x65]);

        let a = encode_ws_audio_frame(7, 48_000, 2, &[1, 2, 3, 4]);
        assert_eq!(a[0], WS_BIN_AUDIO);
        assert_eq!(u32::from_le_bytes(a[1..5].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(a[5..9].try_into().unwrap()), 48_000);
        assert_eq!(a[9], 2);
        assert_eq!(&a[10..], &[1, 2, 3, 4]);
    }

    #[test]
    fn caches_sps_pps_and_prepends_to_subsequent_idr_without_duplicating() {
        let mut csd = Vec::new();
        let idr_with_csd = [
            0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, // SPS
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR
        ];
        let out1 = update_csd_and_ensure_idr(&mut csd, &idr_with_csd, true);
        assert_eq!(out1, idr_with_csd);
        assert_eq!(
            csd,
            vec![0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]
        );

        let idr_no_csd = [0, 0, 0, 1, 0x65, 0x99, 0xaa];
        let out2 = update_csd_and_ensure_idr(&mut csd, &idr_no_csd, true);
        assert!(out2.starts_with(&csd));
        assert!(out2.ends_with(&idr_no_csd));

        let p_frame = [0, 0, 0, 1, 0x41, 0x11];
        let out3 = update_csd_and_ensure_idr(&mut csd, &p_frame, false);
        assert_eq!(out3, p_frame);
    }

    #[test]
    fn registry_tracks_active_hosts_and_cancels_matching_sessions() {
        let reg = WebSessionRegistry::new();
        let stop_a = Arc::new(AtomicBool::new(false));
        let stop_b = Arc::new(AtomicBool::new(false));
        let id_a = reg.register(
            "192.168.1.10".into(),
            true,
            Arc::clone(&stop_a),
            Arc::new(tokio::sync::Notify::new()),
        );
        let id_b = reg.register(
            "192.168.1.20".into(),
            false,
            Arc::clone(&stop_b),
            Arc::new(tokio::sync::Notify::new()),
        );
        assert_eq!(reg.count(), 2);
        let hosts = reg.active_hosts();
        assert!(hosts.contains("192.168.1.10"));
        assert!(hosts.contains("127.0.0.1"));
        assert!(hosts.contains("192.168.1.20"));

        let mut target = HashSet::new();
        target.insert("192.168.1.20".to_string());
        assert!(reg.stop_for_hosts(&target, false));
        assert!(!stop_a.load(Ordering::Relaxed));
        assert!(stop_b.load(Ordering::Relaxed));

        reg.remove(id_b);
        assert_eq!(reg.count(), 1);
        reg.stop_all();
        assert!(stop_a.load(Ordering::Relaxed));
        reg.remove(id_a);
        assert_eq!(reg.count(), 0);
    }

    #[test]
    fn udp_bridge_worker_relays_handshake_video_audio_input_and_clean_close() {
        let mut host_tp = UdpTransport::bind_local("127.0.0.1:0", 11).unwrap();
        let host_addr = host_tp.local_addr().unwrap();

        let host_thread = std::thread::spawn(move || {
            let mut host_opener = Opener::plain();
            let mut host_sealer = Sealer::plain();
            let (peer, _prefs) = session::wait_host_hello(
                &mut host_tp,
                &mut host_opener,
                &mut host_sealer,
                60,
                (1920, 1080),
                Duration::from_secs(3),
            )
            .expect("host must receive Hello");

            let cfg = control::Msg::config(1920, 1080, 60, 16_000_000, 4);
            let mut pkt = Vec::new();
            host_sealer.seal(Kind::Control, &control::encode(&cfg), &mut pkt);
            host_tp.send_packet_to(&pkt, peer).unwrap();

            // Send one IDR H.264 AU with SPS/PPS and one 48kHz stereo audio packet
            let idr_au = [
                0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, 0, 0, 0,
                1, 0x65, 0x88, 0x84,
            ];
            let mut packetizer = wire::video::Packetizer::new();
            packetizer
                .packetize(&idr_au, 1, 1000, true, 2, wire::video::DEFAULT_SHARD_PAYLOAD)
                .unwrap();
            for body in packetizer.packets() {
                host_sealer.seal(Kind::Video, body, &mut pkt);
                host_tp.send_packet_to(&pkt, peer).unwrap();
            }

            let pcm = vec![0x12u8; wire::audio::PCM_BYTES];
            let mut abody = Vec::new();
            wire::audio::encode(1, wire::audio::SAMPLE_RATE, wire::audio::CHANNELS, &pcm, &mut abody)
                .unwrap();
            host_sealer.seal(Kind::Audio, &abody, &mut pkt);
            host_tp.send_packet_to(&pkt, peer).unwrap();

            // Expect key input transition, send ReliableInput::Ack, then wait for Reset + Close
            let mut rbuf = vec![0u8; 2048];
            let mut saw_key = false;
            let mut saw_close = false;
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline && !saw_close {
                match host_tp.recv_packet_from(&mut rbuf) {
                    Ok((n, from)) if from == peer => {
                        let Ok((kind, body)) = host_opener.open(&rbuf[..n]) else {
                            continue;
                        };
                        match kind {
                            Kind::Input => {
                                if let Some(ReliableInput::Transition { seq, event }) =
                                    ReliableInput::decode(&body)
                                {
                                    if matches!(
                                        event,
                                        InputEvent::Key {
                                            scan_code: 0x001e,
                                            pressed: true
                                        }
                                    ) {
                                        saw_key = true;
                                    }
                                    let ack = ReliableInput::Ack { through: seq }.encode().unwrap();
                                    host_sealer.seal(Kind::Input, &ack, &mut pkt);
                                    let _ = host_tp.send_packet_to(&pkt, peer);
                                }
                            }
                            Kind::Control => {
                                if matches!(control::decode(&body), Some(control::Msg::Close { .. }))
                                {
                                    saw_close = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => continue,
                }
            }
            (saw_key, saw_close)
        });

        let stop = Arc::new(AtomicBool::new(false));
        let handles: Arc<Mutex<Option<LiveHandles>>> = Arc::new(Mutex::new(None));
        let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<Message>(32);
        let (video_tx, mut video_rx) = mpsc::channel::<Vec<u8>>(8);
        let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(8);

        let target = BridgeTarget {
            udp_addr: host_addr,
            display_addr: host_addr.to_string(),
            host_key: "127.0.0.1".into(),
            is_self: true,
            is_android_hint: false,
            fps: 60,
            bitrate: 16_000_000,
            parity: 4,
            audio_mode: control::AudioMode::Viewer,
            display: None,
            virtual_display_mode: control::VirtualDisplayMode::Off,
            virtual_displays: None,
            init_width: None,
            init_height: None,
            adaptive_summary: None,
            need_start_self_host: false,
        };

        let worker_stop = Arc::clone(&stop);
        let worker_handles = Arc::clone(&handles);
        let worker_audio_codec = Arc::new(AtomicU8::new(WsAudioCodec::Pcm as u8));
        let worker = std::thread::spawn(move || {
            run_udp_bridge_worker(
                target,
                worker_stop,
                worker_handles,
                worker_audio_codec,
                ctrl_tx,
                video_tx,
                audio_tx,
                None,
            );
        });

        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let ready_msg = tokio::time::timeout(Duration::from_secs(2), ctrl_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let Message::Text(txt) = ready_msg else {
                panic!("expected ready JSON");
            };
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            assert_eq!(v["t"], "ready");
            assert_eq!(v["w"], 1920);
            assert_eq!(v["h"], 1080);

            let vframe = tokio::time::timeout(Duration::from_secs(2), video_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(vframe[0], WS_BIN_VIDEO);
            assert_eq!(vframe[1] & VIDEO_FLAG_IDR, VIDEO_FLAG_IDR);

            let aframe = tokio::time::timeout(Duration::from_secs(2), audio_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(aframe[0], WS_BIN_AUDIO);
            assert_eq!(
                u32::from_le_bytes(aframe[5..9].try_into().unwrap()),
                wire::audio::SAMPLE_RATE
            );

            // Inject a key transition through the live InputSender
            handles
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .input
                .send(InputEvent::Key {
                    scan_code: 0x001e,
                    pressed: true,
                })
                .unwrap();
            tokio::time::sleep(Duration::from_millis(60)).await;
            stop.store(true, Ordering::Relaxed);
        });

        worker.join().unwrap();
        let (saw_key, saw_close) = host_thread.join().unwrap();
        assert!(saw_key, "host must receive relayed key event");
        assert!(saw_close, "host must receive clean Close on web disconnect");
    }

    #[test]
    fn audio_coalescer_batches_chunks_and_suppresses_silence() {
        let mut c = AudioCoalescer::new();
        let t0 = Instant::now();
        let silence = vec![0u8; 960];
        // Pure silence before any audible audio is suppressed completely
        assert!(c.push(1, 48_000, 2, &silence, t0).is_none());
        assert!(c.flush_if_due(t0 + Duration::from_millis(50)).is_none());

        // Audible 48kHz stereo PCM is coalesced into >= 20ms (3840 B) batches
        let audible = vec![0x20u8; 1920];
        assert!(c.push(2, 48_000, 2, &audible, t0 + Duration::from_millis(60)).is_none());
        let out = c
            .push(3, 48_000, 2, &audible, t0 + Duration::from_millis(70))
            .expect("second 10ms chunk must emit a 20ms batch");
        assert_eq!(out[0], WS_BIN_AUDIO);
        assert_eq!(out.len(), 10 + 3840);

        // Silence > 200ms after last audible sound is suppressed again
        assert!(c.push(4, 48_000, 2, &silence, t0 + Duration::from_millis(320)).is_none());
    }

    #[test]
    fn audio_coalescer_qoa_mode_encodes_wire_frame_and_roundtrips() {
        use std::f64::consts::PI;

        let mut c = AudioCoalescer::with_codec(WsAudioCodec::Qoa);
        let t0 = Instant::now();
        let rate = 48_000u32;
        let channels = 2u8;

        // Build 20 ms (960 stereo samples) split into two 10 ms (480-sample) s16le chunks.
        let mut orig_samples = Vec::with_capacity(960 * 2);
        let mut pcm_bytes = Vec::with_capacity(960 * 4);
        for i in 0..960 {
            let t = i as f64 / f64::from(rate);
            let l = (18_000.0 * (2.0 * PI * 440.0 * t).sin()).round() as i16;
            let r = (18_000.0 * (2.0 * PI * 880.0 * t).sin()).round() as i16;
            orig_samples.push(l);
            orig_samples.push(r);
            pcm_bytes.extend_from_slice(&l.to_le_bytes());
            pcm_bytes.extend_from_slice(&r.to_le_bytes());
        }

        let half = pcm_bytes.len() / 2;
        assert!(c.push(41, rate, channels, &pcm_bytes[..half], t0).is_none());
        let framed = c
            .push(42, rate, channels, &pcm_bytes[half..], t0 + Duration::from_millis(10))
            .expect("second 10ms chunk must emit a 20ms QOA batch");

        assert_eq!(framed[0], WS_BIN_AUDIO_QOA);
        assert_eq!(u32::from_le_bytes(framed[1..5].try_into().unwrap()), 41);
        assert_eq!(u32::from_le_bytes(framed[5..9].try_into().unwrap()), rate);
        assert_eq!(framed[9], channels);
        assert_eq!(
            framed.len(),
            10 + 808,
            "20ms 48kHz stereo QOA wire packet must be 10B header + 808B QOA frame"
        );

        let decoded = crate::qoa::decode_qoa_frame(&framed[10..]).expect("valid QOA payload");
        assert_eq!(decoded.rate, rate);
        assert_eq!(decoded.channels, channels);
        assert_eq!(decoded.samples, 960);

        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        for (&a, &b) in orig_samples.iter().zip(decoded.pcm.iter()) {
            let af = f64::from(a);
            let diff = af - f64::from(b);
            sig_pow += af * af;
            err_pow += diff * diff;
        }
        let snr_db = 10.0 * (sig_pow / err_pow.max(1e-9)).log10();
        assert!(snr_db >= 30.0, "coalesced QOA roundtrip SNR too low: {snr_db:.2} dB");

        // Mute reset clears LMS state while preserving QOA codec mode.
        c.reset();
        assert_eq!(c.codec(), WsAudioCodec::Qoa);
        assert!(c
            .push(50, rate, channels, &pcm_bytes[..half], t0 + Duration::from_millis(500))
            .is_none());
        let after_reset = c
            .push(51, rate, channels, &pcm_bytes[half..], t0 + Duration::from_millis(510))
            .expect("must still emit QOA after reset");
        assert_eq!(after_reset[0], WS_BIN_AUDIO_QOA);
        assert_eq!(
            &after_reset[10..],
            &framed[10..],
            "reset() must restore fresh LMS state for identical QOA frame output"
        );

        // Switching back to PCM emits WS_BIN_AUDIO.
        c.set_codec(WsAudioCodec::Pcm);
        assert!(c
            .push(60, rate, channels, &pcm_bytes[..half], t0 + Duration::from_millis(520))
            .is_none());
        let pcm_out = c
            .push(61, rate, channels, &pcm_bytes[half..], t0 + Duration::from_millis(530))
            .expect("must emit PCM after switching codec");
        assert_eq!(pcm_out[0], WS_BIN_AUDIO);
        assert_eq!(pcm_out.len(), 10 + 3840);
    }

    #[test]
    fn parses_set_audio_codec_client_messages_and_encodes_qoa_header() {
        let qoa_cmd = parse_client_json_msg(r#"{"t":"set_audio_codec","codec":"qoa"}"#)
            .expect("standard t-tagged set_audio_codec must parse");
        assert!(matches!(qoa_cmd, ClientJsonMsg::SetAudioCodec { codec } if codec == "qoa"));

        let fallback_cmd = parse_client_json_msg(r#"{"type":"set_audio_codec","codec":"pcm"}"#)
            .expect("type-tagged fallback must also parse");
        assert!(matches!(fallback_cmd, ClientJsonMsg::SetAudioCodec { codec } if codec == "pcm"));

        assert_eq!(WsAudioCodec::parse("qoa"), Some(WsAudioCodec::Qoa));
        assert_eq!(WsAudioCodec::parse("QOA"), Some(WsAudioCodec::Qoa));
        assert_eq!(WsAudioCodec::parse("pcm"), Some(WsAudioCodec::Pcm));
        assert_eq!(WsAudioCodec::parse("opus"), None);

        let wire = encode_ws_audio_qoa_frame(99, 48_000, 2, &[0xaa, 0xbb, 0xcc]);
        assert_eq!(wire[0], WS_BIN_AUDIO_QOA);
        assert_eq!(u32::from_le_bytes(wire[1..5].try_into().unwrap()), 99);
        assert_eq!(u32::from_le_bytes(wire[5..9].try_into().unwrap()), 48_000);
        assert_eq!(wire[9], 2);
        assert_eq!(&wire[10..], &[0xaa, 0xbb, 0xcc]);
    }
}

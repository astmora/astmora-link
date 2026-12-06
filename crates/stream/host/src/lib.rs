#![allow(clippy::all)]
//! MoraDesk 被控端（Linux/niri + wlr-screencopy + VAAPI，Windows + WGC + MFT）。
//! 免鉴权直连（开发期约定）：client HELLO → host CONFIG → 出流。
//!
//! moradesk 被控端核心逻辑（apps/app 单二进制复用）。

use anyhow::{Context, Result};
#[cfg(target_os = "linux")]
use capture::LinuxCapture;
use media::FrameSource;
use metrics::Clock;
use session::clipboard::ClipboardSync;
use session::control::CursorShape;
use session::host_ingress::{
    EndReason, HostControlEvent, HostIngress, InputDisposition, ShardRetransmitCache,
    MAX_PENDING_REPORTS,
};
use session::input_dispatch::PacketSender;
use session::{control, Transport, UdpTransport};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use vaapi::Encoder;
#[cfg(windows)]
use winmedia::MftEncoder;
#[cfg(windows)]
use winmedia::WgcCapture;
use wire::{Kind, Opener, Sealer};
mod stream_media;
mod system_audio;

#[cfg(windows)]
const WINDOWS_CAPTURE_MAX_W: u32 = 3840;
#[cfg(windows)]
const WINDOWS_CAPTURE_MAX_H: u32 = 2160;
#[cfg(windows)]
const WINDOWS_4K_BITRATE: u32 = 50_000_000;

/// 静止桌面不再产生 WGC 帧。超过这个间隔没有发出视频时重新请求 IDR，
/// 采集侧会把缓存帧再编码一次，主控不至于停在黑屏或旧画面上。
const VIDEO_KEEPALIVE: Duration = Duration::from_secs(1);

/// One frame may be sent faster than the encoder target so a 4K keyframe
/// does not occupy a whole second, but not at the 120 Mb/s ceiling. Dumping
/// every shard back to back overflowed this path and the viewer stalled.
const FRAME_SEND_BUDGET: Duration = Duration::from_millis(8);
const FRAME_EMIT_CAP: u32 = 120_000_000;
/// Larger shard payload for Direct LAN and loopback Ch1 P2P proxy paths (fits comfortably
/// inside 1280B/1472B PMTU even with Ch1 + P2P encapsulation), cutting per-frame packet count
/// and Reed-Solomon FEC work by ~35%. Falls back to 800B (`0`) on 100.64.0.0/10 TUN peers.
const DIRECT_SHARD_PAYLOAD: usize = 1080;

fn shard_payload_for_peer(peer: std::net::SocketAddr) -> usize {
    match peer.ip() {
        std::net::IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            // MoraLink overlay TUN peers (10.123.45.0/24 or legacy 100.64.0.0/10) keep 800B shards for TUN MTU.
            if (a == 10 && b == 123 && c == 45) || (a == 100 && (64..=127).contains(&b)) {
                0
            } else {
                DIRECT_SHARD_PAYLOAD
            }
        }
        std::net::IpAddr::V6(_) => DIRECT_SHARD_PAYLOAD,
    }
}

/// Scales P-frame FEC parity proportionally (~20% of data shards) while keeping full configured
/// parity on IDR keyframes so small P-frames do not waste 80-115% overhead on redundant shards.
fn adaptive_parity_for_au(au_len: usize, is_idr: bool, max_parity: u8, shard_payload: usize) -> u8 {
    if max_parity == 0 {
        return 0;
    }
    if is_idr {
        return max_parity;
    }
    let sp = if shard_payload == 0 {
        wire::video::DEFAULT_SHARD_PAYLOAD
    } else {
        shard_payload
    };
    let k = au_len.div_ceil(sp).max(1);
    let scaled = k.saturating_add(4) / 5;
    scaled.clamp(1, usize::from(max_parity)) as u8
}

fn frame_emit_bps(target_bps: u32, frame_bytes: usize) -> u32 {
    let budget_ns = u64::try_from(FRAME_SEND_BUDGET.as_nanos())
        .unwrap_or(u64::MAX)
        .max(1);
    let need = u32::try_from((frame_bytes as u64).saturating_mul(8_000_000_000) / budget_ns)
        .unwrap_or(u32::MAX);
    let cap = target_bps.max(FRAME_EMIT_CAP);
    target_bps.max(need).min(cap).max(1)
}

/// Space shards at `bps`. Only sub-10 µs gaps are effectively a LAN burst.
/// Avoids burning 100% of a CPU core in a busy spin loop (critical on VMs/soft-encode hosts).
fn pace_video_datagram(len: usize, bps: u32, not_before: &mut Instant) {
    if bps == 0 || len == 0 {
        return;
    }
    let gap_ns = (len as u64).saturating_mul(8_000_000_000) / u64::from(bps);
    if gap_ns < 10_000 {
        return;
    }
    let gap = Duration::from_nanos(gap_ns);
    let deadline = *not_before;
    while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
        if rem >= Duration::from_micros(1_500) {
            std::thread::sleep(rem - Duration::from_micros(500));
        } else if rem >= Duration::from_micros(100) {
            std::thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
    *not_before = Instant::now() + gap;
}

/// One encoded frame, already packetized. The session thread must not wait
/// for these datagrams: encode (~17 ms at 1080p) plus a full paced send
/// (~19 ms) was the whole frame interval.
struct PacedVideo {
    packets: Arc<Vec<Vec<u8>>>,
    trace_id: u64,
    pace_bps: u32,
}

/// Single-slot bounded channel: encode of frame N+1 overlaps the paced wire send of frame N
/// without stalling `serve_worker` on the sender thread's final shard, while capping wire queue
/// depth strictly to 1 frame.
fn spawn_paced_video_sender(
    outgoing: session::input_dispatch::PacketSender,
    trace: metrics::TraceLog,
    clock: Arc<Clock>,
) -> Result<(mpsc::SyncSender<PacedVideo>, JoinHandle<()>, Arc<AtomicU32>)> {
    let (tx, rx) = mpsc::sync_channel::<PacedVideo>(1);
    let failures = Arc::new(AtomicU32::new(0));
    let fail = Arc::clone(&failures);
    let handle = std::thread::Builder::new()
        .name("moradesk-video-send".into())
        .spawn(move || {
            let mut pace_at = Instant::now();
            while let Ok(frame) = rx.recv() {
                let mut send_err = false;
                for packet in frame.packets.iter() {
                    pace_video_datagram(packet.len(), frame.pace_bps, &mut pace_at);
                    if outgoing.send(Kind::Video, packet).is_err() {
                        send_err = true;
                        break;
                    }
                }
                if send_err {
                    fail.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                fail.store(0, Ordering::Relaxed);
                trace.mark(frame.trace_id, metrics::Stage::Send, clock.now_us());
            }
        })
        .context("视频发送线程")?;
    Ok((tx, handle, failures))
}

fn video_keepalive_due(last_sent: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_sent) >= VIDEO_KEEPALIVE
}

#[derive(Clone, Debug)]
pub struct ServeOpts {
    pub port: u16,
    /// Local IP to bind the UDP stream listener to (defaults to `"0.0.0.0"` for standalone CLI;
    /// `astmora-node` passes `"127.0.0.1"` so all remote traffic enters through zero-trust PeerLink).
    pub bind_addr: String,
    /// Defer screen capture and audio loopback initialization until the first viewer connects,
    /// and release capture immediately when idle to avoid 24/7 GPU/PipeWire/WASAPI wakeups.
    pub lazy_capture: bool,
    pub fps: u32,
    pub bitrate: u32,
    pub parity: u8,
    pub va_device: Option<String>,
    pub duration_sec: u64,
    /// Windows capture size cap; does not alter the remote display mode.
    pub max_width: u32,
    pub max_height: u32,
    /// Active display name from list-displays; no cross-display fallback.
    pub capture_display: Option<String>,
    /// Composite cursor onto captured frames instead of cursor-shape sync only.
    pub capture_cursor: bool,
    pub json: Option<String>,
    pub warmup_frames: usize,
    /// Opt-in Linux VAAPI experiment; target is capped by session negotiation.
    pub adaptive_bitrate: bool,
}

impl Default for ServeOpts {
    fn default() -> Self {
        Self {
            port: 5556,
            bind_addr: "0.0.0.0".into(),
            lazy_capture: false,
            fps: 60,
            bitrate: 32_000_000,
            parity: 8,
            va_device: None,
            duration_sec: 0,
            max_width: 3840,
            max_height: 2160,
            capture_display: None,
            capture_cursor: false,
            json: None,
            warmup_frames: 300,
            adaptive_bitrate: false,
        }
    }
}
impl ServeOpts {
    pub fn validate(&self) -> Result<()> {
        media::bitrate::validate_bitrate(self.bitrate)?;
        if let Some(name) = &self.capture_display {
            anyhow::ensure!(
                !name.is_empty() && !name.contains('\0'),
                "invalid capture display name"
            );
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        anyhow::ensure!(
            self.capture_display.is_none(),
            "--capture-display requires Linux or Windows"
        );
        #[cfg(not(any(windows, target_os = "linux")))]
        anyhow::ensure!(
            !self.adaptive_bitrate,
            "--adaptive-bitrate requires Linux VAAPI or Windows hardware encode"
        );
        anyhow::ensure!((1..=240).contains(&self.fps), "fps must be in 1..=240");
        anyhow::ensure!(
            self.max_width >= 64 && self.max_height >= 64,
            "capture size cap must be >=64"
        );
        Ok(())
    }
}

#[cfg(test)]
mod option_tests {
    use super::*;
    #[test]
    fn video_keepalive_waits_one_second_without_a_sent_frame() {
        let start = Instant::now();
        assert!(!video_keepalive_due(start, start));
        assert!(!video_keepalive_due(
            start,
            start + Duration::from_millis(999)
        ));
        assert!(video_keepalive_due(start, start + VIDEO_KEEPALIVE));
    }
    #[test]
    fn a_large_keyframe_is_capped_and_a_small_frame_stays_at_the_target() {
        assert_eq!(frame_emit_bps(2_000_000, 400_000), FRAME_EMIT_CAP);
        assert_eq!(frame_emit_bps(32_000_000, 16_000), 32_000_000);
    }
    #[test]
    fn adaptive_bitrate_is_explicit_and_platform_gated() {
        let opts = ServeOpts {
            adaptive_bitrate: true,
            ..Default::default()
        };
        #[cfg(any(windows, target_os = "linux"))]
        assert!(opts.validate().is_ok());
        #[cfg(not(any(windows, target_os = "linux")))]
        assert!(opts.validate().is_err());
    }
    #[test]
    fn capture_display_is_explicit_and_platform_gated() {
        let mut opts = ServeOpts::default();
        assert!(opts.capture_display.is_none());
        opts.capture_display = Some(r"\\.\DISPLAY2".into());
        #[cfg(any(windows, target_os = "linux"))]
        assert!(opts.validate().is_ok());
        #[cfg(not(any(windows, target_os = "linux")))]
        assert!(opts.validate().is_err());
        opts.capture_display = Some(String::new());
        assert!(opts.validate().is_err());
    }

    #[test]
    fn adaptive_parity_scales_p_frames_and_preserves_idr_protection() {
        assert_eq!(adaptive_parity_for_au(8_000, true, 8, 1080), 8);
        assert_eq!(adaptive_parity_for_au(8_000, false, 8, 1080), 2);
        assert_eq!(adaptive_parity_for_au(1_000, false, 8, 1080), 1);
        assert_eq!(adaptive_parity_for_au(50_000, false, 8, 1080), 8);
        assert_eq!(adaptive_parity_for_au(8_000, false, 0, 1080), 0);
        assert_eq!(
            shard_payload_for_peer("127.0.0.1:63006".parse().unwrap()),
            DIRECT_SHARD_PAYLOAD
        );
        assert_eq!(
            shard_payload_for_peer("192.168.31.110:50000".parse().unwrap()),
            DIRECT_SHARD_PAYLOAD
        );
        assert_eq!(
            shard_payload_for_peer("100.64.0.5:50000".parse().unwrap()),
            0
        );
    }
}

/// Read-only enumeration in the calling desktop session; does not open capture.
pub fn list_displays() -> Result<()> {
    #[cfg(windows)]
    {
        let displays = winmedia::capture_displays()?;
        anyhow::ensure!(!displays.is_empty(), "no active display sources in this session; run list-displays in the interactive desktop session");
        for display in displays {
            println!(
                "device={} size={}x{} origin={},{} primary={} reported_integer_hz={}",
                display.device_name,
                display.width,
                display.height,
                display.left,
                display.top,
                display.primary,
                display
                    .reported_integer_hz
                    .map_or_else(|| "unknown".into(), |hz| hz.to_string())
            );
        }
        println!("current_session_only=true; refresh is a driver report, not measured scan-out");
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let displays = capture::capture_displays()?;
        anyhow::ensure!(!displays.is_empty(), "no active Wayland display outputs");
        for display in displays {
            println!(
                "device={} size={}x{} origin={},{} primary={} reported_integer_hz={}",
                display.name,
                display.width,
                display.height,
                display.x,
                display.y,
                display.primary,
                display
                    .hz
                    .map_or_else(|| "unknown".into(), |hz| hz.to_string())
            );
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    anyhow::bail!("list-displays requires Linux or Windows")
}

pub fn enumerate_displays() -> Result<Vec<control::DisplayInfo>> {
    #[cfg(target_os = "linux")]
    {
        Ok(capture::capture_displays()?
            .into_iter()
            .map(|d| control::DisplayInfo {
                name: d.name,
                width: d.width,
                height: d.height,
                hz: d.hz,
                primary: d.primary,
            })
            .collect())
    }
    #[cfg(windows)]
    {
        Ok(winmedia::capture_displays()?
            .into_iter()
            .map(|d| control::DisplayInfo {
                name: d.device_name,
                width: d.width,
                height: d.height,
                hz: d.reported_integer_hz,
                primary: d.primary,
            })
            .collect())
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    anyhow::bail!("unsupported platform")
}

fn cap_fps_for_display_hz(requested_fps: u32, display_hz: Option<u32>) -> u32 {
    match display_hz {
        Some(hz) if (24..=240).contains(&hz) && requested_fps > hz => hz,
        _ => requested_fps,
    }
}

#[cfg(target_os = "linux")]
fn cap_linux_fps_to_display(
    requested_fps: u32,
    active_display: Option<&str>,
) -> (u32, Option<(String, u32)>) {
    let Ok(displays) = enumerate_displays() else {
        return (requested_fps, None);
    };
    let matched = active_display
        .and_then(|target| {
            displays
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(target))
        })
        .or_else(|| displays.iter().find(|d| d.primary))
        .or_else(|| displays.first());
    let Some(display) = matched else {
        return (requested_fps, None);
    };
    let capped = cap_fps_for_display_hz(requested_fps, display.hz);
    if capped < requested_fps {
        (capped, Some((display.name.clone(), capped)))
    } else {
        (requested_fps, None)
    }
}

struct HostClipboard {
    #[cfg(target_os = "linux")]
    watcher: Option<capture::ClipboardWatcher>,
    #[cfg(windows)]
    watcher: Option<winmedia::ClipboardWatcher>,
}

impl HostClipboard {
    fn new() -> Self {
        Self {
            #[cfg(any(target_os = "linux", windows))]
            watcher: {
                #[cfg(target_os = "linux")]
                {
                    Some(capture::ClipboardWatcher::start())
                }
                #[cfg(windows)]
                {
                    Some(winmedia::ClipboardWatcher::start())
                }
            },
        }
    }

    fn poll_local(&self) -> Option<String> {
        #[cfg(any(target_os = "linux", windows))]
        {
            self.watcher.as_ref().and_then(|w| w.poll_local())
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        None
    }

    fn set_remote(&self, text: String) {
        #[cfg(any(target_os = "linux", windows))]
        if let Some(w) = &self.watcher {
            w.set_remote(text);
        }
    }
}

struct HostCursor {
    #[cfg(windows)]
    sensor: winmedia::CursorSensor,
    #[cfg(windows)]
    capture_cursor: bool,
    sent_initial: bool,
}

impl HostCursor {
    fn new(_capture_cursor: bool) -> Self {
        Self {
            #[cfg(windows)]
            sensor: winmedia::CursorSensor::new(),
            #[cfg(windows)]
            capture_cursor: _capture_cursor,
            sent_initial: false,
        }
    }

    fn poll(&mut self) -> Option<CursorShape> {
        #[cfg(windows)]
        if !self.capture_cursor {
            return self.sensor.poll();
        }
        if !self.sent_initial {
            self.sent_initial = true;
            return Some(CursorShape::Default);
        }
        None
    }

    fn set_capture_cursor(&mut self, _enabled: bool) {
        #[cfg(windows)]
        if self.capture_cursor != _enabled {
            self.capture_cursor = _enabled;
            if !_enabled {
                self.sensor.reset();
            }
        }
    }
}

#[derive(Default)]
struct ResolutionGuard {
    #[cfg(target_os = "linux")]
    originals: Vec<(String, capture::OriginalOutputMode)>,
    #[cfg(windows)]
    originals: Vec<(String, winmedia::OriginalDisplayMode)>,
}

impl ResolutionGuard {
    fn set_resolution(
        &mut self,
        display: Option<&str>,
        w: u16,
        h: u16,
        scale: Option<u16>,
    ) -> Result<String> {
        #[cfg(target_os = "linux")]
        {
            let (chosen, orig) =
                capture::set_display_resolution_and_scale(display, w, h, scale)?;
            let name = chosen.name;
            if !self
                .originals
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                self.originals.push((name.clone(), orig));
            }
            Ok(name)
        }
        #[cfg(windows)]
        {
            let (chosen, orig) = winmedia::set_display_resolution_and_scale(display, w, h, scale)?;
            let name = chosen.device_name;
            if let Some((_, existing)) = self
                .originals
                .iter_mut()
                .find(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                if existing.dpi_restore.is_none() && orig.dpi_restore.is_some() {
                    existing.dpi_restore = orig.dpi_restore;
                }
            } else {
                self.originals.push((name.clone(), orig));
            }
            Ok(name)
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = (display, w, h, scale);
            anyhow::bail!("resolution change requires Linux or Windows")
        }
    }

    fn restore_all(&mut self) -> bool {
        self.restore_excluding(&[])
    }

    fn restore_excluding(&mut self, skip: &[String]) -> bool {
        let should_skip = |name: &str| skip.iter().any(|s| s.eq_ignore_ascii_case(name));
        #[cfg(target_os = "linux")]
        {
            let mut restored = false;
            while let Some((name, orig)) = self.originals.pop() {
                if should_skip(&name) {
                    continue;
                }
                restored = true;
                if let Err(e) = capture::restore_display_resolution(&orig) {
                    eprintln!("恢复显示器 {name} 分辨率失败: {e:#}");
                }
            }
            restored
        }
        #[cfg(windows)]
        {
            let mut restored = false;
            while let Some((name, orig)) = self.originals.pop() {
                if should_skip(&name) {
                    continue;
                }
                restored = true;
                if let Err(e) = winmedia::restore_display_resolution(&orig) {
                    eprintln!("恢复显示器 {name} 分辨率失败: {e:#}");
                }
            }
            restored
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = should_skip;
            false
        }
    }
}

impl Drop for ResolutionGuard {
    fn drop(&mut self) {
        let _ = self.restore_all();
    }
}

struct HostAudioGuard {
    #[cfg(windows)]
    inner: winmedia::AudioRouteGuard,
}

impl HostAudioGuard {
    fn new() -> Self {
        Self {
            #[cfg(windows)]
            inner: winmedia::AudioRouteGuard::new(),
        }
    }

    fn apply(&mut self, mode: control::AudioMode) {
        #[cfg(windows)]
        self.inner.apply(mode);
        #[cfg(not(windows))]
        let _ = mode;
    }
}

fn send_displays_update(outgoing: &PacketSender, active: Option<String>) {
    match enumerate_displays() {
        Ok(displays) => {
            let active = active
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    displays
                        .iter()
                        .find(|d| d.primary)
                        .or_else(|| displays.first())
                        .map(|d| d.name.clone())
                })
                .unwrap_or_default();
            let msg = control::Msg::Displays {
                v: 1,
                displays,
                active,
            };
            let _ = outgoing.send(Kind::Control, &control::encode(&msg));
        }
        Err(e) => eprintln!("枚举显示源失败: {e:#}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn reopen_and_broadcast(
    media: &mut stream_media::StreamMedia,
    session_media_opts: &ServeOpts,
    clock: &Arc<Clock>,
    bitrate: u32,
    cfg: &mut control::Msg,
    ingress: &HostIngress,
    retransmit_cache: &Arc<std::sync::Mutex<ShardRetransmitCache>>,
    outgoing: &PacketSender,
    idr_hint: &Arc<AtomicBool>,
    fps: u32,
    cfg_bitrate: u32,
    parity: u8,
) -> Result<(u16, u16)> {
    let (nw, nh, actual_codec) = media.reopen(session_media_opts, clock.clone(), bitrate)?;
    retransmit_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *cfg = control::Msg::config_with_codec(nw, nh, fps, cfg_bitrate, parity, Some(actual_codec));
    ingress.update_config(cfg.clone());
    let _ = outgoing.send(Kind::Control, &control::encode(cfg));
    send_displays_update(outgoing, media.active_display_name());
    idr_hint.store(true, Ordering::Relaxed);
    Ok((nw, nh))
}

#[cfg(target_os = "linux")]
pub fn doctor() -> Result<()> {
    use media::{GpuFrame, VideoEncoder};

    let clock = Clock::shared();
    println!(
        "[doctor] Wayland: {}",
        std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "<未设置>".into())
    );
    let mut captured: Option<(GpuFrame, media::FrameMeta, u16, u16)> = None;
    match LinuxCapture::connect(clock.clone(), 60) {
        Ok(mut cap) => {
            let (w, h) = cap.dims();
            let backend = cap.backend_name();
            let disp = cap.display_name().to_string();
            if let Some((frame, meta)) = cap.next_frame(Instant::now()) {
                let luma_info = match &frame {
                    GpuFrame::CpuNv12(nv) => {
                        let y_len = (usize::from(nv.width) * usize::from(nv.height)).min(nv.data.len());
                        let y_slice = &nv.data[..y_len];
                        if y_slice.is_empty() {
                            "empty".to_string()
                        } else {
                            let mut min_y = u8::MAX;
                            let mut max_y = 0u8;
                            let mut sum_y = 0u64;
                            for &px in y_slice {
                                min_y = min_y.min(px);
                                max_y = max_y.max(px);
                                sum_y += u64::from(px);
                            }
                            let avg_y = sum_y / (y_slice.len() as u64);
                            format!("y_luma min={min_y} max={max_y} avg={avg_y}")
                        }
                    }
                    _ => "non-nv12".to_string(),
                };
                println!("[doctor] 采集: {backend} OK {w}x{h} (display={disp}, {luma_info})");
                captured = Some((frame, meta, w, h));
            } else {
                println!("[doctor] 采集: {backend} 连接成功 {w}x{h} 但抓取首帧失败 (display={disp})");
            }
        }
        Err(e) => println!("[doctor] 采集: 失败 {e:#}"),
    }
    let (enc_w, enc_h) = captured
        .as_ref()
        .map(|(_, _, w, h)| (*w, *h))
        .unwrap_or((1920, 1080));
    for d in vaapi::probe_devices() {
        match Encoder::with_device(
            vaapi::Backend::VAAPI,
            enc_w,
            enc_h,
            60,
            32_000_000,
            d.as_deref(),
        ) {
            Ok(mut enc) => {
                if let Some((frame, meta, _, _)) = captured.take() {
                    let au = enc
                        .encode(frame, meta, true)
                        .context("doctor H.264 编码首帧失败")?;
                    anyhow::ensure!(!au.data.is_empty(), "doctor H.264 编码输出空帧");
                    println!(
                        "[doctor] 编码: h264_vaapi OK (device={:?}, idr_bytes={})",
                        d,
                        au.data.len()
                    );
                } else {
                    println!("[doctor] 编码: h264_vaapi OK (device={:?})", d);
                }
                return Ok(());
            }
            Err(e) => println!("[doctor] 编码: device={:?} 失败: {e}", d),
        }
    }
    anyhow::bail!("无可用 VAAPI 设备")
}

#[cfg(windows)]
pub fn doctor() -> Result<()> {
    let clock = Clock::shared();
    winmedia::com_init();
    let cap_keep = match WgcCapture::new(
        clock.clone(),
        60,
        WINDOWS_CAPTURE_MAX_W,
        WINDOWS_CAPTURE_MAX_H,
    ) {
        Ok(cap) => {
            let (w, h) = cap.dims();
            let (sw, sh) = cap.src_dims();
            println!("[doctor] 采集: WGC OK {sw}x{sh} -> {w}x{h}");
            Some(cap)
        }
        Err(e) => {
            println!("[doctor] 采集: 失败 {e:#}");
            None
        }
    };
    let dxgi_mgr = cap_keep.as_ref().and_then(|c| c.dxgi_manager());
    let audio_info = winmedia::probe_render_loopback();
    let enc_res = match unsafe {
        MftEncoder::new_with_d3d(
            WINDOWS_CAPTURE_MAX_W,
            WINDOWS_CAPTURE_MAX_H,
            60,
            WINDOWS_4K_BITRATE,
            dxgi_mgr,
        )
    } {
        Ok(enc) => {
            println!(
                "[doctor] 编码: {} (hw={} d3d11={})",
                enc.backend_name(),
                enc.is_hardware(),
                enc.is_d3d11_hardware()
            );
            Ok(())
        }
        Err(e) => Err(anyhow::anyhow!("MFT 编码器失败: {e:#}")),
    };
    match audio_info {
        Ok(info) => println!("[doctor] 音频: WASAPI 环回 OK ({info})"),
        Err(e) => println!("[doctor] 音频: 暂不可用 ({e:#})"),
    }
    enc_res
}

#[cfg(target_os = "linux")]
fn open_encoder(
    va_device: Option<&str>,
    w: u16,
    h: u16,
    fps: u32,
    bitrate: u32,
    rate_control: vaapi::RateControl,
    codec: control::VideoCodec,
) -> Result<Encoder> {
    let backend = match codec {
        control::VideoCodec::H264 => vaapi::Backend::VAAPI,
        control::VideoCodec::Hevc => vaapi::Backend::VaapiHevc,
    };
    let devices: Vec<Option<String>> = match va_device {
        Some(d) => vec![Some(d.to_string())],
        None => vaapi::probe_devices(),
    };
    for d in &devices {
        if let Ok(e) = Encoder::with_rate_control(
            backend,
            w,
            h,
            fps,
            bitrate,
            d.as_deref(),
            rate_control,
        ) {
            return Ok(e);
        }
    }
    anyhow::bail!(
        "无可用 VAAPI {} 编码设备（已尝试 {:?}）",
        codec.as_str(),
        devices
    )
}

fn ts() -> String {
    let now = std::time::SystemTime::now();
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (h, m, sec) = ((secs / 3600 + 8) % 24, (secs / 60) % 60, secs % 60);
    format!("[{h:02}:{m:02}:{sec:02}]")
}

/// Windows：忽略控制台控制事件（Ctrl+C / Ctrl+Break / 关闭窗口）。
///
/// 被控端运行在交互式 Session 里，用户断开 RDP 会话时 Windows 会向该会话的
/// 控制台进程组广播控制事件，被控端因此被 `^C` 杀掉、指标 JSON 落不了盘。
/// 被控端必须比用户的 RDP 会话更长寿，因此这里一律吞掉这些事件。
#[cfg(windows)]
fn ignore_console_control_events() {
    type HandlerRoutine = extern "system" fn(u32) -> i32;

    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
    }

    extern "system" fn swallow(_ctrl_type: u32) -> i32 {
        // 返回非零表示「已处理」，进程不会被终止。
        1
    }

    // SAFETY: SetConsoleCtrlHandler 接受一个有效的函数指针；句柄由系统管理。
    unsafe {
        SetConsoleCtrlHandler(Some(swallow), 1);
    }
}

#[cfg(windows)]
type PlatformVirtualSession = winmedia::VirtualDisplaySession;
#[cfg(target_os = "linux")]
type PlatformVirtualSession = capture::VirtualDisplaySession;
#[cfg(not(any(windows, target_os = "linux")))]
#[derive(Default)]
struct PlatformVirtualSession {
    assigned_displays: Vec<String>,
    created_virtual_displays: Vec<String>,
}

fn setup_platform_virtual_display_session(
    mode: control::VirtualDisplayMode,
    count: u8,
) -> Result<PlatformVirtualSession> {
    #[cfg(windows)]
    {
        winmedia::setup_virtual_display_session(mode, count)
    }
    #[cfg(target_os = "linux")]
    {
        capture::setup_virtual_display_session(mode, count)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (mode, count);
        anyhow::bail!("当前平台不支持动态虚拟屏幕模式")
    }
}

/// 若由隐藏守护参数 `--internal-display-watchdog <PID> <FLAG_PATH>` 拉起，
/// 则运行显示拓扑恢复守护并返回 `Some(result)`；否则返回 `None`。
/// On Windows, when `astmora-node.exe run` starts as `SYSTEM` in Session 0 (boot service / task),
/// acts as a lightweight Session-0 broker that launches and supervises the real worker directly
/// inside the active interactive console session (`Session 1+`) so lock-screen capture, 60fps
/// streaming, UAC input, and UI Automation work with zero user approval.
pub fn maybe_run_session0_broker() -> Option<Result<()>> {
    #[cfg(windows)]
    {
        winmedia::maybe_run_session0_broker()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn maybe_run_display_watchdog_from_env() -> Option<Result<()>> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--internal-display-watchdog") {
        return None;
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        let res = (|| -> Result<()> {
            let pid_str = args
                .get(2)
                .ok_or_else(|| anyhow::anyhow!("watchdog 缺少 parent pid"))?;
            let flag_str = args
                .get(3)
                .ok_or_else(|| anyhow::anyhow!("watchdog 缺少 flag path"))?;
            let pid: u32 = pid_str
                .parse()
                .with_context(|| format!("无效 parent pid: {pid_str}"))?;
            #[cfg(windows)]
            {
                winmedia::run_display_watchdog(pid, std::path::Path::new(flag_str))
            }
            #[cfg(target_os = "linux")]
            {
                capture::run_display_watchdog(pid, std::path::Path::new(flag_str))
            }
        })();
        Some(res)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Some(Ok(()))
    }
}

/// 处理内置 Windows 虚拟显示驱动（ZakoVDD）维护参数：
/// - `--install-vdd-driver [--driver-dir <PATH>]`
/// - `--uninstall-vdd-driver [--driver-dir <PATH>]`
/// - `--vdd-status`
pub fn maybe_run_vdd_driver_action_from_env() -> Option<Result<()>> {
    let args: Vec<String> = std::env::args().collect();
    let action = args.get(1).map(String::as_str)?;
    if !matches!(
        action,
        "--install-vdd-driver" | "--uninstall-vdd-driver" | "--vdd-status"
    ) {
        return None;
    }

    let mut driver_dir: Option<std::path::PathBuf> = None;
    let mut i = 2usize;
    while i < args.len() {
        if args[i] == "--driver-dir" {
            if let Some(p) = args.get(i + 1) {
                driver_dir = Some(std::path::PathBuf::from(p));
                i += 2;
                continue;
            }
        } else if let Some(p) = args[i].strip_prefix("--driver-dir=") {
            driver_dir = Some(std::path::PathBuf::from(p));
        }
        i += 1;
    }

    #[cfg(windows)]
    {
        let res = match action {
            "--install-vdd-driver" => (|| -> Result<()> {
                let dir = driver_dir
                    .or_else(winmedia::default_bundled_driver_dir)
                    .ok_or_else(|| {
                        anyhow::anyhow!("未找到内置 ZakoVDD 驱动目录（drivers\\zakovdd）")
                    })?;
                winmedia::install_bundled_virtual_display_driver(&dir)?;
                println!("ZakoVDD 虚拟显示驱动安装并就绪。");
                Ok(())
            })(),
            "--uninstall-vdd-driver" => (|| -> Result<()> {
                winmedia::uninstall_virtual_display_driver(driver_dir.as_deref())?;
                println!("ZakoVDD 虚拟显示驱动已卸载。");
                Ok(())
            })(),
            "--vdd-status" => {
                let st = winmedia::virtual_display_driver_status();
                let esc = |s: &str| {
                    s.replace('\\', "\\\\")
                        .replace('"', "\\\"")
                        .replace('\n', "\\n")
                        .replace('\r', "\\r")
                };
                println!(
                    "{{\"driver_name\":\"{}\",\"installed\":{},\"ready\":{},\"needs_acl_repair\":{},\"bundled\":{},\"detail\":\"{}\"}}",
                    esc(&st.driver_name),
                    st.installed,
                    st.ready,
                    st.needs_acl_repair,
                    st.bundled,
                    esc(&st.detail),
                );
                Ok(())
            }
            _ => unreachable!(),
        };
        Some(res)
    }
    #[cfg(not(windows))]
    {
        let _ = driver_dir;
        println!("当前平台无需管理 Windows ZakoVDD 虚拟显示驱动。");
        Some(Ok(()))
    }
}

#[derive(Default)]
struct VirtualCoordState {
    setting_up: bool,
    primary_holding: bool,
    secondary_active_count: usize,
    active: Option<PlatformVirtualSession>,
    assigned_displays: Vec<String>,
    created_virtual_displays: Vec<String>,
    setup_error: Option<String>,
}

struct VirtualSessionCoordinator {
    state: std::sync::Mutex<VirtualCoordState>,
    cv: std::sync::Condvar,
    secondary_cancel: AtomicBool,
    /// Bitmask of screen workers (`WorkerRole`) that currently request in-frame cursor capture
    /// (relative mouse / pointer lock). Whenever ANY active screen enters relative mouse mode,
    /// ALL active screens enable cursor capture so the Windows/Wayland cursor remains visible
    /// seamlessly across multi-monitor boundaries.
    cursor_capture_mask: AtomicU8,
}

impl VirtualSessionCoordinator {
    fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(VirtualCoordState::default()),
            cv: std::sync::Condvar::new(),
            secondary_cancel: AtomicBool::new(false),
            cursor_capture_mask: AtomicU8::new(0),
        }
    }

    fn role_bit(role: WorkerRole) -> u8 {
        match role {
            WorkerRole::Primary => 1 << 0,
            WorkerRole::Secondary(slot) => 1u8.checked_shl(u32::from(slot)).unwrap_or(1 << 7),
        }
    }

    fn set_cursor_capture(&self, role: WorkerRole, enabled: bool) {
        let bit = Self::role_bit(role);
        if enabled {
            self.cursor_capture_mask.fetch_or(bit, Ordering::AcqRel);
        } else {
            self.cursor_capture_mask.fetch_and(!bit, Ordering::AcqRel);
        }
    }

    fn any_cursor_capture(&self) -> bool {
        self.cursor_capture_mask.load(Ordering::Acquire) != 0
    }

    fn begin_primary_setup(
        &self,
        mode: control::VirtualDisplayMode,
        count: u8,
    ) -> Result<(Vec<String>, Vec<String>)> {
        self.secondary_cancel.store(false, Ordering::SeqCst);
        let stale = {
            let mut g = self.state.lock().unwrap();
            let stale = g.active.take();
            g.setting_up = true;
            g.primary_holding = true;
            g.assigned_displays.clear();
            g.created_virtual_displays.clear();
            g.setup_error = None;
            self.cv.notify_all();
            stale
        };
        drop(stale);

        let setup_res = setup_platform_virtual_display_session(mode, count);
        let mut g = self.state.lock().unwrap();
        g.setting_up = false;
        match setup_res {
            Ok(sess) => {
                let assigned = sess.assigned_displays.clone();
                let created = sess.created_virtual_displays.clone();
                g.assigned_displays = assigned.clone();
                g.created_virtual_displays = created.clone();
                g.active = Some(sess);
                self.cv.notify_all();
                Ok((assigned, created))
            }
            Err(e) => {
                let msg = format!("{e:#}");
                g.primary_holding = false;
                g.setup_error = Some(msg);
                self.cv.notify_all();
                Err(e)
            }
        }
    }

    fn acquire_secondary(
        &self,
        requested_virtual: bool,
        timeout: Duration,
    ) -> std::result::Result<Option<(Vec<String>, Vec<String>)>, String> {
        let deadline = Instant::now() + timeout;
        let primary_grace = Instant::now() + Duration::from_secs(3);
        let mut g = self.state.lock().unwrap();
        loop {
            if !g.setting_up {
                if g.active.is_some() {
                    g.secondary_active_count += 1;
                    return Ok(Some((
                        g.assigned_displays.clone(),
                        g.created_virtual_displays.clone(),
                    )));
                }
                if let Some(ref err) = g.setup_error {
                    return Err(format!("虚拟屏幕创建失败：{err}"));
                }
                if !requested_virtual && !g.primary_holding {
                    return Ok(None);
                }
                if Instant::now() >= primary_grace {
                    return Err("主屏虚拟屏幕会话尚未就绪".to_string());
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("等待主屏创建虚拟屏幕超时".to_string());
            }
            let step = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            let (next_g, _) = self.cv.wait_timeout(g, step).unwrap();
            g = next_g;
        }
    }

    fn release_secondary(&self) {
        let mut g = self.state.lock().unwrap();
        g.secondary_active_count = g.secondary_active_count.saturating_sub(1);
        self.cv.notify_all();
    }

    fn is_secondary_cancelled(&self) -> bool {
        self.secondary_cancel.load(Ordering::Relaxed)
    }

    fn release_primary(&self, wait_secondary: Duration) {
        self.secondary_cancel.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + wait_secondary;
        let mut g = self.state.lock().unwrap();
        while g.secondary_active_count > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next_g, _) = self
                .cv
                .wait_timeout(g, deadline.saturating_duration_since(now))
                .unwrap();
            g = next_g;
        }
        let active = g.active.take();
        g.setting_up = false;
        g.primary_holding = false;
        g.assigned_displays.clear();
        g.created_virtual_displays.clear();
        g.setup_error = None;
        self.cv.notify_all();
        drop(g);
        drop(active);
    }
}

struct PrimaryVirtualGuard {
    coord: Arc<VirtualSessionCoordinator>,
    armed: bool,
}

impl PrimaryVirtualGuard {
    fn release(&mut self) {
        if self.armed {
            self.armed = false;
            self.coord.release_primary(Duration::from_secs(2));
        }
    }
}

impl Drop for PrimaryVirtualGuard {
    fn drop(&mut self) {
        self.release();
    }
}

struct SecondaryVirtualGuard {
    coord: Arc<VirtualSessionCoordinator>,
    armed: bool,
}

impl SecondaryVirtualGuard {
    fn release(&mut self) {
        if self.armed {
            self.armed = false;
            self.coord.release_secondary();
        }
    }
}

impl Drop for SecondaryVirtualGuard {
    fn drop(&mut self) {
        self.release();
    }
}

struct CursorCaptureGuard {
    coord: Arc<VirtualSessionCoordinator>,
    role: WorkerRole,
}

impl Drop for CursorCaptureGuard {
    fn drop(&mut self) {
        self.coord.set_cursor_capture(self.role, false);
    }
}

fn resolve_virtual_assigned_display(
    assigned: &[String],
    req_spec: Option<&str>,
    is_secondary: bool,
) -> Option<String> {
    let trimmed = req_spec.map(str::trim).filter(|s| !s.is_empty());
    if let Some(spec) = trimmed {
        match spec.to_ascii_lowercase().as_str() {
            "@1" | "primary" => return assigned.first().cloned(),
            "@2" | "secondary" => return assigned.get(1).cloned(),
            _ => {}
        }
        if let Some(rest) = spec.strip_prefix('@') {
            if let Ok(slot) = rest.parse::<usize>() {
                if slot >= 1 {
                    return assigned.get(slot - 1).cloned();
                }
            }
        }
        if let Some(found) = assigned.iter().find(|d| d.eq_ignore_ascii_case(spec)) {
            return Some(found.clone());
        }
    }
    if is_secondary {
        assigned.get(1).cloned()
    } else {
        assigned.first().cloned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerRole {
    Primary,
    Secondary(u8),
}

impl WorkerRole {
    fn is_secondary(self) -> bool {
        matches!(self, WorkerRole::Secondary(_))
    }

    fn default_slot_spec(self) -> String {
        match self {
            WorkerRole::Primary => "@1".into(),
            WorkerRole::Secondary(slot) => format!("@{slot}"),
        }
    }
}

fn send_close_and_ignore(
    tp: &mut UdpTransport,
    sealer: &mut Sealer,
    to: std::net::SocketAddr,
    reason: &str,
) {
    let msg = control::Msg::Close {
        reason: reason.to_string(),
    };
    let mut pkt = Vec::with_capacity(256);
    sealer.seal(Kind::Control, &control::encode(&msg), &mut pkt);
    let _ = tp.send_packet_to(&pkt, to);
    let _ = tp.set_read_timeout(Duration::from_millis(1));
    let mut drain_buf = [0u8; 2048];
    for _ in 0..128 {
        match tp.recv_packet_from(&mut drain_buf) {
            Ok((_, _)) => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    let _ = tp.set_read_timeout(Duration::from_millis(50));
}

fn reject_hello(
    tp: &mut UdpTransport,
    sealer: &mut Sealer,
    last_rejected: &mut Option<(std::net::SocketAddr, String, Instant)>,
    from: std::net::SocketAddr,
    reason: String,
) {
    send_close_and_ignore(tp, sealer, from, &reason);
    *last_rejected = Some((from, reason, Instant::now() + Duration::from_secs(2)));
}

#[cfg(windows)]
fn is_symbolic_secondary_spec(spec: &str) -> bool {
    let trimmed = spec.trim();
    trimmed.eq_ignore_ascii_case("@2") || trimmed.eq_ignore_ascii_case("secondary")
}

pub fn serve(
    opts: ServeOpts,
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<()> {
    #[cfg(windows)]
    {
        winmedia::ensure_dpi_awareness();
        ignore_console_control_events();
        winmedia::prepare_virtual_display_driver();
    }
    #[cfg(target_os = "linux")]
    {
        capture::recover_stale_display_watchdogs();
    }
    opts.validate()?;

    let coord = Arc::new(VirtualSessionCoordinator::new());
    let worker_stop = Arc::new(AtomicBool::new(false));
    let mut secondary_handles = Vec::new();
    if opts.duration_sec == 0 && opts.capture_display.is_none() && opts.json.is_none() {
        // Spawn lazy secondary listeners on port+1, port+2, port+3 (screens @2, @3, @4)
        // so 2/3/4-screen sessions can stream each virtual/physical display in its own window.
        for slot in 2u8..=4u8 {
            let offset = u16::from(slot - 1);
            if let Some(sec_port) = opts.port.checked_add(offset) {
                let sec_opts = ServeOpts {
                    port: sec_port,
                    ..opts.clone()
                };
                let ext_stop = stop.clone();
                let int_stop = Arc::clone(&worker_stop);
                let sec_coord = Arc::clone(&coord);
                match std::thread::Builder::new()
                    .name(format!("moradesk-host-s{slot}"))
                    .spawn(move || {
                        if let Err(e) = serve_worker(
                            sec_opts,
                            ext_stop,
                            int_stop,
                            WorkerRole::Secondary(slot),
                            sec_coord,
                        ) {
                            eprintln!(
                                "副屏({slot})被控端监听 UDP :{sec_port} 结束：{e:#}"
                            );
                        }
                    }) {
                    Ok(h) => secondary_handles.push(h),
                    Err(e) => {
                        eprintln!("启动副屏({slot})监听线程失败: {e}");
                    }
                }
            }
        }
    }

    let res = serve_worker(
        opts,
        stop,
        Arc::clone(&worker_stop),
        WorkerRole::Primary,
        Arc::clone(&coord),
    );
    worker_stop.store(true, Ordering::Relaxed);
    for handle in secondary_handles {
        let _ = handle.join();
    }
    coord.release_primary(Duration::from_secs(1));
    res
}

fn serve_worker(
    opts: ServeOpts,
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    worker_stop: Arc<AtomicBool>,
    role: WorkerRole,
    coord: Arc<VirtualSessionCoordinator>,
) -> Result<()> {
    opts.validate()?;
    let base_media_opts = opts.clone();
    let ServeOpts {
        port,
        bind_addr,
        lazy_capture,
        fps,
        bitrate,
        parity,
        va_device: va_device_opt,
        duration_sec,
        max_width,
        max_height,
        capture_display: _,
        capture_cursor: _,
        json,
        warmup_frames,
        adaptive_bitrate,
    } = opts;
    anyhow::ensure!((1..=240).contains(&fps), "fps must be in 1..=240");
    anyhow::ensure!(
        max_width >= 64 && max_height >= 64,
        "capture size cap must be >=64"
    );
    #[cfg(not(windows))]
    let _ = (max_width, max_height);
    let _ = va_device_opt;
    let clock = Clock::shared();
    // 跨机时延验收锚点：单调钟基点（now_us()==0）对应的墙钟时刻（UTC epoch ms）。
    // 协议本身不携带跨机时间戳，采集→呈现/输入→视觉必须靠这个锚点 + 外部时钟偏移换算。
    let base_wall_ms = clock.base_wall_ms();
    if matches!(role, WorkerRole::Primary) {
        println!("[clock] base_wall_ms={}", base_wall_ms);
    }
    let stop_flag = stop;
    let is_stopped = || {
        worker_stop.load(Ordering::Relaxed)
            || stop_flag
                .as_ref()
                .is_some_and(|f| f.load(Ordering::Relaxed))
    };
    let idr_hint = Arc::new(AtomicBool::new(true));

    // 先监听再采集。桌面会话断开时 WGC 会拒绝显示器；若此时退出，局域网发现也一起消失。
    let loss_seed = match role {
        WorkerRole::Primary => 1,
        WorkerRole::Secondary(slot) => u64::from(slot),
    };
    let bind_ip = if bind_addr.trim().is_empty() {
        "0.0.0.0"
    } else {
        bind_addr.trim()
    };
    let is_loopback_bind = matches!(bind_ip, "127.0.0.1" | "::1" | "localhost");
    let bind_spec = if bind_ip.contains(':') && !bind_ip.starts_with('[') {
        format!("[{bind_ip}]:{port}")
    } else {
        format!("{bind_ip}:{port}")
    };
    let mut tp = UdpTransport::bind_local(&bind_spec, loss_seed)
        .with_context(|| format!("绑定 UDP {bind_spec}"))?;
    let mdns = if matches!(role, WorkerRole::Primary) && !is_loopback_bind {
        announce_mdns(port)
    } else {
        None
    };
    let mut sealer = Sealer::plain();
    let mut opener = Opener::plain();
    let hard_end = (duration_sec != 0).then(|| Instant::now() + Duration::from_secs(duration_sec));
    if matches!(role, WorkerRole::Primary) {
        if is_loopback_bind {
            println!("被控端监听本地回环 UDP {bind_spec}（仅零信任 PeerLink 隧道接入，按需采集）");
        } else {
            println!("被控端监听 UDP {bind_spec}（免鉴权；桌面未就绪时仍响应发现）");
            for a in local_addrs() {
                println!("  可连接地址：{}:{port}", a);
            }
        }
    } else {
        println!("副屏被控端监听 UDP {bind_spec}（双屏按需采集，独立媒体线程）");
    }

    let mut media: Option<stream_media::StreamMedia> = if matches!(role, WorkerRole::Primary)
        && !lazy_capture
    {
        let discovery_stop = Arc::new(AtomicBool::new(false));
        let discovery_flag = discovery_stop.clone();
        let discovery = std::thread::Builder::new()
            .name("discover".into())
            .spawn(move || {
                while !discovery_flag.load(Ordering::Relaxed) {
                    if let Err(error) = session::answer_discovery_pings(
                        &mut tp,
                        &mut opener,
                        &mut sealer,
                        fps,
                        (0, 0),
                        Duration::from_millis(400),
                    ) {
                        eprintln!("发现应答中断: {error}");
                        std::thread::sleep(Duration::from_millis(400));
                    }
                }
                (tp, opener, sealer)
            })
            .context("发现线程")?;
        let mut capture_wait_logged = false;
        let opened = loop {
            if is_stopped() || hard_end.is_some_and(|end| Instant::now() >= end) {
                break None;
            }
            match stream_media::StreamMedia::open(&base_media_opts, clock.clone()) {
                Ok(m) => break Some(m),
                Err(error) => {
                    #[cfg(any(target_os = "linux", windows))]
                    if base_media_opts.capture_display.is_none() {
                        #[cfg(target_os = "linux")]
                        let defer_to_session = enumerate_displays().is_ok_and(|d| d.is_empty());
                        #[cfg(windows)]
                        let defer_to_session = true;
                        if defer_to_session {
                            println!(
                                "被控端待命：{error:#}；继续监听 UDP :{port}（连接时按需切回控制台/打开采集或创建虚拟屏幕）"
                            );
                            break None;
                        }
                    }
                    if !capture_wait_logged {
                        eprintln!("采集未就绪，继续监听发现: {error:#}");
                        capture_wait_logged = true;
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        };
        discovery_stop.store(true, Ordering::Relaxed);
        let (reclaimed_tp, reclaimed_opener, reclaimed_sealer) = discovery
            .join()
            .map_err(|_| anyhow::anyhow!("发现线程退出"))?;
        tp = reclaimed_tp;
        opener = reclaimed_opener;
        sealer = reclaimed_sealer;
        if is_stopped() || hard_end.is_some_and(|end| Instant::now() >= end) {
            if let Some((daemon, fullname)) = mdns {
                let _ = daemon.unregister(&fullname);
            }
            return Ok(());
        }
        if let Some(m) = opened {
            let (w, h) = m.dims()?;
            println!("被控端就绪：{w}x{h}@{fps} 等待主控连接");
            Some(m)
        } else {
            None
        }
    } else {
        #[cfg(windows)]
        winmedia::com_init();
        None
    };

    // 环回只打开一次。会话里再 Initialize 会和已经在跑的硬件编码器卡住，画面和声音一起停。
    // 副屏会话不打开第二次音频环回，由主屏进程统一负责音频与剪贴板。
    // 在 lazy_capture 模式下，首次真正收到主控 Hello 时、打开硬件编码器之前再延迟初始化一次。
    let mut system_audio: Option<system_audio::SystemAudio> = if matches!(role, WorkerRole::Primary)
        && !lazy_capture
    {
        Some(system_audio::SystemAudio::start())
    } else {
        None
    };
    let mut packetizer = wire::video::Packetizer::new();
    // 帧号不能随会话归零。观看端进程还在时，归零的新帧会被当成已交付帧的迟到分片丢掉。
    let mut wire_frame_id = 0u32;
    // 抢占：会话期内收到新主控 Hello，下轮直接建会话（Hello 包已被流循环消费）
    let mut preempted: Option<(std::net::SocketAddr, control::HelloPrefs)> = None;
    let mut last_rejected: Option<(std::net::SocketAddr, String, Instant)> = None;

    'sessions: loop {
        if is_stopped() || hard_end.is_some_and(|e| Instant::now() >= e) {
            break;
        }
        let ping_dims = media
            .as_ref()
            .and_then(|m| m.dims().ok())
            .or_else(|| {
                #[cfg(windows)]
                if winmedia::is_session_off_console() {
                    return None;
                }
                enumerate_displays().ok().and_then(|displays| {
                    let d = displays
                        .iter()
                        .find(|d| d.primary && !d.name.eq_ignore_ascii_case("WinDisc"))
                        .or_else(|| {
                            displays
                                .iter()
                                .find(|d| !d.name.eq_ignore_ascii_case("WinDisc"))
                        })?;
                    Some((
                        u16::try_from(d.width).ok()?,
                        u16::try_from(d.height).ok()?,
                    ))
                })
            })
            .unwrap_or((0, 0));
        let (from, prefs) = if let Some((from, prefs)) = preempted.take() {
            tp.learn_peer(from);
            (from, prefs)
        } else {
            // 等待会话期间持续响应 Ping；控制服务停止可在 <=500ms 内退出。
            let timeout = hard_end.map_or(Duration::from_millis(500), |end| {
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(500))
            });
            match session::wait_host_hello(
                &mut tp,
                &mut opener,
                &mut sealer,
                fps,
                ping_dims,
                timeout,
            ) {
                Ok(v) => v,
                Err(_) => continue 'sessions, // 超时/中断 → 继续等待
            }
        };
        if let Some((rej_addr, ref reason, until)) = last_rejected {
            if rej_addr == from && Instant::now() < until {
                send_close_and_ignore(&mut tp, &mut sealer, from, reason);
                continue 'sessions;
            }
        }
        if prefs.input_only {
            let cfg = control::Msg::config_with_codec(0, 0, 0, 0, 0, None);
            let mut pkt = Vec::with_capacity(256);
            sealer.seal(Kind::Control, &control::encode(&cfg), &mut pkt);
            if tp.send_packet_to(&pkt, from).is_err() {
                continue 'sessions;
            }
            println!(
                "{} {}已连接（纯键鼠模式，无画面/音频串流）：{:?}",
                ts(),
                if matches!(role, WorkerRole::Primary) {
                    "主控"
                } else {
                    "主控副屏"
                },
                tp.peer()
            );
            tp.reset_counters();
            let outgoing = PacketSender::new(tp.sender(), sealer);
            let active_display_shared: Arc<std::sync::Mutex<Option<String>>> =
                Arc::new(std::sync::Mutex::new(None));
            let desktop_hub = Arc::clone(session::desktop_bridge::SharedDesktopHub::global());
            #[cfg(windows)]
            let input_adapter = {
                let disp_shared = Arc::clone(&active_display_shared);
                let hub = Arc::clone(&desktop_hub);
                move |event| {
                    let active_disp = disp_shared.lock().ok().and_then(|g| g.clone());
                    winmedia::desktop::apply_human_stream_input(&hub, event, active_disp)
                        .map(|applied| {
                            if applied {
                                InputDisposition::Applied
                            } else {
                                InputDisposition::Blocked
                            }
                        })
                        .map_err(|error| std::io::Error::other(format!("{error:#}")))
                }
            };
            #[cfg(target_os = "linux")]
            let input_adapter = {
                let mut remote_input =
                    capture::RemoteInput::for_display(Arc::clone(&active_display_shared));
                let hub = Arc::clone(&desktop_hub);
                move |event| {
                    if !matches!(event, wire::input::InputEvent::Reset)
                        && hub.arbiter().on_human_input()
                    {
                        let _ = remote_input.apply(wire::input::InputEvent::Reset);
                    }
                    remote_input
                        .apply(event)
                        .map(|applied| {
                            if applied {
                                InputDisposition::Applied
                            } else {
                                InputDisposition::Blocked
                            }
                        })
                        .map_err(|error| std::io::Error::other(format!("{error:#}")))
                }
            };
            #[cfg(not(any(windows, target_os = "linux")))]
            let input_adapter = |_| Ok(InputDisposition::Unsupported);
            let ingress = HostIngress::spawn(
                tp,
                opener,
                outgoing.clone(),
                cfg.clone(),
                idr_hint.clone(),
                {
                    let clock = clock.clone();
                    move || clock.now_us()
                },
                input_adapter,
            )
            .context("被控端纯键鼠接收/输入线程")?;
            let host_clipboard = matches!(role, WorkerRole::Primary).then(HostClipboard::new);
            let mut clip_sync = ClipboardSync::new();
            let mut control_events = Vec::new();
            let mut received_reports = Vec::with_capacity(MAX_PENDING_REPORTS);
            'input_only: loop {
                if is_stopped() || (role.is_secondary() && coord.is_secondary_cancelled()) {
                    break 'input_only;
                }
                if hard_end.is_some_and(|e| Instant::now() >= e) {
                    break 'input_only;
                }
                if ingress.poll(&mut received_reports).is_some() {
                    break 'input_only;
                }
                received_reports.clear();
                if let Some(clipboard) = &host_clipboard {
                    if let Some(text) = clipboard.poll_local() {
                        clip_sync.offer_local(&text);
                    }
                }
                ingress.drain_control(&mut control_events);
                for ev in control_events.drain(..) {
                    match ev {
                        HostControlEvent::ClipboardAck { id } => {
                            if host_clipboard.is_some() {
                                clip_sync.on_ack(id);
                            }
                        }
                        HostControlEvent::ClipboardChunk {
                            id,
                            idx,
                            total,
                            data,
                        } => {
                            if let Some(clipboard) = &host_clipboard {
                                let (ack, done) = clip_sync.on_chunk(id, idx, total, data);
                                if let Some(ack_msg) = ack {
                                    let _ =
                                        outgoing.send(Kind::Control, &control::encode(&ack_msg));
                                }
                                if let Some(full) = done {
                                    clipboard.set_remote(full);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if host_clipboard.is_some() {
                    for msg in clip_sync.poll_send(Instant::now()) {
                        let _ = outgoing.send(Kind::Control, &control::encode(&msg));
                    }
                }
                std::thread::sleep(Duration::from_millis(6));
            }
            let outcome = ingress.shutdown().context("被控端纯键鼠接收/输入线程退出")?;
            let mut preempted_old_peer = None;
            match &outcome.end {
                EndReason::Close => println!("主控请求断开（纯键鼠模式）"),
                EndReason::Preempted {
                    from,
                    config: _,
                    hello,
                } => {
                    println!("{} 新主控请求连接，抢占当前纯键鼠会话：{from}", ts());
                    preempted_old_peer = outcome.transport.peer();
                    preempted = Some((*from, hello.clone()));
                }
                EndReason::HeartbeatTimeout => {
                    println!("{} 主控失联（5s 无心跳），结束纯键鼠会话", ts())
                }
                EndReason::SocketErrors => eprintln!("纯键鼠会话中断（连续 socket 错误）→ 回到等待"),
                _ => {}
            }
            tp = outcome.transport;
            opener = outcome.opener;
            sealer = outgoing.into_sealer().context("恢复封包序号")?;
            if let Some(old_peer) = preempted_old_peer {
                let mut close_pkt = Vec::with_capacity(256);
                sealer.seal(
                    Kind::Control,
                    &control::encode(&control::Msg::Close {
                        reason: "会话已被新主控接管".into(),
                    }),
                    &mut close_pkt,
                );
                let _ = tp.send_packet_to(&close_pkt, old_peer);
            }
            println!(
                "{} 纯键鼠会话结束（rx_input={}, applied={}）；继续等待新连接…",
                ts(),
                outcome.counters.input_received,
                outcome.counters.sink_applied,
            );
            continue 'sessions;
        }
        let mut session_media_opts = base_media_opts.clone();
        let mut cfg_fps = prefs.fps.unwrap_or(fps).clamp(15, 240);
        let mut cfg_bitrate = prefs.bitrate.unwrap_or(bitrate).clamp(500_000, 200_000_000);
        let mut cfg_parity = prefs.parity.unwrap_or(parity).min(32);
        let mut session_period = Duration::from_secs_f64(1.0 / f64::from(cfg_fps));
        session_media_opts.fps = cfg_fps;
        let mut res_guard = ResolutionGuard::default();
        let mut audio_guard = matches!(role, WorkerRole::Primary).then(HostAudioGuard::new);
        let mut audio_mode = if matches!(role, WorkerRole::Primary) {
            prefs.audio_mode.unwrap_or_default()
        } else {
            control::AudioMode::Host
        };
        #[cfg(windows)]
        if matches!(role, WorkerRole::Primary)
            && (media.is_none() || winmedia::is_session_off_console())
        {
            let _ = winmedia::ensure_console_session();
        }
        let mut vmode = prefs.virtual_display_mode.unwrap_or_default();
        let mut vcount = prefs.virtual_displays.unwrap_or(1).clamp(1, 4);
        if matches!(role, WorkerRole::Primary)
            && !vmode.is_enabled()
            && media.is_none()
            && base_media_opts.capture_display.is_none()
            && {
                #[cfg(windows)]
                let off_console = winmedia::is_session_off_console();
                #[cfg(not(windows))]
                let off_console = false;
                !off_console && enumerate_displays().is_ok_and(|d| d.is_empty())
            }
        {
            vmode = control::VirtualDisplayMode::Exclusive;
            vcount = 1;
            println!(
                "{} 当前无物理显示器且连接模式为 off，自动创建 1 块临时虚拟屏幕供会话使用",
                ts()
            );
        }
        let mut primary_virtual_guard: Option<PrimaryVirtualGuard> = None;
        let mut secondary_virtual_guard: Option<SecondaryVirtualGuard> = None;
        let mut created_virtual_displays: Vec<String> = Vec::new();
        let mut used_virtual_session = false;

        if matches!(role, WorkerRole::Primary) && vmode.is_enabled() {
            // 先释放空闲期持有的物理屏 WGC 与编码器句柄，避免断开物理屏时访问失效
            media = None;
            match coord.begin_primary_setup(vmode, vcount) {
                Ok((assigned, created)) => {
                    primary_virtual_guard = Some(PrimaryVirtualGuard {
                        coord: Arc::clone(&coord),
                        armed: true,
                    });
                    created_virtual_displays = created;
                    used_virtual_session = true;
                    let resolved = resolve_virtual_assigned_display(
                        &assigned,
                        prefs.display.as_deref(),
                        false,
                    )
                    .or_else(|| assigned.first().cloned());
                    if let Some(name) = resolved {
                        println!(
                            "{} 虚拟屏幕就绪（模式={}，数量={}，当前分配={:?}，主屏={}）",
                            ts(),
                            vmode.as_str(),
                            vcount,
                            assigned,
                            name
                        );
                        session_media_opts.capture_display = Some(name);
                    } else {
                        let msg = "虚拟屏幕创建成功但未分配可用显示输出".to_string();
                        eprintln!("{} {msg}", ts());
                        if let Some(mut g) = primary_virtual_guard.take() {
                            g.release();
                        }
                        reject_hello(&mut tp, &mut sealer, &mut last_rejected, from, msg);
                        continue 'sessions;
                    }
                }
                Err(e) => {
                    let fallback_displays = enumerate_displays().unwrap_or_default();
                    if !fallback_displays.is_empty() {
                        eprintln!(
                            "{} 虚拟屏幕不可用（{e:#}），自动回退到现有物理屏幕串流（可用输出: {:?}）",
                            ts(),
                            fallback_displays
                                .iter()
                                .map(|d| &d.name)
                                .collect::<Vec<_>>()
                        );
                    } else {
                        let msg = format!("创建虚拟屏幕失败: {e:#}");
                        eprintln!("{} {msg}", ts());
                        reject_hello(&mut tp, &mut sealer, &mut last_rejected, from, msg);
                        if !lazy_capture {
                            if let Ok(reopened) =
                                stream_media::StreamMedia::open(&base_media_opts, clock.clone())
                            {
                                media = Some(reopened);
                            }
                        }
                        continue 'sessions;
                    }
                }
            }
        }

        let sec_virtual_assigned = if role.is_secondary() {
            match coord.acquire_secondary(vmode.is_enabled(), Duration::from_secs(24)) {
                Ok(Some((assigned, created))) => {
                    secondary_virtual_guard = Some(SecondaryVirtualGuard {
                        coord: Arc::clone(&coord),
                        armed: true,
                    });
                    created_virtual_displays = created;
                    used_virtual_session = true;
                    Some(assigned)
                }
                Ok(None) => None,
                Err(msg) => {
                    eprintln!("{} 副屏虚拟屏幕会话拒绝：{msg}", ts());
                    reject_hello(&mut tp, &mut sealer, &mut last_rejected, from, msg);
                    continue 'sessions;
                }
            }
        } else {
            None
        };

        let default_sec_spec = role.default_slot_spec();
        #[cfg(windows)]
        let _second_display_guard: Option<winmedia::SecondDisplayGuard> =
            if matches!(role, WorkerRole::Secondary(2)) && sec_virtual_assigned.is_none() {
                let _ = winmedia::ensure_console_session();
                let req_spec = prefs
                    .display
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_sec_spec.as_str());
                if is_symbolic_secondary_spec(req_spec)
                    && enumerate_displays().map_or(0, |d| d.len()) < 2
                {
                    match winmedia::ensure_second_display() {
                        Ok(guard) => guard,
                        Err(e) => {
                            eprintln!("按需扩展第 2 块显示器失败: {e:#}");
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };

        if let Some(assigned) = sec_virtual_assigned {
            let req_spec = prefs
                .display
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_sec_spec.as_str());
            let Some(resolved) = resolve_virtual_assigned_display(&assigned, Some(req_spec), true)
            else {
                let msg = format!(
                    "虚拟屏幕会话未包含目标副屏输出 {req_spec:?}（当前分配: {assigned:?}）"
                );
                eprintln!("{} 副屏会话拒绝：{msg}", ts());
                if let Some(mut g) = secondary_virtual_guard.take() {
                    g.release();
                }
                reject_hello(&mut tp, &mut sealer, &mut last_rejected, from, msg);
                continue 'sessions;
            };
            session_media_opts.capture_display = Some(resolved);
        } else if role.is_secondary() {
            let req_spec = prefs
                .display
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_sec_spec.as_str());
            let available = enumerate_displays().unwrap_or_default();
            let Some(resolved) = control::resolve_display_slot(&available, req_spec) else {
                let msg = if available.len() < 2 {
                    "远端仅检测到 1 块可用屏幕，无法开启多屏副屏窗口".to_string()
                } else {
                    format!(
                        "未找到目标副屏 {req_spec:?}（当前可用: {:?}）",
                        available.iter().map(|d| &d.name).collect::<Vec<_>>()
                    )
                };
                eprintln!("{} 副屏会话拒绝：{msg}", ts());
                reject_hello(&mut tp, &mut sealer, &mut last_rejected, from, msg);
                continue 'sessions;
            };
            session_media_opts.capture_display = Some(resolved);
        } else if !used_virtual_session {
            if let Some(req_disp) = prefs
                .display
                .as_deref()
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && !s.eq_ignore_ascii_case("@virtual")
                        && !s.eq_ignore_ascii_case("virtual")
                        && !s.eq_ignore_ascii_case("auto")
                })
            {
                let resolved = enumerate_displays()
                    .ok()
                    .and_then(|displays| control::resolve_display_slot(&displays, req_disp))
                    .unwrap_or_else(|| req_disp.to_string());
                session_media_opts.capture_display = Some(resolved);
            }
        }

        if let (Some(req_w), Some(req_h)) = (prefs.width, prefs.height) {
            let active = media.as_ref().and_then(|m| m.active_display_name());
            let target = session_media_opts
                .capture_display
                .as_deref()
                .or(active.as_deref());
            match res_guard.set_resolution(target, req_w, req_h, None) {
                Ok(applied) => session_media_opts.capture_display = Some(applied),
                Err(e) => eprintln!("按连接偏好调整分辨率失败: {e:#}"),
            }
        }
        // Lazy-initialize system audio loopback ONCE right before opening StreamMedia / HW encoder.
        if matches!(role, WorkerRole::Primary) && system_audio.is_none() {
            system_audio = Some(system_audio::SystemAudio::start());
        }
        let need_open = media.is_none()
            || session_media_opts.capture_display != base_media_opts.capture_display
            || (prefs.width.is_some() && prefs.height.is_some());
        if need_open {
            match stream_media::StreamMedia::open(&session_media_opts, clock.clone()) {
                Ok(opened) => media = Some(opened),
                Err(e) => {
                    if media.is_none() {
                        #[cfg(windows)]
                        let reason = if winmedia::is_session_off_console() {
                            format!(
                                "目标 Windows 桌面会话已断开或锁屏（WinDisc），无法采集画面；请先解锁目标机或以管理员权限运行被控端支持自动切回控制台（{e:#}）"
                            )
                        } else {
                            format!("打开采集失败: {e:#}")
                        };
                        #[cfg(not(windows))]
                        let reason = format!("打开采集失败: {e:#}");
                        eprintln!("{reason}");
                        let _ = res_guard.restore_excluding(&created_virtual_displays);
                        if let Some(mut g) = secondary_virtual_guard.take() {
                            g.release();
                        }
                        if let Some(mut g) = primary_virtual_guard.take() {
                            g.release();
                            if !is_stopped() {
                                if let Ok(reopened) =
                                    stream_media::StreamMedia::open(&base_media_opts, clock.clone())
                                {
                                    media = Some(reopened);
                                }
                            }
                        }
                        reject_hello(&mut tp, &mut sealer, &mut last_rejected, from, reason);
                        continue 'sessions;
                    }
                    eprintln!("按连接偏好重开采集失败（沿用当前采集）: {e:#}");
                }
            }
        }
        let media_ref = media.as_mut().expect("session media opened");
        #[cfg(target_os = "linux")]
        {
            let active_disp_name = session_media_opts
                .capture_display
                .clone()
                .or_else(|| media_ref.active_display_name());
            let (capped_fps, aligned) =
                cap_linux_fps_to_display(cfg_fps, active_disp_name.as_deref());
            if let Some((disp_name, hz)) = aligned {
                println!(
                    "{} 显示器 {disp_name} 刷新率为 {hz}Hz，目标帧率由 {}fps 自动对齐为 {}fps",
                    ts(),
                    cfg_fps,
                    capped_fps
                );
                cfg_fps = capped_fps.clamp(15, 240);
                session_media_opts.fps = cfg_fps;
                session_period = Duration::from_secs_f64(1.0 / f64::from(cfg_fps));
            }
        }
        let hevc_disabled = std::env::var("MORADESK_DISABLE_HEVC")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"));
        let preferred_codec = if !hevc_disabled
            && prefs
                .codecs
                .as_deref()
                .is_some_and(|c| c.contains(&control::VideoCodec::Hevc))
        {
            control::VideoCodec::Hevc
        } else {
            control::VideoCodec::H264
        };
        let mut abr = if adaptive_bitrate {
            let mut controller =
                session::adaptive_bitrate::AdaptiveBitrate::new(cfg_bitrate, clock.now_us())?;
            controller.start_interactive();
            eprintln!(
                "ABR start {} bps, ceiling {} bps",
                controller.current_bps, controller.max_bps
            );
            Some(controller)
        } else {
            None
        };
        let session_bitrate = abr.as_ref().map(|c| c.current_bps).unwrap_or(cfg_bitrate);
        session_media_opts.capture_cursor =
            base_media_opts.capture_cursor || coord.any_cursor_capture();
        let actual_codec = match media_ref.start_session(
            &session_media_opts,
            clock.clone(),
            session_bitrate,
            preferred_codec,
        ) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{} 初始化会话编码失败（等待下次连接）：{e:#}", ts());
                reject_hello(
                    &mut tp,
                    &mut sealer,
                    &mut last_rejected,
                    from,
                    format!("初始化编码失败: {e:#}"),
                );
                if role.is_secondary() {
                    let _ = res_guard.restore_excluding(&created_virtual_displays);
                    media = None;
                    if let Some(mut g) = secondary_virtual_guard.take() {
                        g.release();
                    }
                } else if used_virtual_session {
                    let _ = res_guard.restore_excluding(&created_virtual_displays);
                    media = None;
                    if let Some(mut g) = primary_virtual_guard.take() {
                        g.release();
                    }
                    if !is_stopped() {
                        if let Ok(reopened) =
                            stream_media::StreamMedia::open(&base_media_opts, clock.clone())
                        {
                            media = Some(reopened);
                        }
                    }
                }
                continue 'sessions;
            }
        };
        let (actual_w, actual_h) = media_ref.dims()?;
        let mut cfg = control::Msg::config_with_codec(
            actual_w,
            actual_h,
            cfg_fps,
            cfg_bitrate,
            cfg_parity,
            Some(actual_codec),
        );
        let mut pkt = Vec::with_capacity(256);
        sealer.seal(Kind::Control, &control::encode(&cfg), &mut pkt);
        if tp.send_packet_to(&pkt, from).is_err() {
            let _ = res_guard.restore_excluding(&created_virtual_displays);
            if role.is_secondary() {
                media = None;
                if let Some(mut g) = secondary_virtual_guard.take() {
                    g.release();
                }
            } else if used_virtual_session {
                media = None;
                if let Some(mut g) = primary_virtual_guard.take() {
                    g.release();
                }
                if !is_stopped() {
                    if let Ok(reopened) =
                        stream_media::StreamMedia::open(&base_media_opts, clock.clone())
                    {
                        media = Some(reopened);
                    }
                }
            }
            continue 'sessions;
        }
        if let Some(guard) = &mut audio_guard {
            guard.apply(audio_mode);
        }
        println!(
            "{} {}已连接：{:?}（disp={:?} {}x{}@{} codec={} bitrate={} parity={} audio={}）",
            ts(),
            if matches!(role, WorkerRole::Primary) {
                "主控"
            } else {
                "主控副屏"
            },
            tp.peer(),
            session_media_opts.capture_display,
            actual_w,
            actual_h,
            cfg_fps,
            actual_codec.as_str(),
            cfg_bitrate,
            cfg_parity,
            audio_mode.as_str()
        );
        idr_hint.store(true, Ordering::Relaxed);

        // Retain a 70s @120FPS run including its warmup without evicting it.
        let trace = metrics::TraceLog::new(16384);
        // 跨机时延对齐锚点随导出的 JSON 一起落盘，不依赖易失的 stdout 日志。
        trace.set_clock_base_wall_ms(base_wall_ms);
        tp.reset_counters();
        let outgoing = PacketSender::new(tp.sender(), sealer);
        let active_display_shared = Arc::new(std::sync::Mutex::new(
            session_media_opts
                .capture_display
                .clone()
                .or_else(|| media_ref.active_display_name()),
        ));
        struct StreamHubGuard {
            hub: Arc<session::desktop_bridge::SharedDesktopHub>,
            active: bool,
        }
        impl Drop for StreamHubGuard {
            fn drop(&mut self) {
                if self.active {
                    self.hub.set_stream_active(false, None);
                    self.hub.set_virtual_displays(Vec::new());
                }
            }
        }
        let desktop_hub = Arc::clone(session::desktop_bridge::SharedDesktopHub::global());
        let _stream_hub_guard = if matches!(role, WorkerRole::Primary) {
            let cur_disp = active_display_shared.lock().ok().and_then(|g| g.clone());
            desktop_hub.set_stream_active(true, cur_disp);
            desktop_hub.set_virtual_displays(created_virtual_displays.clone());
            StreamHubGuard {
                hub: Arc::clone(&desktop_hub),
                active: true,
            }
        } else {
            StreamHubGuard {
                hub: Arc::clone(&desktop_hub),
                active: false,
            }
        };
        #[cfg(windows)]
        let input_adapter = {
            let disp_shared = Arc::clone(&active_display_shared);
            let hub = Arc::clone(&desktop_hub);
            move |event| {
                let active_disp = disp_shared.lock().ok().and_then(|g| g.clone());
                winmedia::desktop::apply_human_stream_input(&hub, event, active_disp)
                    .map(|applied| {
                        if applied {
                            InputDisposition::Applied
                        } else {
                            InputDisposition::Blocked
                        }
                    })
                    .map_err(|error| std::io::Error::other(format!("{error:#}")))
            }
        };
        #[cfg(target_os = "linux")]
        let input_adapter = {
            let mut remote_input = capture::RemoteInput::for_display(Arc::clone(&active_display_shared));
            let hub = Arc::clone(&desktop_hub);
            move |event| {
                if !matches!(event, wire::input::InputEvent::Reset) && hub.arbiter().on_human_input()
                {
                    let _ = remote_input.apply(wire::input::InputEvent::Reset);
                }
                remote_input
                    .apply(event)
                    .map(|applied| {
                        if applied {
                            InputDisposition::Applied
                        } else {
                            InputDisposition::Blocked
                        }
                    })
                    .map_err(|error| std::io::Error::other(format!("{error:#}")))
            }
        };
        #[cfg(not(any(windows, target_os = "linux")))]
        let input_adapter = |_| Ok(InputDisposition::Unsupported);
        let retransmit_cache = Arc::new(std::sync::Mutex::new(ShardRetransmitCache::default()));
        let ingress = HostIngress::spawn_with_retransmit(
            tp,
            opener,
            outgoing.clone(),
            cfg.clone(),
            idr_hint.clone(),
            Arc::clone(&retransmit_cache),
            {
                let clock = clock.clone();
                move || clock.now_us()
            },
            input_adapter,
        )
        .context("被控端接收/输入线程")?;
        let (video_tx, video_send, send_failures) =
            spawn_paced_video_sender(outgoing.clone(), trace.clone(), Arc::clone(&clock))?;
        #[cfg(windows)]
        let _hi_res_timer = {
            winmedia::boost_media_thread_priority();
            winmedia::HighResTimerGuard::acquire()
        };
        let session_shard_payload = shard_payload_for_peer(from);
        send_displays_update(&outgoing, media_ref.active_display_name());
        let host_clipboard = matches!(role, WorkerRole::Primary).then(HostClipboard::new);
        let mut clip_sync = ClipboardSync::new();
        let _cursor_capture_guard = CursorCaptureGuard {
            coord: Arc::clone(&coord),
            role,
        };
        let mut host_cursor = HostCursor::new(session_media_opts.capture_cursor);
        let mut control_events = Vec::new();
        let mut received_reports = Vec::with_capacity(MAX_PENDING_REPORTS);
        let mut network_media = metrics::MediaCounters::default();
        let mut feedback = session::feedback::HostFeedback::new(wire::feedback::new_epoch());
        let mut feedback_recent = std::collections::VecDeque::with_capacity(120);
        let mut feedback_body = Vec::with_capacity(wire::feedback::PROBE_LEN);
        let mut bitrate_pending = None;
        let mut frames = 0u64;
        let mut next = Instant::now() + session_period;
        let mut enc_broken = false;
        let mut last_sent = Instant::now();
        let mut reported_capture_stall = false;
        #[cfg(windows)]
        let mut console_recovery_tried = false;
        let mut audio_send_logged = false;
        'stream: loop {
            if is_stopped()
                || (role.is_secondary() && coord.is_secondary_cancelled())
            {
                break 'stream;
            }
            if hard_end.is_some_and(|e| Instant::now() >= e) {
                break 'stream;
            }
            if send_failures.load(Ordering::Relaxed) > 30 {
                eprintln!("连续发送失败 → 会话结束");
                break 'stream;
            }
            if ingress.poll(&mut received_reports).is_some() {
                break 'stream;
            }
            if let Some(shape) = host_cursor.poll() {
                let _ = outgoing.send(
                    Kind::Control,
                    &control::encode(&control::Msg::Cursor { v: 1, shape }),
                );
            }
            if let Some(clipboard) = &host_clipboard {
                if let Some(text) = clipboard.poll_local() {
                    clip_sync.offer_local(&text);
                }
            }
            ingress.drain_control(&mut control_events);
            for ev in control_events.drain(..) {
                match ev {
                    HostControlEvent::ClipboardAck { id } => {
                        if host_clipboard.is_some() {
                            clip_sync.on_ack(id);
                        }
                    }
                    HostControlEvent::ClipboardChunk {
                        id,
                        idx,
                        total,
                        data,
                    } => {
                        if let Some(clipboard) = &host_clipboard {
                            let (ack, done) = clip_sync.on_chunk(id, idx, total, data);
                            if let Some(ack_msg) = ack {
                                let _ = outgoing.send(Kind::Control, &control::encode(&ack_msg));
                            }
                            if let Some(full) = done {
                                clipboard.set_remote(full);
                            }
                        }
                    }
                    HostControlEvent::SelectDisplay { name } => {
                        let target_name = if name.eq_ignore_ascii_case("next") {
                            match enumerate_displays() {
                                Ok(displays) if !displays.is_empty() => {
                                    let active_disp = media_ref.active_display_name();
                                    let cur = session_media_opts
                                        .capture_display
                                        .as_deref()
                                        .or(active_disp.as_deref());
                                    let next_idx = cur
                                        .and_then(|c| {
                                            displays
                                                .iter()
                                                .position(|d| d.name.eq_ignore_ascii_case(c))
                                        })
                                        .map(|i| (i + 1) % displays.len())
                                        .unwrap_or(0);
                                    Some(displays[next_idx].name.clone())
                                }
                                _ => None,
                            }
                        } else {
                            Some(name)
                        };
                        if let Some(target) = target_name {
                            let active = media_ref.active_display_name();
                            if active
                                .as_deref()
                                .is_some_and(|a| a.eq_ignore_ascii_case(&target))
                            {
                                send_displays_update(&outgoing, active);
                                continue;
                            }
                            let prev_disp = session_media_opts.capture_display.clone();
                            session_media_opts.capture_display = Some(target);
                            let br = abr.as_ref().map(|c| c.current_bps).unwrap_or(cfg_bitrate);
                            match reopen_and_broadcast(
                                media_ref,
                                &session_media_opts,
                                &clock,
                                br,
                                &mut cfg,
                                &ingress,
                                &retransmit_cache,
                                &outgoing,
                                &idr_hint,
                                cfg_fps,
                                cfg_bitrate,
                                cfg_parity,
                            ) {
                                Ok((nw, nh)) => {
                                    let active_name = media_ref.active_display_name();
                                    *active_display_shared.lock().unwrap() = active_name.clone();
                                    if matches!(role, WorkerRole::Primary) {
                                        desktop_hub.set_active_display(active_name);
                                    }
                                    println!(
                                        "{} 切换采集显示源：{:?} ({nw}x{nh})",
                                        ts(),
                                        media_ref.active_display_name()
                                    );
                                }
                                Err(e) => {
                                    eprintln!("切换显示器失败: {e:#}");
                                    session_media_opts.capture_display = prev_disp;
                                    let _ = media_ref.start_session(
                                        &session_media_opts,
                                        clock.clone(),
                                        br,
                                        actual_codec,
                                    );
                                    let active_name = media_ref.active_display_name();
                                    *active_display_shared.lock().unwrap() = active_name.clone();
                                    if matches!(role, WorkerRole::Primary) {
                                        desktop_hub.set_active_display(active_name);
                                    }
                                }
                            }
                        }
                    }
                    HostControlEvent::SetResolution {
                        w: rw,
                        h: rh,
                        scale,
                    } => {
                        let target_disp = session_media_opts
                            .capture_display
                            .clone()
                            .or_else(|| media_ref.active_display_name());
                        match res_guard.set_resolution(target_disp.as_deref(), rw, rh, scale) {
                            Ok(applied_name) => {
                                session_media_opts.capture_display = Some(applied_name);
                                let br = abr.as_ref().map(|c| c.current_bps).unwrap_or(cfg_bitrate);
                                match reopen_and_broadcast(
                                    media_ref,
                                    &session_media_opts,
                                    &clock,
                                    br,
                                    &mut cfg,
                                    &ingress,
                                    &retransmit_cache,
                                    &outgoing,
                                    &idr_hint,
                                    cfg_fps,
                                    cfg_bitrate,
                                    cfg_parity,
                                ) {
                                    Ok((nw, nh)) => {
                                        let active_name = media_ref.active_display_name();
                                        *active_display_shared.lock().unwrap() = active_name.clone();
                                        if matches!(role, WorkerRole::Primary) {
                                            desktop_hub.set_active_display(active_name);
                                        }
                                        println!("{} 调整远端分辨率：{nw}x{nh}", ts());
                                    }
                                    Err(e) => {
                                        eprintln!("重开采集/编码失败: {e:#}");
                                        enc_broken = true;
                                        break 'stream;
                                    }
                                }
                            }
                            Err(e) => eprintln!("调整远端分辨率失败: {e:#}"),
                        }
                    }
                    HostControlEvent::SetAudioMode { mode } => {
                        if let Some(guard) = &mut audio_guard {
                            if audio_mode != mode {
                                audio_mode = mode;
                                guard.apply(audio_mode);
                                println!("{} 切换声音模式：{}", ts(), audio_mode.label_zh());
                            }
                        }
                    }
                    HostControlEvent::SetStreamParams {
                        fps: req_fps,
                        bitrate: req_bitrate,
                        parity: req_parity,
                    } => {
                        let mut changed = false;
                        let mut fps_changed = false;
                        let mut requested_target_bps: Option<u32> = None;
                        if let Some(next_fps) = req_fps.filter(|&v| v > 0) {
                            let clamped = next_fps.clamp(15, 240);
                            #[cfg(target_os = "linux")]
                            let clamped = {
                                let active_disp_name = session_media_opts
                                    .capture_display
                                    .clone()
                                    .or_else(|| media_ref.active_display_name());
                                let (capped, aligned) =
                                    cap_linux_fps_to_display(clamped, active_disp_name.as_deref());
                                if let Some((disp_name, hz)) = aligned {
                                    println!(
                                        "{} 显示器 {disp_name} 刷新率为 {hz}Hz，热更新帧率由 {}fps 自动对齐为 {}fps",
                                        ts(),
                                        clamped,
                                        capped
                                    );
                                }
                                capped.clamp(15, 240)
                            };
                            if clamped != cfg_fps {
                                cfg_fps = clamped;
                                session_period = Duration::from_secs_f64(1.0 / f64::from(cfg_fps));
                                session_media_opts.fps = cfg_fps;
                                next = Instant::now();
                                fps_changed = true;
                                changed = true;
                            }
                        }
                        if let Some(next_bps) = req_bitrate.filter(|&v| v > 0) {
                            let clamped = next_bps.clamp(500_000, 100_000_000);
                            cfg_bitrate = clamped;
                            let target_bps = if let Some(controller) = abr.as_mut() {
                                controller.reconfigure_ceiling(clamped, clock.now_us())
                            } else {
                                clamped
                            };
                            bitrate_pending = None;
                            requested_target_bps = Some(target_bps);
                            changed = true;
                        }
                        if fps_changed {
                            match media_ref.set_fps(
                                &session_media_opts,
                                cfg_fps,
                                requested_target_bps,
                            ) {
                                Ok(restarted) => {
                                    println!(
                                        "{} 控制端实时调整目标帧率：{}fps（encoder_restarted={restarted}）",
                                        ts(),
                                        cfg_fps
                                    );
                                }
                                Err(e) => {
                                    eprintln!("实时调整采集/编码帧率失败（已更新发送周期）: {e:#}");
                                }
                            }
                        } else if let Some(target_bps) = requested_target_bps {
                            match media_ref.set_bitrate(&session_media_opts, target_bps) {
                                Ok(restarted) => {
                                    println!(
                                        "{} 控制端实时调整码率上限：{} bps（encoder_restarted={restarted}）",
                                        ts(),
                                        target_bps
                                    );
                                }
                                Err(e) => {
                                    eprintln!("实时调整编码码率失败（已记录目标码率）: {e:#}");
                                }
                            }
                        }
                        if let Some(next_parity) = req_parity {
                            let clamped = next_parity.min(32);
                            if clamped != cfg_parity {
                                cfg_parity = clamped;
                                changed = true;
                            }
                        }
                        if changed {
                            let (cur_w, cur_h) = media_ref.dims().unwrap_or((actual_w, actual_h));
                            cfg = control::Msg::config_with_codec(
                                cur_w,
                                cur_h,
                                cfg_fps,
                                cfg_bitrate,
                                cfg_parity,
                                Some(actual_codec),
                            );
                            ingress.update_config(cfg.clone());
                            let _ = outgoing.send(Kind::Control, &control::encode(&cfg));
                            idr_hint.store(true, Ordering::Relaxed);
                            println!(
                                "{} 控制端热更新串流参数：{}x{}@{}fps bitrate={} parity={}",
                                ts(),
                                cur_w,
                                cur_h,
                                cfg_fps,
                                cfg_bitrate,
                                cfg_parity
                            );
                        }
                    }
                    HostControlEvent::PhoneControl { .. } => {}
                    HostControlEvent::SetCaptureCursor { enabled } => {
                        coord.set_cursor_capture(role, enabled);
                    }
                }
            }
            let effective_cursor = base_media_opts.capture_cursor || coord.any_cursor_capture();
            if session_media_opts.capture_cursor != effective_cursor {
                session_media_opts.capture_cursor = effective_cursor;
                host_cursor.set_capture_cursor(effective_cursor);
                match media_ref.set_cursor_capture(effective_cursor) {
                    Ok(()) => {
                        println!(
                            "{} [{}] 切换画面内光标采集：{}",
                            ts(),
                            role.default_slot_spec(),
                            if effective_cursor {
                                "开启（相对鼠标）"
                            } else {
                                "关闭（绝对鼠标）"
                            }
                        );
                    }
                    Err(e) => {
                        eprintln!(
                            "[{}] 切换画面内光标采集({effective_cursor})失败: {e:#}",
                            role.default_slot_spec()
                        );
                    }
                }
                next = Instant::now();
            }
            if host_clipboard.is_some() {
                for msg in clip_sync.poll_send(Instant::now()) {
                    let _ = outgoing.send(Kind::Control, &control::encode(&msg));
                }
            }
            if let Some(sa) = &system_audio {
                sa.drain(|body| {
                    if !audio_mode.streams_to_viewer() {
                        return;
                    }
                    if outgoing.send(Kind::Audio, body).is_err() && !audio_send_logged {
                        eprintln!("系统声音发送失败，画面继续");
                        audio_send_logged = true;
                    }
                });
            }
            for received in received_reports.drain(..) {
                if let Some(accepted) = feedback.accept(received.report, received.received_us) {
                    network_media.feedback_reports_accepted += 1;
                    if let Some(controller) = &mut abr {
                        if let Some(decision) = controller.observe(accepted, clock.now_us()) {
                            bitrate_pending = Some(decision);
                        }
                    }
                    if feedback_recent.len() == 120 {
                        feedback_recent.pop_front();
                    }
                    feedback_recent.push_back(accepted);
                } else {
                    network_media.feedback_reports_rejected += 1;
                }
            }
            if let Some(probe) = feedback.probe_due(clock.now_us()) {
                wire::feedback::Message::Probe(probe).encode(&mut feedback_body);
                network_media.feedback_probe_attempts += 1;
                if outgoing.send(Kind::Feedback, &feedback_body).is_ok() {
                    network_media.feedback_send_api_ok += 1;
                }
            }

            if bitrate_pending.is_none() {
                if let Some(controller) = abr.as_mut() {
                    if let Some(decision) =
                        controller.observe_no_feedback(clock.now_us(), frames > 0)
                    {
                        bitrate_pending = Some(decision);
                    }
                }
            }
            if let Some(decision) = bitrate_pending.take() {
                let applied = match media_ref.set_bitrate(&session_media_opts, decision.target_bps)
                {
                    Ok(restarted) => {
                        eprintln!("ABR {:?}: {} -> {} bps (encoder restarted={restarted}; output must be measured)", decision.reason, decision.from_bps, decision.target_bps);
                        Some(restarted)
                    }
                    Err(e) => {
                        eprintln!("ABR disabled after encoder rejected target: {e:#}");
                        None
                    }
                };
                if let Some(controller) = &mut abr {
                    controller.finish(decision, clock.now_us(), applied);
                }
            }
            let keepalive = video_keepalive_due(last_sent, Instant::now());
            if keepalive && frames == 0 {
                idr_hint.store(true, Ordering::Relaxed);
            }
            let force_idr = idr_hint.swap(false, Ordering::Relaxed);
            let au = match media_ref.next(next, force_idr, keepalive, &clock, &trace) {
                Ok(stream_media::NextAu::Frame(a)) => {
                    #[cfg(windows)]
                    {
                        console_recovery_tried = false;
                    }
                    a
                }
                Ok(stream_media::NextAu::Idle) => {
                    #[cfg(windows)]
                    if !console_recovery_tried
                        && video_keepalive_due(last_sent, Instant::now())
                        && winmedia::is_session_off_console()
                    {
                        console_recovery_tried = true;
                        eprintln!(
                            "{} 检测到桌面会话脱离控制台（如 RDP 断开），切回控制台并重建采集",
                            ts()
                        );
                        let br = abr.as_ref().map(|c| c.current_bps).unwrap_or(cfg_bitrate);
                        match reopen_and_broadcast(
                            media_ref,
                            &session_media_opts,
                            &clock,
                            br,
                            &mut cfg,
                            &ingress,
                            &retransmit_cache,
                            &outgoing,
                            &idr_hint,
                            cfg_fps,
                            cfg_bitrate,
                            cfg_parity,
                        ) {
                            Ok((nw, nh)) => {
                                let active_name = media_ref.active_display_name();
                                *active_display_shared.lock().unwrap() = active_name.clone();
                                if matches!(role, WorkerRole::Primary) {
                                    desktop_hub.set_active_display(active_name);
                                }
                                println!("{} 控制台恢复，重建采集/编码：{nw}x{nh}", ts());
                                next = Instant::now();
                                continue 'stream;
                            }
                            Err(e) => {
                                eprintln!("切回控制台后重建失败: {e:#}");
                            }
                        }
                    }
                    if !reported_capture_stall
                        && frames == 0
                        && video_keepalive_due(last_sent, Instant::now())
                    {
                        eprintln!("会话已建立，但还没有可发送的画面（采集没有新帧，也没有缓存）");
                        reported_capture_stall = true;
                    }
                    next = Instant::now() + Duration::from_millis(2);
                    continue;
                }
                Ok(stream_media::NextAu::SizeChanged) => {
                    let br = abr.as_ref().map(|c| c.current_bps).unwrap_or(cfg_bitrate);
                    match reopen_and_broadcast(
                        media_ref,
                        &session_media_opts,
                        &clock,
                        br,
                        &mut cfg,
                        &ingress,
                        &retransmit_cache,
                        &outgoing,
                        &idr_hint,
                        cfg_fps,
                        cfg_bitrate,
                        cfg_parity,
                    ) {
                        Ok((nw, nh)) => {
                            let active_name = media_ref.active_display_name();
                            *active_display_shared.lock().unwrap() = active_name.clone();
                            if matches!(role, WorkerRole::Primary) {
                                desktop_hub.set_active_display(active_name);
                            }
                            println!("{} 远端尺寸变化，重建采集/编码：{nw}x{nh}", ts());
                            next = Instant::now();
                            continue 'stream;
                        }
                        Err(e) => {
                            eprintln!("远端尺寸变化后重建失败（会话终止）: {e:#}");
                            enc_broken = true;
                            break 'stream;
                        }
                    }
                }
                Err(e) => {
                    eprintln!("编码失败（会话终止）: {e:#}");
                    enc_broken = true;
                    break;
                }
            };
            let meta = au.meta;
            network_media.encoded_aus += 1;
            network_media.encoded_bytes += au.data.len() as u64;
            let now = Instant::now();
            next = media::pacing::advance_deadline(next, session_period, now);
            let frame_parity = adaptive_parity_for_au(
                au.data.len(),
                au.meta.idr,
                cfg_parity,
                session_shard_payload,
            );
            if let Err(err) = packetizer.packetize(
                &au.data,
                wire_frame_id,
                au.meta.pts_us,
                au.meta.idr,
                frame_parity,
                session_shard_payload,
            ) {
                // 一帧切不开就结束会话的话，下一次 Hello 又要关键帧，画面会一直停。
                eprintln!("分片失败，跳过本帧（会话继续）: {err}");
                continue;
            }
            let mut packets = Vec::with_capacity(packetizer.packets().len());
            let mut frame_bytes = 0usize;
            for p in packetizer.packets() {
                let idx = u16::from_le_bytes(p[4..6].try_into().unwrap());
                let k = u16::from_le_bytes(p[6..8].try_into().unwrap());
                if idx < k {
                    network_media.packetized_data_bytes += p.len() as u64;
                } else {
                    network_media.packetized_parity_bytes += p.len() as u64;
                }
                frame_bytes += p.len();
                packets.push(p.clone());
            }
            let packets = Arc::new(packets);
            retransmit_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(wire_frame_id, Arc::clone(&packets));
            let active_bps = abr.as_ref().map_or(cfg_bitrate, |c| c.current_bps);
            let pace_bps = frame_emit_bps(
                active_bps.saturating_mul(4).min(FRAME_EMIT_CAP),
                frame_bytes,
            );
            // Blocks only while the previous frame is still on the wire.
            if video_tx
                .send(PacedVideo {
                    packets,
                    trace_id: meta.frame_id,
                    pace_bps,
                })
                .is_err()
            {
                eprintln!("视频发送线程已退出");
                break 'stream;
            }
            frames += 1;
            wire_frame_id = wire_frame_id.wrapping_add(1);
            last_sent = Instant::now();
        }
        drop(video_tx);
        let _ = video_send.join();
        let outcome = ingress.shutdown().context("被控端接收/输入线程退出")?;
        let mut preempted_old_peer = None;
        match &outcome.end {
            EndReason::Close => println!("主控请求断开"),
            EndReason::Preempted {
                from,
                config: _,
                hello,
            } => {
                println!("{} 新主控请求连接，抢占当前会话：{from}", ts());
                preempted_old_peer = outcome.transport.peer();
                preempted = Some((*from, hello.clone()));
            }
            EndReason::HeartbeatTimeout => println!("{} 主控失联（5s 无心跳），结束会话", ts()),
            EndReason::SocketErrors => eprintln!("会话中断（连续 socket 错误）→ 回到等待"),
            _ => {}
        }
        network_media.refresh_received = outcome.counters.refresh_received;
        network_media.feedback_malformed = outcome.counters.feedback_malformed;
        let transport_counters = outcome.transport_counters();
        tp = outcome.transport;
        opener = outcome.opener;
        sealer = outgoing.into_sealer().context("恢复封包序号")?;
        if let Some(old_peer) = preempted_old_peer {
            let mut close_pkt = Vec::with_capacity(256);
            sealer.seal(
                Kind::Control,
                &control::encode(&control::Msg::Close {
                    reason: "会话已被新主控接管".into(),
                }),
                &mut close_pkt,
            );
            let _ = tp.send_packet_to(&close_pkt, old_peer);
        }
        trace.set_network_with_feedback_and_bitrate(
            transport_counters,
            network_media,
            None::<()>,
            Some(feedback_recent),
            abr,
        )?;
        let s = trace.summary(warmup_frames);
        if let Some(path) = &json {
            trace
                .export_json(warmup_frames, path)
                .context("export host metrics")?;
        }
        println!(
            "{} 会话结束：{} 帧（send FPS {:.2}, fresh={}, repeated={}, encode P95={}us, nack_rx={}, nack_resent={}）；继续等待新连接…",
            ts(),
            s.frames_total,
            s.send_fps,
            s.fresh_captures,
            s.repeated_captures,
            s.encode_us.p95_us,
            outcome.counters.nack_received,
            outcome.counters.nack_shards_resent,
        );
        if let Some(m) = media.as_mut() {
            m.end_session(enc_broken)?;
        }
        let restored = res_guard.restore_excluding(&created_virtual_displays);
        if role.is_secondary() {
            // 先释放采集与编码器，再退出虚拟屏/SecondDisplayGuard（避免卸载虚拟屏或还原拓扑时访问丢失）
            media = None;
            if let Some(mut g) = secondary_virtual_guard.take() {
                g.release();
            }
            #[cfg(windows)]
            drop(_second_display_guard);
        } else if used_virtual_session {
            // 先释放主采集与编码器，再同步等待副屏释放并销毁虚拟屏幕、恢复物理屏拓扑
            media = None;
            if let Some(mut g) = primary_virtual_guard.take() {
                g.release();
            }
            let skip_idle_reopen = lazy_capture
                || preempted
                    .as_ref()
                    .is_some_and(|(_, p)| p.virtual_display_mode.is_some_and(|m| m.is_enabled()));
            if !is_stopped() && !skip_idle_reopen {
                if let Ok(reopened) =
                    stream_media::StreamMedia::open(&base_media_opts, clock.clone())
                {
                    media = Some(reopened);
                }
            }
        } else if lazy_capture && preempted.is_none() {
            // 空闲释放采集会话（WGC/DXGI/Wayland），避免无观看端时持续占用 GPU 与电量
            media = None;
        } else if restored || session_media_opts.capture_display != base_media_opts.capture_display
        {
            if let Ok(reopened) = stream_media::StreamMedia::open(&base_media_opts, clock.clone()) {
                media = Some(reopened);
            }
        }
    }
    if let Some((daemon, fullname)) = mdns {
        let _ = daemon.unregister(&fullname);
    }
    Ok(())
}

/// 注册 mDNS 服务；返回 (daemon, 全名) 以便会话结束后注销。
fn announce_mdns(port: u16) -> Option<(mdns_sd::ServiceDaemon, String)> {
    let daemon = mdns_sd::ServiceDaemon::new().ok()?;
    let ip = local_addrs()
        .into_iter()
        .find_map(|a| a.parse::<std::net::IpAddr>().ok())
        .unwrap_or("0.0.0.0".parse().unwrap());
    let host = local_hostname();
    let instance = format!("moradesk-{host}");
    let fullname = format!("{instance}._moradesk._udp.local.");
    let props = [
        ("id", session::identity::local_device_id()),
        ("hostname", host.as_str()),
        ("platform", session::identity::current_platform()),
    ];
    let info = mdns_sd::ServiceInfo::new(
        "_moradesk._udp.local.",
        &instance,
        &format!("{instance}.local."),
        ip,
        port,
        &props[..],
    );
    let info = match info {
        Ok(i) => i,
        Err(e) => {
            eprintln!("mDNS 广播失败（不影响服务）: {e}");
            return None;
        }
    };
    match daemon.register(info) {
        Ok(()) => {
            println!("mDNS 已广播 _moradesk._udp.local.（{ip}:{port}）");
            Some((daemon, fullname))
        }
        Err(e) => {
            eprintln!("mDNS 广播失败（不影响服务）: {e}");
            None
        }
    }
}

pub fn local_hostname() -> String {
    session::identity::local_hostname()
}

pub fn lan_ipv4_addrs() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        fn is_virtual(iface: &str) -> bool {
            let lower = iface.to_ascii_lowercase();
            const PREFIXES: &[&str] = &[
                "docker",
                "br-",
                "veth",
                "virbr",
                "tun",
                "tap",
                "wg",
                "zt",
                "tailscale",
            ];
            PREFIXES.iter().any(|p| lower.starts_with(p))
        }

        let mut physical = Vec::new();
        let mut virtual_addrs = Vec::new();
        if let Ok(std::process::Output { stdout, .. }) = std::process::Command::new("ip")
            .args(["-4", "-br", "addr"])
            .output()
        {
            for line in String::from_utf8_lossy(&stdout).lines() {
                let mut cols = line.split_whitespace();
                let Some(iface) = cols.next() else {
                    continue;
                };
                let Some(state) = cols.next() else {
                    continue;
                };
                if iface == "lo" || state.eq_ignore_ascii_case("DOWN") {
                    continue;
                }
                for token in cols {
                    let ip = token.split('/').next().unwrap_or(token);
                    if !ip.contains('.') || ip.starts_with("127.") || ip.starts_with("169.254.") {
                        continue;
                    }
                    if ip.parse::<std::net::Ipv4Addr>().is_err() {
                        continue;
                    }
                    let bucket = if is_virtual(iface) {
                        &mut virtual_addrs
                    } else {
                        &mut physical
                    };
                    if !bucket.contains(&ip.to_string()) {
                        bucket.push(ip.to_string());
                    }
                }
            }
        }
        physical.extend(virtual_addrs);
        if !physical.is_empty() {
            return physical;
        }
    }

    let mut fallback = Vec::new();
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("198.51.100.1:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                if let std::net::IpAddr::V4(v4) = local.ip() {
                    if !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() {
                        fallback.push(v4.to_string());
                    }
                }
            }
        }
    }
    for ip in local_addrs() {
        if !ip.starts_with("127.") && !ip.starts_with("169.254.") && !fallback.contains(&ip) {
            fallback.push(ip);
        }
    }
    fallback
}

/// 枚举本机所有有效 IPv4 地址（含物理局域网与隧道接口），用于准确的本机 (`is_self`) 识别。
pub fn all_local_ipv4_addrs() -> Vec<String> {
    use std::net::ToSocketAddrs;

    let mut out = lan_ipv4_addrs();
    let mut push_v4 = |v4: std::net::Ipv4Addr| {
        if !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() {
            let s = v4.to_string();
            if !out.contains(&s) {
                out.push(s);
            }
        }
    };
    if let Ok(addrs) = (local_hostname().as_str(), 0u16).to_socket_addrs() {
        for sa in addrs {
            if let std::net::IpAddr::V4(v4) = sa.ip() {
                push_v4(v4);
            }
        }
    }
    for ip in local_addrs() {
        if let Ok(v4) = ip.parse::<std::net::Ipv4Addr>() {
            push_v4(v4);
        }
    }
    out
}

pub fn local_addrs() -> Vec<String> {
    let mut out = Vec::new();
    #[cfg(target_os = "linux")]
    if let Ok(std::process::Output { stdout, .. }) = std::process::Command::new("ip")
        .args(["-4", "-br", "addr"])
        .output()
    {
        for line in String::from_utf8_lossy(&stdout).lines() {
            // 布局：IFNAME STATE ADDR[/plen] ...
            if let Some(addr) = line.split_whitespace().nth(2) {
                if addr.contains('.') {
                    out.push(addr.split('/').next().unwrap_or(addr).to_string());
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &mut out;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_fps_for_display_hz_respects_physical_refresh_bounds() {
        assert_eq!(cap_fps_for_display_hz(144, Some(60)), 60);
        assert_eq!(cap_fps_for_display_hz(60, Some(144)), 60);
        assert_eq!(cap_fps_for_display_hz(144, None), 144);
        assert_eq!(cap_fps_for_display_hz(144, Some(0)), 144);
    }

    #[test]
    fn cursor_capture_broadcasts_across_all_screen_workers_and_clears_on_drop() {
        let coord = Arc::new(VirtualSessionCoordinator::new());
        assert!(!coord.any_cursor_capture());

        {
            let _g1 = CursorCaptureGuard {
                coord: Arc::clone(&coord),
                role: WorkerRole::Primary,
            };
            let _g2 = CursorCaptureGuard {
                coord: Arc::clone(&coord),
                role: WorkerRole::Secondary(2),
            };
            coord.set_cursor_capture(WorkerRole::Primary, true);
            assert!(coord.any_cursor_capture());

            // Secondary enabling and disabling does not clear primary's lock.
            coord.set_cursor_capture(WorkerRole::Secondary(2), true);
            coord.set_cursor_capture(WorkerRole::Secondary(2), false);
            assert!(coord.any_cursor_capture());
        }
        // Dropping guards clears any lingering cursor lock automatically.
        assert!(!coord.any_cursor_capture());
    }
}

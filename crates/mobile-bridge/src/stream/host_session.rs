//! Android 被控端核心：UDP `:16890` 服务循环、旋转几何热更新、剪贴板同步、H.264 分片与无障碍输入队列（零 async）。

use super::h264;
use super::host_input::{from_phone_action, AndroidHostAction, AndroidInputTranslator};
use metrics::Clock;
use session::adaptive_bitrate::AdaptiveBitrate;
use session::clipboard::ClipboardSync;
use session::control::{self, AudioMode, DisplayInfo, HelloPrefs, VirtualDisplayMode};
use session::feedback::HostFeedback;
use session::file_transfer::FileDropServer;
use session::host_ingress::{
    EndReason, HostControlEvent, HostIngress, InputDisposition, ShardRetransmitCache,
    MAX_PENDING_REPORTS,
};
use session::input_dispatch::PacketSender;
use session::UdpTransport;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use wire::feedback::{Message as FeedbackMessage, PROBE_LEN};
use wire::video::Packetizer;
use wire::{audio, Kind, Opener, Sealer};

const FRAME_SEND_BUDGET: Duration = Duration::from_millis(8);
const FRAME_EMIT_CAP: u32 = 64_000_000;
const VIDEO_KEEPALIVE: Duration = Duration::from_secs(3);
const MAX_VIDEO_OUTBOX: usize = 2;
const MAX_AUDIO_OUTBOX: usize = 16;
const MAX_ACTION_QUEUE: usize = 64;
/// 1100B shard payload => 1152B stream pkt / 1225B Ch1 outer / 1180B TUN inner (< 1280 MTU),
/// cutting UDP PPS, Noise encrypt/decrypt calls, and Wi-Fi MAC frames by ~27% vs 800B shards.
const MOBILE_SHARD_PAYLOAD: usize = 1100;

/// Proportional FEC parity: prevents sending 8 redundant parity shards on tiny 1..4-shard P-frames
/// (which caused 300-900% packet bloat on phone-to-phone Wi-Fi/TUN links) while keeping strong
/// protection on large P-frames and IDR keyframes.
fn adaptive_parity_for_au(au_len: usize, shard_payload: usize, max_parity: u8) -> u8 {
    if max_parity == 0 || au_len == 0 {
        return 0;
    }
    let sp = shard_payload.max(1);
    let k = au_len.div_ceil(sp);
    let scaled = if k <= 2 {
        1
    } else if k <= 6 {
        2
    } else if k <= 16 {
        (k / 3).max(2)
    } else {
        (k / 4).max(3)
    };
    scaled.min(usize::from(max_parity)) as u8
}

#[derive(Clone, Copy, Debug, Default)]
pub struct HostStats {
    pub connected: bool,
    pub enc_width: u32,
    pub enc_height: u32,
    pub fps: u32,
    pub sent_frames: u64,
    pub sent_audio_packets: u64,
    pub rtt_ms: i32,
    pub control_enabled: bool,
    pub actions_dispatched: u64,
    pub session_epoch: u64,
}

#[derive(Clone, Copy)]
struct HostGeometry {
    enc_w: u16,
    enc_h: u16,
    phys_w: u32,
    phys_h: u32,
    revision: u64,
}

struct HostVideoAu {
    data: Vec<u8>,
    pts_us: u64,
    is_idr: bool,
}

#[derive(Default)]
struct VideoOutbox {
    active: bool,
    frames: VecDeque<HostVideoAu>,
}

#[derive(Default)]
struct AudioOutbox {
    active: bool,
    chunks: VecDeque<Vec<u8>>,
    next_seq: u32,
}

#[derive(Default)]
struct ActionQueue {
    items: VecDeque<AndroidHostAction>,
    stopped: bool,
}

struct SharedHostStats {
    connected: bool,
    enc_width: u16,
    enc_height: u16,
    fps: u32,
    sent_frames: u64,
    sent_audio_packets: u64,
    rtt_ms: Option<i32>,
    actions_dispatched: u64,
    session_epoch: u64,
}

struct PacedVideo {
    packets: Arc<Vec<Vec<u8>>>,
    pace_bps: u32,
}

pub struct MobileHost {
    bind_host: String,
    local_port: u16,
    stop: Arc<AtomicBool>,
    end_session: Arc<AtomicBool>,
    idr_requested: Arc<AtomicBool>,
    target_bitrate_bps: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    control_enabled: Arc<AtomicBool>,
    wants_audio: Arc<AtomicBool>,
    geometry: Arc<Mutex<HostGeometry>>,
    cached_csd: Arc<Mutex<Vec<u8>>>,
    clip_sync: Arc<Mutex<ClipboardSync>>,
    remote_clipboard: Arc<Mutex<Option<String>>>,
    video_outbox: Arc<(Mutex<VideoOutbox>, Condvar)>,
    audio_outbox: Arc<Mutex<AudioOutbox>>,
    action_q: Arc<(Mutex<ActionQueue>, Condvar)>,
    file_drop: Mutex<Option<FileDropServer>>,
    received_files: Arc<Mutex<VecDeque<String>>>,
    stats: Arc<Mutex<SharedHostStats>>,
    supervisor: Mutex<Option<JoinHandle<()>>>,
}

impl MobileHost {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        bind_addr: &str,
        enc_w: u16,
        enc_h: u16,
        phys_w: u32,
        phys_h: u32,
        fps: u32,
        bitrate: u32,
        parity: u8,
    ) -> Result<Self, String> {
        if enc_w < 64 || enc_h < 64 {
            return Err("编码尺寸必须 >= 64x64".into());
        }
        let fps = fps.clamp(1, 240);
        let bitrate = bitrate.clamp(500_000, 200_000_000);
        let parity = parity.min(32);
        let tp = UdpTransport::bind_local(bind_addr, 7)
            .map_err(|e| format!("绑定 UDP {bind_addr} 失败: {e}"))?;
        let local_addr = tp.local_addr();
        let bind_host = local_addr
            .as_ref()
            .map(|a| a.ip().to_string())
            .unwrap_or_else(|_| "0.0.0.0".to_string());
        let local_port = local_addr
            .map(|a| a.port())
            .unwrap_or(astmora_control_proto::DEFAULT_STREAM_UDP_PORT);

        let stop = Arc::new(AtomicBool::new(false));
        let end_session = Arc::new(AtomicBool::new(false));
        let idr_requested = Arc::new(AtomicBool::new(true));
        let target_bitrate_bps = Arc::new(AtomicU32::new(0));
        let target_fps = Arc::new(AtomicU32::new(0));
        let control_enabled = Arc::new(AtomicBool::new(false));
        let wants_audio = Arc::new(AtomicBool::new(false));
        let geometry = Arc::new(Mutex::new(HostGeometry {
            enc_w,
            enc_h,
            phys_w: phys_w.max(1),
            phys_h: phys_h.max(1),
            revision: 1,
        }));
        let cached_csd = Arc::new(Mutex::new(Vec::new()));
        let clip_sync = Arc::new(Mutex::new(ClipboardSync::new()));
        let remote_clipboard = Arc::new(Mutex::new(None));
        let video_outbox = Arc::new((Mutex::new(VideoOutbox::default()), Condvar::new()));
        let audio_outbox = Arc::new(Mutex::new(AudioOutbox::default()));
        let action_q = Arc::new((Mutex::new(ActionQueue::default()), Condvar::new()));
        let received_files = Arc::new(Mutex::new(VecDeque::new()));
        let stats = Arc::new(Mutex::new(SharedHostStats {
            connected: false,
            enc_width: enc_w,
            enc_height: enc_h,
            fps,
            sent_frames: 0,
            sent_audio_packets: 0,
            rtt_ms: None,
            actions_dispatched: 0,
            session_epoch: 0,
        }));

        let supervisor = std::thread::Builder::new()
            .name("moradesk-andr-host".into())
            .spawn({
                let stop = Arc::clone(&stop);
                let end_session = Arc::clone(&end_session);
                let idr_requested = Arc::clone(&idr_requested);
                let target_bitrate_bps = Arc::clone(&target_bitrate_bps);
                let target_fps = Arc::clone(&target_fps);
                let control_enabled = Arc::clone(&control_enabled);
                let wants_audio = Arc::clone(&wants_audio);
                let geometry = Arc::clone(&geometry);
                let clip_sync = Arc::clone(&clip_sync);
                let remote_clipboard = Arc::clone(&remote_clipboard);
                let video_outbox = Arc::clone(&video_outbox);
                let audio_outbox = Arc::clone(&audio_outbox);
                let action_q = Arc::clone(&action_q);
                let stats = Arc::clone(&stats);
                move || {
                    host_supervisor(
                        tp,
                        fps,
                        bitrate,
                        parity,
                        stop,
                        end_session,
                        idr_requested,
                        target_bitrate_bps,
                        target_fps,
                        control_enabled,
                        wants_audio,
                        geometry,
                        clip_sync,
                        remote_clipboard,
                        video_outbox,
                        audio_outbox,
                        action_q,
                        stats,
                    );
                }
            })
            .map_err(|e| format!("启动被控服务线程失败: {e}"))?;

        Ok(Self {
            bind_host,
            local_port,
            stop,
            end_session,
            idr_requested,
            target_bitrate_bps,
            target_fps,
            control_enabled,
            wants_audio,
            geometry,
            cached_csd,
            clip_sync,
            remote_clipboard,
            video_outbox,
            audio_outbox,
            action_q,
            file_drop: Mutex::new(None),
            received_files,
            stats,
            supervisor: Mutex::new(Some(supervisor)),
        })
    }

    pub fn wants_audio(&self) -> bool {
        self.wants_audio.load(Ordering::Acquire)
    }

    pub fn enable_file_drop(&self, dir: PathBuf) -> Result<(), String> {
        let mut slot = self.file_drop.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Ok(());
        }
        let bind_addr = format!("{}:{}", self.bind_host, self.local_port);
        let received = Arc::clone(&self.received_files);
        let action_q = Arc::clone(&self.action_q);
        let server = FileDropServer::bind_with_rpc(
            &bind_addr,
            dir,
            Arc::clone(&self.stop),
            move |rf| {
                let mut q = received.lock().unwrap_or_else(|e| e.into_inner());
                if q.len() >= 32 {
                    q.pop_front();
                }
                q.push_back(rf.saved_path.to_string_lossy().into_owned());
                drop(q);
                action_q.1.notify_one();
            },
            Some(Arc::new(dispatch_android_rpc)),
        )
        .map_err(|e| format!("启动文件/控制接收端口 {bind_addr} 失败: {e}"))?;
        *slot = Some(server);
        Ok(())
    }

    pub fn take_received_file(&self) -> Option<String> {
        self.received_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn reset_encoder(&self) {
        self.cached_csd
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        {
            let (lock, cv) = &*self.video_outbox;
            lock.lock().unwrap_or_else(|e| e.into_inner()).frames.clear();
            cv.notify_one();
        }
        self.idr_requested.store(true, Ordering::Release);
    }

    pub fn disconnect_peer(&self) {
        self.end_session.store(true, Ordering::Release);
        self.video_outbox.1.notify_all();
    }

    pub fn update_geometry(&self, enc_w: u16, enc_h: u16, phys_w: u32, phys_h: u32) -> bool {
        if enc_w < 64 || enc_h < 64 || phys_w == 0 || phys_h == 0 {
            return false;
        }
        let changed = {
            let mut g = self.geometry.lock().unwrap_or_else(|e| e.into_inner());
            if g.enc_w == enc_w && g.enc_h == enc_h && g.phys_w == phys_w && g.phys_h == phys_h {
                false
            } else {
                g.enc_w = enc_w;
                g.enc_h = enc_h;
                g.phys_w = phys_w;
                g.phys_h = phys_h;
                g.revision = g.revision.wrapping_add(1).max(1);
                true
            }
        };
        if changed {
            let mut s = self.stats.lock().unwrap_or_else(|e| e.into_inner());
            s.enc_width = enc_w;
            s.enc_height = enc_h;
        }
        self.reset_encoder();
        true
    }

    pub fn offer_clipboard(&self, text: &str) -> bool {
        let offered = self
            .clip_sync
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .offer_local(text);
        if offered {
            self.video_outbox.1.notify_one();
        }
        offered
    }

    pub fn take_remote_clipboard(&self) -> Option<String> {
        self.remote_clipboard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn submit_video(
        &self,
        data: &[u8],
        pts_us: u64,
        is_idr: bool,
        is_codec_config: bool,
    ) -> bool {
        if self.stop.load(Ordering::Acquire) || data.is_empty() {
            return false;
        }
        if is_codec_config {
            let norm = h264::normalize_csd(data);
            let to_store = if norm.is_empty() {
                h264::prepend_csd_if_needed(&[], data, false)
            } else {
                norm
            };
            if !to_store.is_empty() {
                *self.cached_csd.lock().unwrap_or_else(|e| e.into_inner()) = to_store;
            }
            if !is_idr {
                return true;
            }
        } else if is_idr && h264::contains_sps_pps(data) {
            let norm = h264::normalize_csd(data);
            if !norm.is_empty() {
                *self.cached_csd.lock().unwrap_or_else(|e| e.into_inner()) = norm;
            }
        }

        let au_bytes = {
            let csd = self.cached_csd.lock().unwrap_or_else(|e| e.into_inner());
            h264::prepend_csd_if_needed(&csd, data, is_idr)
        };

        let (lock, cv) = &*self.video_outbox;
        let mut outbox = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !outbox.active {
            return false;
        }
        if is_idr && !outbox.frames.is_empty() {
            outbox.frames.clear();
        }
        if outbox.frames.len() >= MAX_VIDEO_OUTBOX {
            outbox.frames.clear();
            if !is_idr {
                self.idr_requested.store(true, Ordering::Release);
                return false;
            }
        }
        outbox.frames.push_back(HostVideoAu {
            data: au_bytes,
            pts_us,
            is_idr,
        });
        cv.notify_one();
        true
    }

    pub fn submit_audio(&self, pcm: &[u8], rate: u32, channels: u8) -> bool {
        if self.stop.load(Ordering::Acquire) || pcm.is_empty() || rate == 0 || channels == 0 {
            return false;
        }
        let mut outbox = self.audio_outbox.lock().unwrap_or_else(|e| e.into_inner());
        if !outbox.active {
            return false;
        }
        let seq = outbox.next_seq;
        outbox.next_seq = outbox.next_seq.wrapping_add(1);
        let mut pkt = Vec::with_capacity(audio::AUDIO_HEADER_LEN + pcm.len());
        if audio::encode(seq, rate, channels, pcm, &mut pkt).is_err() {
            return false;
        }
        if outbox.chunks.len() >= MAX_AUDIO_OUTBOX {
            outbox.chunks.pop_front();
        }
        outbox.chunks.push_back(pkt);
        drop(outbox);
        self.video_outbox.1.notify_one();
        true
    }

    pub fn take_idr_request(&self) -> bool {
        self.idr_requested.swap(false, Ordering::AcqRel)
    }

    /// 取出待同步至 MediaCodec 的目标码率（bps），无变更返回 0。
    pub fn take_bitrate_update(&self) -> u32 {
        self.target_bitrate_bps.swap(0, Ordering::AcqRel)
    }

    /// 取出待同步至采集端的目标帧率（FPS），无变更返回 0。
    pub fn take_fps_update(&self) -> u32 {
        self.target_fps.swap(0, Ordering::AcqRel)
    }

    pub fn set_control_enabled(&self, enabled: bool) {
        self.control_enabled.store(enabled, Ordering::Release);
    }

    pub fn pop_action(&self, timeout_ms: u32) -> Option<AndroidHostAction> {
        let (lock, cv) = &*self.action_q;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
        loop {
            if let Some(act) = q.items.pop_front() {
                return Some(act);
            }
            if q.stopped || self.stop.load(Ordering::Acquire) {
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
            if timeout_res.timed_out() && q.items.is_empty() {
                return None;
            }
        }
    }

    pub fn stats(&self) -> HostStats {
        let s = self.stats.lock().unwrap_or_else(|e| e.into_inner());
        HostStats {
            connected: s.connected,
            enc_width: u32::from(s.enc_width),
            enc_height: u32::from(s.enc_height),
            fps: s.fps,
            sent_frames: s.sent_frames,
            sent_audio_packets: s.sent_audio_packets,
            rtt_ms: s.rtt_ms.unwrap_or(-1),
            control_enabled: self.control_enabled.load(Ordering::Acquire),
            actions_dispatched: s.actions_dispatched,
            session_epoch: s.session_epoch,
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.wants_audio.store(false, Ordering::Release);
        drop(
            self.file_drop
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        {
            let (lock, cv) = &*self.video_outbox;
            lock.lock().unwrap_or_else(|e| e.into_inner()).active = false;
            cv.notify_all();
        }
        {
            let (lock, cv) = &*self.action_q;
            lock.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
            cv.notify_all();
        }
        if let Some(handle) = self
            .supervisor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(target_env = "ohos")))]
fn send_loopback_rpc(port: u16, clean_req: &str, read_timeout_secs: u64) -> Result<String, String> {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpStream;

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("CONNECT_ERR:{e}"))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(read_timeout_secs)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let line = format!("RPC {clean_req}\n");
    stream
        .write_all(line.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("发送本地 RPC 失败: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut resp = String::new();
    let n = reader
        .read_line(&mut resp)
        .map_err(|e| format!("读取本地 RPC 响应失败: {e}"))?;
    if n == 0 {
        return Err("本地引擎未返回 RPC 响应".into());
    }
    Ok(resp.trim_end_matches(['\r', '\n']).to_string())
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(target_env = "ohos")))]
fn is_shell_primary_cmd(cmd: &str) -> bool {
    matches!(
        cmd,
        "list_apps"
            | "open_app"
            | "detach_top_app"
            | "virtual.open"
            | "virtual.list"
            | "virtual.show"
            | "virtual.close"
            | "virtual.resize"
            | "virtual.close_if_main_foreground"
            | "display.power"
            | "shell.status"
            | "shell.input"
            | "shell.screencap"
            | "wake_agent"
    )
}

#[cfg(all(any(target_os = "linux", target_os = "android"), not(target_env = "ohos")))]
pub fn dispatch_android_rpc(req: &str) -> Result<String, String> {
    const SHELL_LOOPBACK_PORT: u16 = 46556;
    const AGENT_LOOPBACK_PORT: u16 = 46557;

    let clean = req.trim();
    if clean.is_empty() || clean.contains(['\r', '\n']) {
        return Err("RPC 请求非法".into());
    }
    let cmd = serde_json::from_str::<serde_json::Value>(clean)
        .ok()
        .and_then(|v| v.get("cmd").and_then(|c| c.as_str()).map(ToOwned::to_owned))
        .unwrap_or_default();

    if is_shell_primary_cmd(&cmd) {
        match send_loopback_rpc(SHELL_LOOPBACK_PORT, clean, 15) {
            Ok(resp) => return Ok(resp),
            Err(err) if err.starts_with("CONNECT_ERR:") => {
                // Transparently attempt on-device Shizuku / Root self-bootstrap once before failing!
                if let Ok(boost_raw) = send_loopback_rpc(AGENT_LOOPBACK_PORT, r#"{"cmd":"shell.boost"}"#, 6)
                    && serde_json::from_str::<serde_json::Value>(&boost_raw)
                        .ok()
                        .and_then(|v| v.get("running").and_then(|b| b.as_bool()))
                        .unwrap_or(false)
                    && let Ok(resp) = send_loopback_rpc(SHELL_LOOPBACK_PORT, clean, 15)
                {
                    return Ok(resp);
                }
                if cmd == "list_apps" {
                    if let Ok(resp) = send_loopback_rpc(AGENT_LOOPBACK_PORT, clean, 15) {
                        return Ok(resp);
                    }
                }
                return Err(
                    "手机免弹窗特权引擎未运行（请授予 Shizuku / Root 权限，或通过无线/USB ADB 启动 scripts/android-shell-host.sh start）以支持免录屏直连、虚拟屏小窗与息屏控机"
                        .to_string(),
                );
            }
            Err(err) => return Err(err),
        }
    }

    match send_loopback_rpc(AGENT_LOOPBACK_PORT, clean, 28) {
        Ok(resp) => Ok(resp),
        Err(err) if err.starts_with("CONNECT_ERR:") => {
            if send_loopback_rpc(SHELL_LOOPBACK_PORT, r#"{"cmd":"wake_agent"}"#, 6).is_ok() {
                for _ in 0..8 {
                    std::thread::sleep(Duration::from_millis(200));
                    if let Ok(resp) = send_loopback_rpc(AGENT_LOOPBACK_PORT, clean, 28) {
                        return Ok(resp);
                    }
                }
            }
            Err(
                "MoraLink 手机端 Agent 服务未就绪，请在手机上打开一次 MoraLink 应用"
                    .to_string(),
            )
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(all(any(target_os = "linux", target_os = "android"), not(target_env = "ohos"))))]
pub fn dispatch_android_rpc(_req: &str) -> Result<String, String> {
    Err("当前平台不支持 Android 回环控制 RPC".into())
}

impl Drop for MobileHost {
    fn drop(&mut self) {
        self.stop();
    }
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
    let now = Instant::now();
    if deadline > now {
        let remaining = deadline - now;
        // 避免在手机端长时间 100% 忙等自旋引发调度抢占与发热降频
        if remaining > Duration::from_micros(450) {
            std::thread::sleep(remaining - Duration::from_micros(250));
        }
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
    }
    *not_before = Instant::now() + gap;
}

fn enqueue_action(action_q: &(Mutex<ActionQueue>, Condvar), act: AndroidHostAction) {
    let (lock, cv) = action_q;
    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
    match act {
        AndroidHostAction::TouchMove { x, y } => {
            if let Some(AndroidHostAction::TouchMove { x: bx, y: by }) = q.items.back_mut() {
                *bx = x;
                *by = y;
                cv.notify_one();
                return;
            }
        }
        AndroidHostAction::Wheel { x, y, dy } => {
            if let Some(AndroidHostAction::Wheel {
                x: bx,
                y: by,
                dy: bdy,
            }) = q.items.back_mut()
            {
                if bx.abs_diff(x) + by.abs_diff(y) < 120 {
                    *bx = x;
                    *by = y;
                    *bdy = (*bdy).saturating_add(dy).clamp(-2400, 2400);
                    cv.notify_one();
                    return;
                }
            }
        }
        AndroidHostAction::Pinch { x, y, delta } => {
            if let Some(AndroidHostAction::Pinch {
                x: bx,
                y: by,
                delta: bdelta,
            }) = q.items.back_mut()
            {
                if bx.abs_diff(x) + by.abs_diff(y) < 120 {
                    *bx = x;
                    *by = y;
                    *bdelta = (*bdelta).saturating_add(delta).clamp(-720, 720);
                    cv.notify_one();
                    return;
                }
            }
        }
        _ => {}
    }
    if q.items.len() >= MAX_ACTION_QUEUE {
        q.items.pop_front();
    }
    q.items.push_back(act);
    cv.notify_one();
}

fn spawn_paced_video_sender(
    outgoing: PacketSender,
) -> Result<(mpsc::SyncSender<PacedVideo>, JoinHandle<()>), std::io::Error> {
    let (tx, rx) = mpsc::sync_channel::<PacedVideo>(1);
    let handle = std::thread::Builder::new()
        .name("moradesk-andr-hvid".into())
        .spawn(move || {
            let mut pace_at = Instant::now();
            while let Ok(frame) = rx.recv() {
                for pkt in frame.packets.iter() {
                    pace_video_datagram(pkt.len(), frame.pace_bps, &mut pace_at);
                    if outgoing.send(Kind::Video, pkt).is_err() {
                        break;
                    }
                }
            }
        })?;
    Ok((tx, handle))
}

fn build_displays_msg(enc_w: u16, enc_h: u16, fps: u32) -> control::Msg {
    control::Msg::Displays {
        v: 1,
        displays: vec![DisplayInfo {
            name: "Android".into(),
            width: u32::from(enc_w),
            height: u32::from(enc_h),
            hz: Some(fps),
            primary: true,
        }],
        active: "Android".into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn host_supervisor(
    mut tp: UdpTransport,
    default_fps: u32,
    default_bitrate: u32,
    default_parity: u8,
    stop: Arc<AtomicBool>,
    end_session: Arc<AtomicBool>,
    idr_requested: Arc<AtomicBool>,
    target_bitrate_bps: Arc<AtomicU32>,
    target_fps: Arc<AtomicU32>,
    control_enabled: Arc<AtomicBool>,
    wants_audio: Arc<AtomicBool>,
    geometry: Arc<Mutex<HostGeometry>>,
    clip_sync: Arc<Mutex<ClipboardSync>>,
    remote_clipboard: Arc<Mutex<Option<String>>>,
    video_outbox: Arc<(Mutex<VideoOutbox>, Condvar)>,
    audio_outbox: Arc<Mutex<AudioOutbox>>,
    action_q: Arc<(Mutex<ActionQueue>, Condvar)>,
    stats: Arc<Mutex<SharedHostStats>>,
) {
    let clock = Clock::shared();
    let mut sealer = Sealer::plain();
    let mut opener = Opener::plain();
    let mut packetizer = Packetizer::new();
    let mut wire_frame_id = 0u32;
    let mut preempted: Option<(SocketAddr, HelloPrefs)> = None;

    while !stop.load(Ordering::Relaxed) {
        let geom_now = *geometry.lock().unwrap_or_else(|e| e.into_inner());
        let (from, prefs) = if let Some((addr, p)) = preempted.take() {
            tp.learn_peer(addr);
            (addr, p)
        } else {
            match session::wait_host_hello_with_platform(
                &mut tp,
                &mut opener,
                &mut sealer,
                default_fps,
                (geom_now.enc_w, geom_now.enc_h),
                Duration::from_millis(250),
                Some("android"),
            ) {
                Ok(v) => v,
                Err(_) => continue,
            }
        };

        if stop.load(Ordering::Relaxed) {
            break;
        }
        end_session.store(false, Ordering::Release);

        let mut cur_geom = *geometry.lock().unwrap_or_else(|e| e.into_inner());
        let mut cfg_fps = prefs.fps.unwrap_or(default_fps).clamp(15, 240);
        let mut cfg_bitrate = prefs
            .bitrate
            .unwrap_or(default_bitrate)
            .clamp(500_000, 100_000_000);
        let mut cfg_parity = prefs.parity.unwrap_or(default_parity).min(32);
        let mut audio_mode = prefs.audio_mode.unwrap_or(AudioMode::Viewer);
        wants_audio.store(audio_mode.streams_to_viewer(), Ordering::Release);
        let mut auto_blanked_screen = false;
        if prefs.virtual_display_mode == Some(VirtualDisplayMode::Exclusive)
            && control_enabled.load(Ordering::Acquire)
        {
            enqueue_action(&action_q, AndroidHostAction::Global { action: 7 });
            auto_blanked_screen = true;
        }

        let cfg = control::Msg::Config {
            v: 1,
            w: cur_geom.enc_w,
            h: cur_geom.enc_h,
            fps: cfg_fps,
            bitrate: cfg_bitrate,
            parity: cfg_parity,
            platform: Some("android".into()),
            codec: None,
        };
        let mut pkt = Vec::with_capacity(256);
        sealer.seal(Kind::Control, &control::encode(&cfg), &mut pkt);
        if tp.send_packet_to(&pkt, from).is_err() {
            continue;
        }

        let outgoing = PacketSender::new(tp.sender(), sealer);
        let mut displays_msg = build_displays_msg(cur_geom.enc_w, cur_geom.enc_h, cfg_fps);
        let _ = outgoing.send(Kind::Control, &control::encode(&displays_msg));

        {
            let (lock, _) = &*video_outbox;
            let mut ob = lock.lock().unwrap_or_else(|e| e.into_inner());
            ob.frames.clear();
            ob.active = true;
        }
        {
            let mut ao = audio_outbox.lock().unwrap_or_else(|e| e.into_inner());
            ao.chunks.clear();
            ao.active = true;
        }
        {
            let mut s = stats.lock().unwrap_or_else(|e| e.into_inner());
            s.connected = true;
            s.enc_width = cur_geom.enc_w;
            s.enc_height = cur_geom.enc_h;
            s.fps = cfg_fps;
            s.rtt_ms = None;
            s.session_epoch = s.session_epoch.saturating_add(1);
        }
        idr_requested.store(true, Ordering::Release);

        let translator = Arc::new(Mutex::new(AndroidInputTranslator::new(
            u32::from(cur_geom.enc_w),
            u32::from(cur_geom.enc_h),
            cur_geom.phys_w,
            cur_geom.phys_h,
        )));

        let retransmit_cache = Arc::new(Mutex::new(ShardRetransmitCache::default()));
        let ingress = match HostIngress::spawn_with_retransmit(
            tp,
            opener,
            outgoing.clone(),
            cfg,
            Arc::clone(&idr_requested),
            Arc::clone(&retransmit_cache),
            {
                let clock = Arc::clone(&clock);
                move || clock.now_us()
            },
            {
                let control_enabled = Arc::clone(&control_enabled);
                let translator = Arc::clone(&translator);
                let action_q = Arc::clone(&action_q);
                let stats = Arc::clone(&stats);
                move |event| {
                    if !control_enabled.load(Ordering::Acquire) {
                        return Ok(InputDisposition::Unsupported);
                    }
                    let maybe_act = translator
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .handle_event(event);
                    if let Some(act) = maybe_act {
                        enqueue_action(&action_q, act);
                        stats
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .actions_dispatched += 1;
                    }
                    Ok(InputDisposition::Applied)
                }
            },
        ) {
            Ok(ing) => ing,
            Err(_) => break,
        };

        let Ok((video_tx, video_send)) = spawn_paced_video_sender(outgoing.clone()) else {
            let _ = ingress.shutdown();
            break;
        };

        let mut received_reports = Vec::with_capacity(MAX_PENDING_REPORTS);
        let mut control_events = Vec::new();
        let mut feedback = HostFeedback::new(wire::feedback::new_epoch());
        let mut feedback_body = Vec::with_capacity(PROBE_LEN);
        let mut abr = AdaptiveBitrate::new(cfg_bitrate, clock.now_us()).ok();
        let mut active_bitrate = cfg_bitrate;
        let mut session_sent_frames = 0u64;
        // 会话建立时立即同步协商码率与帧率到采集编码器
        target_bitrate_bps.store(active_bitrate, Ordering::Release);
        target_fps.store(cfg_fps, Ordering::Release);
        let mut last_video_sent = Instant::now();
        let mut last_idr_keepalive = Instant::now();

        'stream: loop {
            if stop.load(Ordering::Relaxed) {
                let _ = outgoing.send(
                    Kind::Control,
                    &control::encode(&control::Msg::Close {
                        reason: "host stopped".into(),
                    }),
                );
                break 'stream;
            }
            if end_session.swap(false, Ordering::AcqRel) {
                let _ = outgoing.send(
                    Kind::Control,
                    &control::encode(&control::Msg::Close {
                        reason: "host session ended".into(),
                    }),
                );
                break 'stream;
            }
            let latest_geom = *geometry.lock().unwrap_or_else(|e| e.into_inner());
            if latest_geom.revision != cur_geom.revision {
                cur_geom = latest_geom;
                if let Some(cancel_act) = translator
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .update_geometry(
                        u32::from(cur_geom.enc_w),
                        u32::from(cur_geom.enc_h),
                        cur_geom.phys_w,
                        cur_geom.phys_h,
                    )
                {
                    enqueue_action(&action_q, cancel_act);
                }
                let updated_cfg = control::Msg::Config {
                    v: 1,
                    w: cur_geom.enc_w,
                    h: cur_geom.enc_h,
                    fps: cfg_fps,
                    bitrate: cfg_bitrate,
                    parity: cfg_parity,
                    platform: Some("android".into()),
                    codec: None,
                };
                ingress.update_config(updated_cfg.clone());
                let _ = outgoing.send(Kind::Control, &control::encode(&updated_cfg));
                displays_msg = build_displays_msg(cur_geom.enc_w, cur_geom.enc_h, cfg_fps);
                let _ = outgoing.send(Kind::Control, &control::encode(&displays_msg));
                idr_requested.store(true, Ordering::Release);
            }

            if let Some(reason) = ingress.poll(&mut received_reports) {
                if let EndReason::Preempted { from, hello, .. } = reason {
                    preempted = Some((from, hello));
                }
                break 'stream;
            }
            ingress.drain_control(&mut control_events);
            for ev in control_events.drain(..) {
                match ev {
                    HostControlEvent::SetAudioMode { mode } => {
                        audio_mode = mode;
                        wants_audio.store(mode.streams_to_viewer(), Ordering::Release);
                    }
                    HostControlEvent::SelectDisplay { .. } => {
                        let _ = outgoing.send(Kind::Control, &control::encode(&displays_msg));
                        idr_requested.store(true, Ordering::Release);
                    }
                    HostControlEvent::ClipboardAck { id } => {
                        clip_sync
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .on_ack(id);
                    }
                    HostControlEvent::ClipboardChunk {
                        id,
                        idx,
                        total,
                        data,
                    } => {
                        let (ack, done) = clip_sync
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .on_chunk(id, idx, total, data);
                        if let Some(ack_msg) = ack {
                            let _ = outgoing.send(Kind::Control, &control::encode(&ack_msg));
                        }
                        if let Some(full) = done {
                            *remote_clipboard.lock().unwrap_or_else(|e| e.into_inner()) = Some(full);
                            action_q.1.notify_one();
                        }
                    }
                    HostControlEvent::PhoneControl { action } => {
                        if control_enabled.load(Ordering::Acquire) {
                            if action == control::PhoneAction::ScreenOn {
                                auto_blanked_screen = false;
                            } else if action == control::PhoneAction::ScreenOff {
                                auto_blanked_screen = true;
                            }
                            enqueue_action(&action_q, from_phone_action(action));
                            stats
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .actions_dispatched += 1;
                        }
                    }
                    HostControlEvent::SetStreamParams {
                        fps,
                        bitrate,
                        parity,
                    } => {
                        let mut changed = false;
                        if let Some(next_fps) = fps.filter(|&v| v > 0) {
                            let clamped = next_fps.clamp(15, 240);
                            if clamped != cfg_fps {
                                cfg_fps = clamped;
                                target_fps.store(cfg_fps, Ordering::Release);
                                stats.lock().unwrap_or_else(|e| e.into_inner()).fps = cfg_fps;
                                changed = true;
                            }
                        }
                        if let Some(next_bps) = bitrate.filter(|&v| v > 0) {
                            let clamped = next_bps.clamp(500_000, 100_000_000);
                            cfg_bitrate = clamped;
                            active_bitrate = clamped;
                            if let Some(controller) = abr.as_mut() {
                                active_bitrate =
                                    controller.reconfigure_ceiling(clamped, clock.now_us());
                            }
                            target_bitrate_bps.store(active_bitrate, Ordering::Release);
                            changed = true;
                        }
                        if let Some(next_parity) = parity {
                            let clamped = next_parity.min(32);
                            if clamped != cfg_parity {
                                cfg_parity = clamped;
                                changed = true;
                            }
                        }
                        if changed {
                            let updated_cfg = control::Msg::Config {
                                v: 1,
                                w: cur_geom.enc_w,
                                h: cur_geom.enc_h,
                                fps: cfg_fps,
                                bitrate: cfg_bitrate,
                                parity: cfg_parity,
                                platform: Some("android".into()),
                                codec: None,
                            };
                            ingress.update_config(updated_cfg.clone());
                            let _ = outgoing.send(Kind::Control, &control::encode(&updated_cfg));
                            idr_requested.store(true, Ordering::Release);
                        }
                    }
                    HostControlEvent::SetResolution { .. }
                    | HostControlEvent::SetCaptureCursor { .. } => {}
                }
            }

            let clip_msgs = clip_sync
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .poll_send(Instant::now());
            for msg in clip_msgs {
                let _ = outgoing.send(Kind::Control, &control::encode(&msg));
            }

            for received in received_reports.drain(..) {
                if let Some(accepted) = feedback.accept(received.report, received.received_us) {
                    let rtt = (accepted.probe_round_trip_us / 1000).min(i32::MAX as u64) as i32;
                    stats.lock().unwrap_or_else(|e| e.into_inner()).rtt_ms = Some(rtt);
                    if let Some(controller) = abr.as_mut() {
                        let now_us = clock.now_us();
                        if let Some(decision) = controller.observe(accepted, now_us) {
                            active_bitrate = decision.target_bps;
                            target_bitrate_bps.store(active_bitrate, Ordering::Release);
                            controller.finish(decision, now_us, Some(false));
                        }
                    }
                }
            }
            if let Some(controller) = abr.as_mut() {
                let now_us = clock.now_us();
                if let Some(decision) =
                    controller.observe_no_feedback(now_us, session_sent_frames > 0)
                {
                    active_bitrate = decision.target_bps;
                    target_bitrate_bps.store(active_bitrate, Ordering::Release);
                    controller.finish(decision, now_us, Some(false));
                }
            }
            if let Some(probe) = feedback.probe_due(clock.now_us()) {
                FeedbackMessage::Probe(probe).encode(&mut feedback_body);
                let _ = outgoing.send(Kind::Feedback, &feedback_body);
            }

            if last_video_sent.elapsed() >= VIDEO_KEEPALIVE
                && last_idr_keepalive.elapsed() >= VIDEO_KEEPALIVE
            {
                idr_requested.store(true, Ordering::Release);
                last_idr_keepalive = Instant::now();
            }

            let drained_audio: Vec<Vec<u8>> = {
                let mut ao = audio_outbox.lock().unwrap_or_else(|e| e.into_inner());
                ao.chunks.drain(..).collect()
            };
            if audio_mode.streams_to_viewer() && !drained_audio.is_empty() {
                let mut sent_cnt = 0u64;
                for body in drained_audio {
                    if outgoing.send(Kind::Audio, &body).is_ok() {
                        sent_cnt += 1;
                    }
                }
                if sent_cnt > 0 {
                    stats
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .sent_audio_packets += sent_cnt;
                }
            }

            let next_frame = {
                let (lock, cv) = &*video_outbox;
                let mut ob = lock.lock().unwrap_or_else(|e| e.into_inner());
                if ob.frames.is_empty() && !stop.load(Ordering::Relaxed) {
                    let (guard, _) = cv
                        .wait_timeout(ob, Duration::from_millis(15))
                        .unwrap_or_else(|e| e.into_inner());
                    ob = guard;
                }
                ob.frames.pop_front()
            };

            if let Some(au) = next_frame {
                let eff_parity = adaptive_parity_for_au(
                    au.data.len(),
                    MOBILE_SHARD_PAYLOAD,
                    cfg_parity,
                );
                if packetizer
                    .packetize(
                        &au.data,
                        wire_frame_id,
                        au.pts_us,
                        au.is_idr,
                        eff_parity,
                        MOBILE_SHARD_PAYLOAD,
                    )
                    .is_ok()
                {
                    let packets = Arc::new(packetizer.packets().to_vec());
                    let frame_bytes: usize = packets.iter().map(Vec::len).sum();
                    retransmit_cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(wire_frame_id, Arc::clone(&packets));
                    let pace_bps = frame_emit_bps(
                        active_bitrate.saturating_mul(4).min(FRAME_EMIT_CAP),
                        frame_bytes,
                    );
                    if video_tx.send(PacedVideo { packets, pace_bps }).is_err() {
                        break 'stream;
                    }
                    wire_frame_id = wire_frame_id.wrapping_add(1);
                    session_sent_frames = session_sent_frames.saturating_add(1);
                    last_video_sent = Instant::now();
                    stats.lock().unwrap_or_else(|e| e.into_inner()).sent_frames += 1;
                }
            }
        }

        {
            let (lock, _) = &*video_outbox;
            let mut ob = lock.lock().unwrap_or_else(|e| e.into_inner());
            ob.active = false;
            ob.frames.clear();
        }
        {
            let mut ao = audio_outbox.lock().unwrap_or_else(|e| e.into_inner());
            ao.active = false;
            ao.chunks.clear();
        }
        {
            let mut s = stats.lock().unwrap_or_else(|e| e.into_inner());
            s.connected = preempted.is_some();
            s.rtt_ms = None;
        }
        wants_audio.store(false, Ordering::Release);
        enqueue_action(&action_q, AndroidHostAction::TouchCancel);
        if auto_blanked_screen {
            enqueue_action(&action_q, AndroidHostAction::Global { action: 8 });
        }

        drop(video_tx);
        let _ = video_send.join();

        let Ok(outcome) = ingress.shutdown() else {
            break;
        };
        tp = outcome.transport;
        opener = outcome.opener;
        let Ok(recovered_sealer) = outgoing.into_sealer() else {
            break;
        };
        sealer = recovered_sealer;
    }

    let (lock, cv) = &*action_q;
    lock.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
    cv.notify_all();
}

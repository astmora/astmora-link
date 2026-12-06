//! MoraLink 主控端（viewer）：远端桌面呈现与 Windows 基础键鼠输入。

//! viewer Linux 实现（VAAPI 解码 + winit/wgpu 呈现）。

use crate::mouse_capture::{MouseCapture, Shortcut};
use anyhow::{Context, Result};
use media::{EncodedAu, FrameMeta, PresentationMailbox, VideoDecoder};
use metrics::{Clock, Stage, TraceLog};
use presenter_wgpu::{
    DockButton, HudHintState, HudTone, PhoneAppItem, PhoneDockState, PhonePanelHit, PhonePanelMode,
    PhonePanelState, PhoneVirtualSession, StreamBarButton, StreamBarState, TopBarHit,
    VideoFitMode, VideoViewport,
};
use session::clipboard::ClipboardSync;
use session::control::{self, CursorShape};
use session::input_dispatch::{InputDispatcher, InputSender, PacketSender};
use session::{Transport, UdpTransport};
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use vaapi::{DecodeBackend, Decoder};
#[cfg(target_os = "windows")]
use winmedia::MftDecoder as Decoder;
use wire::video::Assembler;
use wire::{Kind, Opener, Sealer};

type FrameMailbox = Arc<PresentationMailbox<(media::GpuFrame, FrameMeta)>>;

struct FileTransferUiState {
    in_flight: bool,
    permille: Option<u16>,
    banner: Option<String>,
    banner_until: Option<Instant>,
}

impl Default for FileTransferUiState {
    fn default() -> Self {
        Self {
            in_flight: false,
            permille: None,
            banner: None,
            banner_until: None,
        }
    }
}

#[derive(Default)]
struct PhoneAppsData {
    apps: Vec<PhoneAppItem>,
    sessions: Vec<PhoneVirtualSession>,
    loading: bool,
    error: Option<String>,
    launching_pkg: Option<String>,
    loaded_once: bool,
}

fn parse_phone_apps_json(raw: &str) -> std::result::Result<Vec<PhoneAppItem>, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("解析应用列表 JSON 失败: {e}"))?;
    if v.get("ok").and_then(|b| b.as_bool()) != Some(true) {
        let err = v
            .get("error")
            .and_then(|s| s.as_str())
            .unwrap_or("手机未能返回应用列表");
        return Err(err.to_string());
    }
    let arr = v
        .get("apps")
        .and_then(|a| a.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut apps = Vec::with_capacity(arr.len());
    for item in arr {
        let pkg = item
            .get("pkg")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim();
        if pkg.is_empty() {
            continue;
        }
        let label = item
            .get("label")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(pkg);
        let system = item.get("system").and_then(|b| b.as_bool()).unwrap_or(false);
        apps.push(PhoneAppItem {
            pkg: pkg.to_string(),
            label: label.to_string(),
            system,
        });
    }
    Ok(apps)
}

fn parse_phone_sessions_json(raw: &str) -> Vec<PhoneVirtualSession> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    if v.get("ok").and_then(|b| b.as_bool()) != Some(true) {
        return Vec::new();
    }
    let Some(arr) = v.get("sessions").and_then(|a| a.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let port = item
            .get("port")
            .and_then(|p| p.as_u64())
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(0);
        if port == 0 {
            continue;
        }
        let pkg = item
            .get("pkg")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let label = item
            .get("label")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                if pkg.is_empty() {
                    format!("小窗 :{port}")
                } else {
                    pkg.clone()
                }
            });
        let display_id = item
            .get("displayId")
            .and_then(|d| d.as_i64())
            .and_then(|d| i32::try_from(d).ok())
            .unwrap_or(-1);
        out.push(PhoneVirtualSession {
            pkg,
            label,
            display_id,
            port,
        });
    }
    out
}

fn spawn_phone_app_viewer(ip: std::net::IpAddr, port: u16, label: &str) -> Result<()> {
    let exe = std::env::current_exe()
        .ok()
        .map(|p| {
            if p.exists() {
                return p;
            }
            if let Some(s) = p.to_str() {
                if let Some(clean) = s.strip_suffix(" (deleted)") {
                    let cand = std::path::PathBuf::from(clean);
                    if cand.exists() {
                        return cand;
                    }
                }
            }
            p
        })
        .unwrap_or_else(|| std::path::PathBuf::from("astmora-node"));
    let needs_subcmd = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|n| {
            n.eq_ignore_ascii_case("moralink-console")
                || n.eq_ignore_ascii_case("moralink-node")
                || n.eq_ignore_ascii_case("astmora-node")
                || n.eq_ignore_ascii_case("moralink")
        });
    let mut cmd = std::process::Command::new(&exe);
    if needs_subcmd {
        cmd.arg("viewer");
    }
    let sub_addr = std::net::SocketAddr::new(ip, port).to_string();
    cmd.arg(&sub_addr)
        .arg("--fps")
        .arg("60")
        .arg("--bitrate")
        .arg("20000000")
        .arg("--audio-mode")
        .arg("viewer")
        .arg("--window-title")
        .arg(format!("{label} · {ip}"));
    #[cfg(target_os = "windows")]
    cmd.arg("--sw");
    #[cfg(not(target_os = "windows"))]
    cmd.arg("--gpu-decode");

    let mut child = cmd.spawn().context("启动独立应用小窗进程")?;
    let _ = std::thread::Builder::new()
        .name("split-viewer-reap".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

struct ViewerSharedState {
    dims: (u16, u16),
    cursor: CursorShape,
    displays: Vec<control::DisplayInfo>,
    active_display: Option<String>,
    audio_mode: control::AudioMode,
    is_android: bool,
    ime_commits: VecDeque<String>,
}

fn send_ctrl_v(sender: &InputSender) {
    use wire::input::InputEvent;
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

struct ViewerClipboard {
    #[cfg(target_os = "linux")]
    watcher: Option<capture::ClipboardWatcher>,
    #[cfg(windows)]
    watcher: Option<winmedia::ClipboardWatcher>,
}

impl ViewerClipboard {
    fn new(headless: bool) -> Self {
        if headless {
            return Self {
                #[cfg(any(target_os = "linux", windows))]
                watcher: None,
            };
        }
        Self {
            #[cfg(target_os = "linux")]
            watcher: Some(capture::ClipboardWatcher::start()),
            #[cfg(windows)]
            watcher: Some(winmedia::ClipboardWatcher::start()),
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

fn to_winit_cursor(shape: CursorShape) -> Option<winit::window::CursorIcon> {
    use winit::window::CursorIcon;

    Some(match shape {
        CursorShape::Default => CursorIcon::Default,
        CursorShape::Hidden => return None,
        CursorShape::ContextMenu => CursorIcon::ContextMenu,
        CursorShape::Help => CursorIcon::Help,
        CursorShape::Pointer => CursorIcon::Pointer,
        CursorShape::Progress => CursorIcon::Progress,
        CursorShape::Wait => CursorIcon::Wait,
        CursorShape::Cell => CursorIcon::Cell,
        CursorShape::Crosshair => CursorIcon::Crosshair,
        CursorShape::Text => CursorIcon::Text,
        CursorShape::Move => CursorIcon::Move,
        CursorShape::NotAllowed => CursorIcon::NotAllowed,
        CursorShape::Grab => CursorIcon::Grab,
        CursorShape::Grabbing => CursorIcon::Grabbing,
        CursorShape::EwResize => CursorIcon::EwResize,
        CursorShape::NsResize => CursorIcon::NsResize,
        CursorShape::NeswResize => CursorIcon::NeswResize,
        CursorShape::NwseResize => CursorIcon::NwseResize,
    })
}

fn align_remote_resolution(width: u32, height: u32) -> Option<(u16, u16)> {
    if width < 320 || height < 240 {
        return None;
    }
    let w = (width.clamp(640, 3840) & !1) as u16;
    let h = (height.clamp(480, 2160) & !1) as u16;
    Some((w, h))
}

fn window_scale_percent(scale_factor: f64) -> Option<u16> {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return None;
    }
    let pct = ((scale_factor * 100.0).round() as u32).clamp(100, 350);
    Some(pct as u16)
}

fn merge_deadline(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ShutdownAction {
    Wait(Option<Instant>),
    Redraw(Instant),
    Exit,
}

struct PresentationShutdown {
    deadline: Option<Instant>,
    drain_deadline: Option<Instant>,
}

impl PresentationShutdown {
    fn poll(
        &mut self,
        now: Instant,
        running: &AtomicBool,
        receive_done: bool,
        pending_frames: u64,
    ) -> Result<ShutdownAction> {
        if self.deadline.is_some_and(|d| now >= d) {
            running.store(false, Ordering::Relaxed);
        }
        if running.load(Ordering::Relaxed) {
            return Ok(ShutdownAction::Wait(self.deadline));
        }
        // A stop request can race an in-flight decode. Only completion plus an
        // empty mailbox guarantees that no unpresented final frame remains.
        if receive_done && pending_frames == 0 {
            return Ok(ShutdownAction::Exit);
        }
        let deadline = *self
            .drain_deadline
            .get_or_insert(now + Duration::from_secs(2));
        anyhow::ensure!(
            now < deadline,
            "viewer shutdown timed out before receive completion and presentation drain"
        );
        Ok(if pending_frames > 0 {
            ShutdownAction::Redraw(deadline)
        } else {
            ShutdownAction::Wait(Some(deadline))
        })
    }
}

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

/// Windows 默认系统时钟粒度为 15.6 ms，会导致串流唤醒与解码调度抖动；
/// 在观看会话期间申请 1 ms 定时器精度并在退出时通过 RAII 保证配对释放。
struct WindowsTimerPeriodGuard {
    #[cfg(windows)]
    active: bool,
}

impl WindowsTimerPeriodGuard {
    fn acquire() -> Self {
        #[cfg(windows)]
        {
            #[link(name = "winmm")]
            extern "system" {
                fn timeBeginPeriod(u_period: u32) -> u32;
            }
            let ok = unsafe { timeBeginPeriod(1) == 0 };
            Self { active: ok }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }
}

impl Drop for WindowsTimerPeriodGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.active {
            #[link(name = "winmm")]
            extern "system" {
                fn timeEndPeriod(u_period: u32) -> u32;
            }
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

fn install_signal_handlers() {
    SIGNAL_STOP.store(false, Ordering::Relaxed);
    #[cfg(unix)]
    {
        extern "C" {
            fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
        }
        extern "C" fn on_signal(_sig: i32) {
            SIGNAL_STOP.store(true, Ordering::Relaxed);
        }
        const SIGINT: i32 = 2;
        const SIGTERM: i32 = 15;
        unsafe {
            let _ = signal(SIGINT, on_signal);
            let _ = signal(SIGTERM, on_signal);
        }
    }
}

#[derive(Clone, Debug)]
pub struct ViewerOpts {
    pub fps: u32,
    pub bitrate: u32,
    pub parity: u8,
    pub va_device: Option<String>,
    pub display: Option<String>,
    pub auto_resolution: bool,
    pub scale_policy: control::ScalePolicy,
    pub virtual_display_mode: control::VirtualDisplayMode,
    pub virtual_displays: Option<u8>,
    pub audio_mode: control::AudioMode,
    pub window_title: Option<String>,
    pub no_clipboard: bool,
    /// Allow the explicit CPU-NV12 upload path used by the current presenter.
    pub sw: bool,
    /// Linux VAAPI DMA-BUF/EGL path, with no CPU download/upload fallback.
    pub gpu_decode: bool,
    pub fullscreen: bool,
    pub headless: bool,
    pub duration_sec: u64,
    pub json: String,
    pub warmup_frames: usize,
}

impl Default for ViewerOpts {
    fn default() -> Self {
        Self {
            fps: 60,
            bitrate: 32_000_000,
            parity: 8,
            va_device: None,
            display: None,
            auto_resolution: false,
            scale_policy: control::ScalePolicy::Auto,
            virtual_display_mode: control::VirtualDisplayMode::default(),
            virtual_displays: None,
            audio_mode: control::AudioMode::default(),
            window_title: None,
            no_clipboard: false,
            sw: false,
            gpu_decode: false,
            fullscreen: false,
            headless: false,
            duration_sec: 0,
            json: "viewer-metrics.json".into(),
            warmup_frames: 300,
        }
    }
}

pub fn run_viewer(addr_str: &str, opts: ViewerOpts) -> Result<()> {
    install_signal_handlers();
    let _win_timer = WindowsTimerPeriodGuard::acquire();
    let mut args = opts;
    anyhow::ensure!((1..=240).contains(&args.fps), "fps must be in 1..=240");
    let addr: std::net::SocketAddr = addr_str
        .parse()
        .or_else(|_| anyhow::bail!("地址格式应为 host:port，如 192.168.31.102:5556"))
        .context("解析被控端地址")?;
    if args.headless && args.duration_sec == 0 {
        anyhow::bail!("headless 模式必须指定 --duration-sec");
    }
    anyhow::ensure!(
        !args.gpu_decode || (cfg!(target_os = "linux") && !args.sw && !args.headless),
        "--gpu-decode requires Linux windowed mode and conflicts with --sw/--headless"
    );
    if !args.headless && !args.sw && !args.gpu_decode {
        if cfg!(target_os = "windows") {
            args.sw = true;
        } else {
            anyhow::bail!(
                "窗口呈现请选择 --sw，或 Linux 实验路径 --gpu-decode（无窗口测量可使用 --headless）"
            );
        }
    }

    let clock = Clock::shared();
    // 跨机时延验收锚点：单调钟基点（now_us()==0）对应的墙钟时刻（UTC epoch ms）。
    // 与被控端同类锚点配合，才能把逐帧时戳还原成可跨机相减的绝对时刻。
    let base_wall_ms = clock.base_wall_ms();
    println!("[clock] base_wall_ms={}", base_wall_ms);
    let trace = TraceLog::new(16384);
    trace.set_clock_base_wall_ms(base_wall_ms);
    let running = Arc::new(AtomicBool::new(true));

    // 握手（免鉴权直连）
    let mut tp = UdpTransport::connect(addr, 3).context("连接被控端")?;
    let mut sealer = Sealer::plain();
    let mut opener = Opener::plain();
    let hello_vmode = args
        .virtual_display_mode
        .is_enabled()
        .then_some(args.virtual_display_mode);
    let hello_vcount = args
        .virtual_displays
        .or_else(|| args.virtual_display_mode.is_enabled().then_some(1));
    let handshake_timeout = if args.virtual_display_mode.is_enabled() {
        Duration::from_secs(26)
    } else {
        Duration::from_secs(5)
    };
    let supported_codecs = detect_supported_codecs(args.va_device.as_deref());
    let hello = control::Msg::Hello {
        v: 1,
        fps: args.fps,
        bitrate: args.bitrate,
        parity: args.parity,
        display: args.display.clone(),
        width: None,
        height: None,
        audio_mode: Some(args.audio_mode),
        virtual_display_mode: hello_vmode,
        virtual_displays: hello_vcount,
        codecs: Some(supported_codecs.clone()),
        input_only: None,
    };
    let cfg = session::client_handshake(
        &mut tp,
        &mut sealer,
        &mut opener,
        &hello,
        handshake_timeout,
    )
    .context("握手（被控端无响应）")?;
    let control::Msg::Config {
        v: _,
        w: cfg_w,
        h: cfg_h,
        fps: cfg_fps,
        bitrate: _,
        parity: cfg_parity,
        platform: cfg_platform,
        codec: cfg_codec,
    } = cfg
    else {
        anyhow::bail!("握手返回非 Config 消息");
    };
    let active_codec = cfg_codec.unwrap_or_default();
    let cfg = control::Msg::Config {
        v: 1,
        w: cfg_w,
        h: cfg_h,
        fps: cfg_fps,
        bitrate: args.bitrate,
        parity: cfg_parity,
        platform: cfg_platform.clone(),
        codec: Some(active_codec),
    };
    println!(
        "已连接 {addr}：{}x{}@{}（codec={} parity={}）",
        cfg_w,
        cfg_h,
        cfg_fps,
        active_codec.as_str(),
        cfg_parity
    );
    let _ = std::io::Write::flush(&mut std::io::stdout());
    if cfg_fps != args.fps {
        eprintln!(
            "Requested {} FPS; host is configured for {cfg_fps} FPS. Set --fps on the host as well.",
            args.fps
        );
    }

    let is_android_peer = cfg_platform
        .as_deref()
        .and_then(session::identity::normalize_platform)
        .map(|p| matches!(p, "android" | "harmonyos"))
        .unwrap_or(cfg_h > cfg_w);
    let shared = Arc::new(Mutex::new(ViewerSharedState {
        dims: (cfg_w, cfg_h),
        cursor: CursorShape::Default,
        displays: Vec::new(),
        active_display: None,
        audio_mode: args.audio_mode,
        is_android: is_android_peer,
        ime_commits: VecDeque::new(),
    }));
    let audio_enabled = Arc::new(AtomicBool::new(args.audio_mode.streams_to_viewer()));

    tp.reset_counters();
    let packets = PacketSender::new(tp.sender(), sealer);
    if args.headless {
        recv_loop(
            &args,
            cfg.clone(),
            clock.clone(),
            trace.clone(),
            running.clone(),
            opener,
            packets,
            tp,
            shared,
            None,
            None,
            audio_enabled,
        )?;
        finish(&args, &trace);
        return Ok(());
    }

    let mailbox: FrameMailbox = Arc::new(PresentationMailbox::default());
    // 单二进制内 viewer 跑在子线程：winit 需要 any_thread（X11 与 Wayland 后端都要设）
    let event_loop = {
        #[cfg(target_os = "linux")]
        use winit::platform::wayland::EventLoopBuilderExtWayland;
        #[cfg(target_os = "linux")]
        use winit::platform::x11::EventLoopBuilderExtX11;
        let mut b = winit::event_loop::EventLoop::<()>::builder();
        #[cfg(target_os = "linux")]
        EventLoopBuilderExtX11::with_any_thread(&mut b, true);
        #[cfg(target_os = "linux")]
        EventLoopBuilderExtWayland::with_any_thread(&mut b, true);
        b.build().context("创建事件循环")?
    };
    let proxy = event_loop.create_proxy();
    let receive_done = Arc::new(AtomicBool::new(false));
    let dims = (cfg_w, cfg_h);
    let input_worker = InputDispatcher::spawn(packets.clone()).context("输入发送线程")?;
    let input_tx = input_worker.sender();
    let control_tx = packets.clone();
    let th = std::thread::Builder::new()
        .name("recv".into())
        .spawn({
            let args = args.clone();
            let clock = clock.clone();
            let trace = trace.clone();
            let running = running.clone();
            let mailbox = mailbox.clone();
            let proxy = proxy.clone();
            let receive_done = receive_done.clone();
            let shared = Arc::clone(&shared);
            let audio_enabled = Arc::clone(&audio_enabled);
            move || {
                let stopped = running.clone();
                let completion_proxy = proxy.clone();
                let result = recv_loop(
                    &args,
                    cfg,
                    clock,
                    trace,
                    running,
                    opener,
                    packets,
                    tp,
                    shared,
                    Some((mailbox, proxy)),
                    Some(input_worker),
                    audio_enabled,
                );
                stopped.store(false, Ordering::Relaxed);
                receive_done.store(true, Ordering::Release);
                let _ = completion_proxy.send_event(());
                result
            }
        })
        .context("接收线程")?;

    #[cfg(target_os = "linux")]
    let niri = crate::niri::NiriFloatHandle::detect();
    #[cfg(target_os = "linux")]
    let init_niri_phone = is_android_peer && niri.is_enabled();
    #[cfg(not(target_os = "linux"))]
    let init_niri_phone = false;

    let mut app = App {
        window: None,
        presenter: None,
        dims,
        mailbox,
        trace: trace.clone(),
        clock: clock.clone(),
        warmup: args.warmup_frames,
        running: running.clone(),
        receive_done,
        host: addr,
        input_tx,
        control_tx,
        shared,
        audio_enabled,
        window_title: args.window_title.clone(),
        keys_down: HashSet::new(),
        buttons_down: HashSet::new(),
        pointer_in_video: false,
        last_cursor_pos: None,
        mouse: MouseCapture::default(),
        keyboard_capture: crate::keyboard_capture::KeyboardFocusCapture::new(false),
        keyboard_grab: None,
        initial_focus_captured: false,
        swallow_activate_button: None,
        fullscreen: args.fullscreen && !is_android_peer,
        user_toggled_fullscreen: false,
        is_android_host: is_android_peer,
        ime_allowed_applied: false,
        ime_guard: ViewerImeGuard::default(),
        #[cfg(target_os = "linux")]
        top_bar_height_px: if init_niri_phone {
            crate::niri::TOP_BAR_LOGICAL_PX
        } else {
            0
        },
        #[cfg(not(target_os = "linux"))]
        top_bar_height_px: 0,
        top_hovered: None,
        top_pressed: None,
        dock_height_px: 44,
        dock_hovered: None,
        dock_pressed: None,
        stream_bar_expanded: false,
        stream_bar_hovered: None,
        stream_bar_pressed: None,
        hud_toast: None,
        hud_toast_btn: None,
        phone_screen_off: false,
        always_on_top: init_niri_phone,
        show_perf_hud: !is_android_peer,
        dock_dirty: false,
        fit_mode: presenter_wgpu::VideoFitMode::Contain,
        target_fps: args.fps.clamp(15, 240),
        target_bitrate: args.bitrate.clamp(500_000, 100_000_000),
        #[cfg(target_os = "linux")]
        niri,
        #[cfg(target_os = "linux")]
        niri_target_logical: None,
        split_in_flight: Arc::new(AtomicBool::new(false)),
        phone_apps_data: Arc::new(Mutex::new(PhoneAppsData::default())),
        phone_panel_mode: None,
        phone_panel_query: String::new(),
        phone_panel_show_system: false,
        phone_panel_scroll: 0,
        phone_panel_hovered: None,
        phone_panel_pressed: None,
        proxy: Some(proxy),
        file_transfer: Arc::new(Mutex::new(FileTransferUiState::default())),
        gpu_decode: args.gpu_decode,
        auto_resolution: args.auto_resolution && !is_android_peer,
        scale_policy: args.scale_policy,
        pending_auto_res: None,
        pending_phone_snap: None,
        last_requested_res: None,
        last_ime_cursor: None,
        cursor_applied: None,
        display_error: None,
        shutdown: PresentationShutdown {
            deadline: (args.duration_sec != 0)
                .then(|| Instant::now() + Duration::from_secs(args.duration_sec)),
            drain_deadline: None,
        },
        last_hud: Instant::now() - Duration::from_secs(1),
        showed_window: false,
    };
    let event_result = event_loop
        .run_app(&mut app)
        .map_err(|e| anyhow::anyhow!("事件循环: {e}"));
    running.store(false, Ordering::Relaxed);
    let recv_result = th.join().map_err(|_| anyhow::anyhow!("接收线程异常退出"));
    event_result?;
    if let Some(err) = app.display_error.take() {
        return Err(err);
    }
    // 会话收尾失败（例如输入复位未确认）也要保留指标 JSON：
    // 验收证据不能因为收尾错误而整份丢失。
    let session_result = recv_result?;
    trace.set_presentation(app.mailbox.counters());
    finish(&args, &trace);
    session_result?;
    Ok(())
}

/// 接收/解码主循环；mailbox=None 时为 headless（呈现以打点替代）。
#[allow(clippy::too_many_arguments)]
fn recv_loop(
    args: &ViewerOpts,
    cfg: control::Msg,
    clock: Arc<Clock>,
    trace: TraceLog,
    running: Arc<AtomicBool>,
    mut opener: Opener,
    packets: PacketSender,
    mut tp: UdpTransport,
    shared: Arc<Mutex<ViewerSharedState>>,
    mailbox: Option<(FrameMailbox, winit::event_loop::EventLoopProxy<()>)>,
    input_worker: Option<InputDispatcher>,
    audio_enabled: Arc<AtomicBool>,
) -> Result<()> {
    let input_sender = input_worker.as_ref().map(InputDispatcher::sender);
    let result = recv_video(
        args,
        cfg,
        clock,
        trace.clone(),
        running,
        &mut opener,
        &packets,
        &mut tp,
        shared,
        mailbox,
        input_sender.as_ref(),
        audio_enabled,
    );
    let input_result = input_worker.map_or(Ok(()), |worker| {
        worker.shutdown_receiving(&mut tp, &mut opener)
    });
    // This also runs on decoder/receive errors: release first, then Close.
    let _ = packets.send(
        Kind::Control,
        &control::encode(&control::Msg::Close {
            reason: "viewer exit".into(),
        }),
    );
    let (network_media, assembly) = result?;
    trace.set_network(
        session::input_dispatch::InputTransportCounters {
            transport: tp.counters(),
            input_dispatch: input_sender
                .map(|sender| sender.counters())
                .unwrap_or_default(),
        },
        network_media,
        Some(assembly),
    )?;
    input_result.context("输入发送线程退出")?;
    Ok(())
}

/// Network duplication is normal for UDP. An already-opened AES ACK/video
/// packet is ignored without terminating the viewer or resetting its opener.
fn open_stream_packet(
    opener: &mut Opener,
    packet: &[u8],
) -> std::result::Result<Option<(Kind, Vec<u8>)>, wire::WireError> {
    match opener.open(packet) {
        Ok(message) => Ok(Some(message)),
        Err(wire::WireError::Replay(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

enum DecodeItem {
    Reconfigure {
        w: u16,
        h: u16,
        fps: u32,
        codec: control::VideoCodec,
    },
    Frame(wire::video::AssembledAu),
}

#[derive(Default)]
struct DecodeQueueState {
    items: VecDeque<DecodeItem>,
    closed: bool,
}

/// Bounded lock+condvar handoff from UDP `recv` thread to dedicated `decode` thread.
/// Never blocks `recv` on slow VAAPI/MFT decode or VRAM readback, keeping UDP drain,
/// reliable Input ACKs, Audio playback, and NACK/Feedback sub-millisecond even at 4K60.
struct DecodeQueue {
    state: Mutex<DecodeQueueState>,
    ready: Condvar,
    needs_idr: AtomicBool,
    fatal: AtomicBool,
    decoded_frames: AtomicU64,
    decoder_call_us: AtomicU64,
}

impl DecodeQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(DecodeQueueState::default()),
            ready: Condvar::new(),
            needs_idr: AtomicBool::new(false),
            fatal: AtomicBool::new(false),
            decoded_frames: AtomicU64::new(0),
            decoder_call_us: AtomicU64::new(0),
        }
    }

    fn push_reconfigure(&self, w: u16, h: u16, fps: u32, codec: control::VideoCodec) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.items.clear();
        g.items.push_back(DecodeItem::Reconfigure { w, h, fps, codec });
        self.needs_idr.store(false, Ordering::Release);
        self.ready.notify_one();
    }

    /// Returns `false` when the queue is full for a non-IDR frame (caller requests IDR).
    fn push_frame(&self, au: wire::video::AssembledAu, max_queue: usize) -> bool {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if au.idr {
            // If decoder is already lagging behind real time, drop older stale frames ahead
            // of this fresh IDR while preserving any pending Reconfigure command.
            if g.items.len() >= 2 {
                g.items
                    .retain(|item| matches!(item, DecodeItem::Reconfigure { .. }));
            }
            g.items.push_back(DecodeItem::Frame(au));
            self.needs_idr.store(false, Ordering::Release);
            self.ready.notify_one();
            return true;
        }
        if g.items.len() >= max_queue {
            self.needs_idr.store(true, Ordering::Release);
            return false;
        }
        g.items.push_back(DecodeItem::Frame(au));
        self.ready.notify_one();
        true
    }

    fn pop(&self, running: &AtomicBool) -> Option<DecodeItem> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if g.closed && (g.items.is_empty() || !running.load(Ordering::Relaxed)) {
                return None;
            }
            if let Some(item) = g.items.pop_front() {
                return Some(item);
            }
            g = self.ready.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn close(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        self.ready.notify_all();
    }
}

#[allow(clippy::too_many_arguments)]
fn recv_video(
    args: &ViewerOpts,
    cfg: control::Msg,
    clock: Arc<Clock>,
    trace: TraceLog,
    running: Arc<AtomicBool>,
    opener: &mut Opener,
    packets: &PacketSender,
    tp: &mut UdpTransport,
    shared: Arc<Mutex<ViewerSharedState>>,
    mailbox: Option<(FrameMailbox, winit::event_loop::EventLoopProxy<()>)>,
    input_sender: Option<&InputSender>,
    audio_enabled: Arc<AtomicBool>,
) -> Result<(metrics::MediaCounters, wire::video::AssemblyCounters)> {
    let mut asm = Assembler::with_reorder_window(4);
    let mut nack_tracker = session::NackTracker::default();
    let supported_codecs = detect_supported_codecs(args.va_device.as_deref());
    let control::Msg::Config {
        v: _,
        w: cfg_w,
        h: cfg_h,
        fps: cfg_fps,
        codec: cfg_codec,
        ..
    } = cfg
    else {
        anyhow::bail!("会话配置缺失");
    };
    let mut current_codec = cfg_codec.unwrap_or_default();
    let decode_queue = Arc::new(DecodeQueue::new());
    let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<()>>(1);
    let decode_thread = {
        let queue = Arc::clone(&decode_queue);
        let running = Arc::clone(&running);
        let clock = Arc::clone(&clock);
        let trace = trace.clone();
        let va_device = args.va_device.clone();
        let gpu_decode = args.gpu_decode;
        let mailbox = mailbox.clone();
        std::thread::Builder::new()
            .name("decode".into())
            .spawn(move || -> Result<()> {
                let mut cur_w = cfg_w;
                let mut cur_h = cfg_h;
                let mut cur_fps = cfg_fps;
                let mut cur_codec = current_codec;
                let mut dec = match open_decoder(
                    va_device.as_deref(),
                    cur_w,
                    cur_h,
                    cur_fps,
                    cur_codec,
                    gpu_decode,
                ) {
                    Ok(d) => {
                        let _ = init_tx.send(Ok(()));
                        d
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return Ok(());
                    }
                };
                let mut local_awaiting_idr = false;
                let mut consecutive_idr_errors = 0u32;
                while let Some(item) = queue.pop(&running) {
                    match item {
                        DecodeItem::Reconfigure { w, h, fps, codec } => {
                            dec = match open_decoder(
                                va_device.as_deref(),
                                w,
                                h,
                                fps,
                                codec,
                                gpu_decode,
                            )
                            .context("重建解码器")
                            {
                                Ok(d) => d,
                                Err(err) => {
                                    queue.fatal.store(true, Ordering::Release);
                                    return Err(err);
                                }
                            };
                            cur_w = w;
                            cur_h = h;
                            cur_fps = fps;
                            cur_codec = codec;
                            local_awaiting_idr = false;
                            consecutive_idr_errors = 0;
                        }
                        DecodeItem::Frame(au) => {
                            if local_awaiting_idr && !au.idr {
                                continue;
                            }
                            let is_idr = au.idr;
                            let meta = FrameMeta {
                                frame_id: u64::from(au.frame_id),
                                pts_us: au.pts_us,
                                idr: is_idr,
                            };
                            let decode_res: Result<()> = (|| {
                                let decoder_start = Instant::now();
                                dec.push(&EncodedAu {
                                    data: au.data,
                                    meta,
                                })
                                .context("解码送包")?;
                                queue.decoder_call_us.fetch_add(
                                    decoder_start.elapsed().as_micros() as u64,
                                    Ordering::Relaxed,
                                );
                                loop {
                                    let decoder_start = Instant::now();
                                    let output = dec.take_frame().context("解码取出")?;
                                    queue.decoder_call_us.fetch_add(
                                        decoder_start.elapsed().as_micros() as u64,
                                        Ordering::Relaxed,
                                    );
                                    let Some((frame, m)) = output else {
                                        break;
                                    };
                                    queue.decoded_frames.fetch_add(1, Ordering::Relaxed);
                                    trace.mark(m.frame_id, Stage::DecodeOut, clock.now_us());
                                    match &mailbox {
                                        Some((mbox, proxy)) => {
                                            if mbox.push((frame, m)) {
                                                let _ = proxy.send_event(());
                                            }
                                        }
                                        None => trace.mark(m.frame_id, Stage::Present, clock.now_us()),
                                    }
                                }
                                Ok(())
                            })();
                            match decode_res {
                                Ok(()) => {
                                    local_awaiting_idr = false;
                                    consecutive_idr_errors = 0;
                                }
                                Err(err) => {
                                    if is_idr {
                                        consecutive_idr_errors += 1;
                                        if consecutive_idr_errors >= 3 {
                                            queue.fatal.store(true, Ordering::Release);
                                            return Err(err);
                                        }
                                        eprintln!(
                                            "[decode] 关键帧解码失败({consecutive_idr_errors}/3)，重建解码器并请求新 IDR: {err:#}"
                                        );
                                    } else {
                                        eprintln!(
                                            "[decode] 非关键帧解码失败（自动重建解码器并请求 IDR 恢复）: {err:#}"
                                        );
                                    }
                                    local_awaiting_idr = true;
                                    queue.needs_idr.store(true, Ordering::Release);
                                    dec = match open_decoder(
                                        va_device.as_deref(),
                                        cur_w,
                                        cur_h,
                                        cur_fps,
                                        cur_codec,
                                        gpu_decode,
                                    )
                                    .context("错误后重建解码器")
                                    {
                                        Ok(d) => d,
                                        Err(reopen_err) => {
                                            queue.fatal.store(true, Ordering::Release);
                                            return Err(reopen_err);
                                        }
                                    };
                                }
                            }
                        }
                    }
                }
                Ok(())
            })
            .context("解码线程")?
    };
    init_rx
        .recv()
        .map_err(|_| anyhow::anyhow!("解码线程启动失败"))??;

    let max_decode_queue = if args.headless { 32 } else { 8 };
    let viewer_clipboard = ViewerClipboard::new(args.headless || args.no_clipboard);
    let mut clip_sync = ClipboardSync::new();
    let mut current_dims = (cfg_w, cfg_h);
    let mut network_media = metrics::MediaCounters::default();
    let mut feedback = session::feedback::ReceiverFeedback::default();
    let mut feedback_body = Vec::with_capacity(wire::feedback::REPORT_LEN);
    let mut rbuf = vec![0u8; 2048];
    let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut refresh_last = Instant::now() - Duration::from_secs(1);
    let mut last_clip_poll = Instant::now() - Duration::from_millis(50);
    let deadline =
        (args.duration_sec != 0).then(|| Instant::now() + Duration::from_secs(args.duration_sec));

    let mut last_heartbeat = Instant::now();
    let mut last_video = Instant::now();
    let mut starved = false;
    let mut pending_ime_paste: Option<(u32, Instant)> = None;
    let audio_out = crate::audio_out::AudioOut::start(audio_enabled);
    let maybe_send_refresh =
        |refresh_last: &mut Instant, network_media: &mut metrics::MediaCounters| {
            if refresh_last.elapsed() >= Duration::from_millis(250) {
                *refresh_last = Instant::now();
                network_media.refresh_send_attempts += 1;
                if packets
                    .send(
                        Kind::Control,
                        &control::encode(&control::Msg::Refresh { v: 1 }),
                    )
                    .is_ok()
                {
                    network_media.refresh_send_api_ok += 1;
                }
            }
        };

    let loop_res: Result<()> = (|| {
        while running.load(Ordering::Relaxed)
            && !SIGNAL_STOP.load(Ordering::Relaxed)
            && !decode_queue.fatal.load(Ordering::Acquire)
            && deadline.map_or(true, |d| Instant::now() < d)
        {
            if pending_ime_paste
                .is_some_and(|(_, since)| since.elapsed() >= Duration::from_millis(600))
            {
                pending_ime_paste = None;
            }
            if pending_ime_paste.is_none() {
                let next_ime = shared.lock().unwrap().ime_commits.pop_front();
                if let Some(text) = next_ime {
                    if clip_sync.offer_local(&text) {
                        let msgs = clip_sync.poll_send(Instant::now());
                        if let Some(control::Msg::ClipboardChunk { id, .. }) = msgs.first() {
                            pending_ime_paste = Some((*id, Instant::now()));
                        }
                        for msg in msgs {
                            let _ = packets.send(Kind::Control, &control::encode(&msg));
                        }
                    } else if let Some(sender) = input_sender {
                        send_ctrl_v(sender);
                    }
                }
            }
            if last_clip_poll.elapsed() >= Duration::from_millis(50) {
                last_clip_poll = Instant::now();
                if let Some(text) = viewer_clipboard.poll_local() {
                    clip_sync.offer_local(&text);
                }
                for msg in clip_sync.poll_send(Instant::now()) {
                    let _ = packets.send(Kind::Control, &control::encode(&msg));
                }
            }
            if decode_queue.needs_idr.load(Ordering::Acquire) {
                maybe_send_refresh(&mut refresh_last, &mut network_media);
            }
            // 主控心跳：host 侧 5s 无入包会判会话死亡
            if last_heartbeat.elapsed() >= Duration::from_secs(2) {
                last_heartbeat = Instant::now();
                let _ = packets.send(
                    Kind::Control,
                    &control::encode(&control::Msg::Ping { v: 1 }),
                );
            }
            // 断流自愈：host 侧会话已死（如 ICMP 误杀后）时 5s 无视频 → 重发 Hello 抢占重建
            if last_video.elapsed() >= Duration::from_secs(5) {
                if !starved {
                    eprintln!("视频中断 >5s，重发 Hello 重建会话");
                    starved = true;
                }
                let (active_disp, audio_mode) = {
                    let s = shared.lock().unwrap();
                    (s.active_display.clone(), s.audio_mode)
                };
                let _ = packets.send(
                    Kind::Control,
                    &control::encode(&control::Msg::Hello {
                        v: 1,
                        fps: args.fps,
                        bitrate: args.bitrate,
                        parity: args.parity,
                        display: active_disp.or_else(|| args.display.clone()),
                        width: None,
                        height: None,
                        audio_mode: Some(audio_mode),
                        virtual_display_mode: args
                            .virtual_display_mode
                            .is_enabled()
                            .then_some(args.virtual_display_mode),
                        virtual_displays: args
                            .virtual_displays
                            .or_else(|| args.virtual_display_mode.is_enabled().then_some(1)),
                        codecs: Some(supported_codecs.clone()),
                        input_only: None,
                    }),
                );
                if let Some(sender) = input_sender {
                    let _ = sender.send(wire::input::InputEvent::Reset);
                }
                last_video = Instant::now();
            }
            let n = match tp.recv_packet_from(&mut rbuf) {
                Ok((n, from)) if Some(from) == tp.peer() => n,
                Ok(_) => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e).context("接收"),
            };
            let Some((kind, body)) = open_stream_packet(opener, &rbuf[..n]).context("解包")? else {
                continue;
            };
            match kind {
                Kind::Input => {
                    if let (Some(sender), Some(wire::input::ReliableInput::Ack { through })) =
                        (input_sender, wire::input::ReliableInput::decode(&body))
                    {
                        let _ = sender.acknowledge(through);
                    }
                    continue;
                }
                Kind::Control => {
                    match control::decode(&body) {
                        Some(control::Msg::Config {
                            w, h, fps, codec, ..
                        }) => {
                            let next_codec = codec.unwrap_or(current_codec);
                            if (w, h) != current_dims || next_codec != current_codec {
                                decode_queue.push_reconfigure(w, h, fps, next_codec);
                                asm = Assembler::with_reorder_window(4);
                                nack_tracker.clear();
                                seen.clear();
                                current_dims = (w, h);
                                current_codec = next_codec;
                                shared.lock().unwrap().dims = (w, h);
                                if let Some((_, proxy)) = &mailbox {
                                    let _ = proxy.send_event(());
                                }
                            }
                        }
                        Some(control::Msg::Displays {
                            displays, active, ..
                        }) => {
                            {
                                let has_android = active.eq_ignore_ascii_case("Android")
                                    || displays
                                        .iter()
                                        .any(|d| d.name.eq_ignore_ascii_case("Android"));
                                let mut s = shared.lock().unwrap();
                                if has_android {
                                    s.is_android = true;
                                }
                                s.displays = displays;
                                s.active_display = if active.is_empty() {
                                    None
                                } else {
                                    Some(active)
                                };
                            }
                            if let Some((_, proxy)) = &mailbox {
                                let _ = proxy.send_event(());
                            }
                        }
                        Some(control::Msg::Cursor { shape, .. }) => {
                            shared.lock().unwrap().cursor = shape;
                            if let Some((_, proxy)) = &mailbox {
                                let _ = proxy.send_event(());
                            }
                        }
                        Some(control::Msg::ClipboardAck { id, .. }) => {
                            clip_sync.on_ack(id);
                            if pending_ime_paste.is_some_and(|(pid, _)| pid == id) {
                                pending_ime_paste = None;
                                if let Some(sender) = input_sender {
                                    send_ctrl_v(sender);
                                }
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
                                viewer_clipboard.set_remote(full);
                            }
                        }
                        Some(control::Msg::Close { reason }) => {
                            eprintln!("远端结束会话：{reason}");
                            running.store(false, Ordering::Relaxed);
                            break;
                        }
                        _ => {}
                    }
                    continue;
                }
                Kind::Feedback => {
                    if let Some(wire::feedback::Message::Probe(probe)) =
                        wire::feedback::Message::decode(&body)
                    {
                        let c = asm.counters();
                        let cumulative = wire::feedback::Sample {
                            video_packets: network_media.video_received_packets,
                            video_bytes: network_media.video_received_bytes,
                            assembled_aus: c.assembled_aus,
                            abandoned_aus: c.abandoned_aus,
                            unseen_aus: c.unseen_aus,
                            fec_recovered_aus: c.fec_recovered_aus,
                            skipped_waiting_idr_aus: network_media.skipped_waiting_idr_aus,
                            decoded_frames: decode_queue.decoded_frames.load(Ordering::Relaxed),
                            decoder_call_us: decode_queue.decoder_call_us.load(Ordering::Relaxed),
                        };
                        if let Some(report) = feedback.observe(probe, clock.now_us(), cumulative) {
                            wire::feedback::Message::Report(report).encode(&mut feedback_body);
                            network_media.feedback_report_attempts += 1;
                            if packets.send(Kind::Feedback, &feedback_body).is_ok() {
                                network_media.feedback_send_api_ok += 1;
                            }
                        }
                    } else {
                        network_media.feedback_malformed += 1;
                    }
                    continue;
                }
                Kind::Audio => {
                    // 声音不刷新画面心跳。收包线程只投递，播放在自己的线程里。
                    audio_out.push(body);
                    continue;
                }
                Kind::Video if body.len() >= wire::video::VIDEO_HEADER_LEN => {
                    network_media.video_received_packets += 1;
                    network_media.video_received_bytes += n as u64;
                    last_video = Instant::now();
                    starved = false;
                }
                _ => continue,
            }
            let frame_id = u32::from_le_bytes(body[0..4].try_into().unwrap());
            if seen.insert(frame_id) {
                trace.mark(u64::from(frame_id), Stage::Recv, clock.now_us());
                if seen.len() > 4096 {
                    seen.clear();
                    seen.insert(frame_id);
                }
            }
            // A complete P AU is still undecodable after an earlier reference loss.
            let rewinds = asm.counters().session_rewinds;
            let first_au = asm.push(&body).context("重组")?;
            if asm.counters().session_rewinds != rewinds {
                eprintln!("帧号回绕，按新会话重新组帧");
                nack_tracker.clear();
            }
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
                // 丢包不可恢复 → 请求 IDR（250ms 节流，避免窄链路反复触发关键帧雪崩）
                if asm.needs_idr() || decode_queue.needs_idr.load(Ordering::Acquire) {
                    maybe_send_refresh(&mut refresh_last, &mut network_media);
                }
                continue;
            }
            for au in ready_aus {
                let awaiting_idr = asm.needs_idr() || decode_queue.needs_idr.load(Ordering::Acquire);
                if awaiting_idr && !au.idr {
                    network_media.skipped_waiting_idr_aus += 1;
                    maybe_send_refresh(&mut refresh_last, &mut network_media);
                    continue;
                }
                if au.recovered {
                    trace.mark_fec_recovered(u64::from(au.frame_id));
                }
                trace.mark(u64::from(au.frame_id), Stage::Assemble, clock.now_us());
                trace.mark_meta(u64::from(au.frame_id), au.pts_us, au.idr);
                if !decode_queue.push_frame(au, max_decode_queue) {
                    network_media.skipped_waiting_idr_aus += 1;
                    maybe_send_refresh(&mut refresh_last, &mut network_media);
                }
            }
        }
        Ok(())
    })();

    decode_queue.close();
    let decode_res = decode_thread
        .join()
        .map_err(|_| anyhow::anyhow!("解码线程异常退出"))?;
    loop_res?;
    decode_res?;
    Ok((network_media, asm.counters()))
}

fn detect_supported_codecs(va_device: Option<&str>) -> Vec<control::VideoCodec> {
    if std::env::var("MORADESK_FORCE_H264")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
    {
        return vec![control::VideoCodec::H264];
    }
    #[cfg(target_os = "linux")]
    {
        if vaapi::probe_hevc_decode(va_device) {
            return vec![control::VideoCodec::Hevc, control::VideoCodec::H264];
        }
        vec![control::VideoCodec::H264]
    }
    #[cfg(target_os = "windows")]
    {
        let _ = va_device;
        if winmedia::has_hw_hevc_decoder() {
            return vec![control::VideoCodec::Hevc, control::VideoCodec::H264];
        }
        vec![control::VideoCodec::H264]
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = va_device;
        vec![control::VideoCodec::H264]
    }
}

#[cfg(target_os = "linux")]
fn open_decoder(
    va_device: Option<&str>,
    w: u16,
    h: u16,
    _fps: u32,
    codec: control::VideoCodec,
    gpu: bool,
) -> Result<Decoder> {
    let va_codec = match codec {
        control::VideoCodec::H264 => vaapi::Codec::H264,
        control::VideoCodec::Hevc => vaapi::Codec::Hevc,
    };
    let devices: Vec<Option<String>> = match va_device {
        Some(d) => vec![Some(d.to_string())],
        None => vaapi::probe_devices(),
    };
    for d in &devices {
        let decoder = if gpu {
            Decoder::with_dmabuf_codec(va_codec, w, h, d.as_deref())
        } else {
            Decoder::with_device_codec(DecodeBackend::VAAPI, va_codec, w, h, d.as_deref())
        };
        if let Ok(v) = decoder {
            eprintln!(
                "VAAPI 硬解设备已选定：{}，codec={}，输出 {}",
                d.as_deref().unwrap_or("驱动默认"),
                codec.as_str(),
                if gpu { "DMA-BUF" } else { "CPU NV12" },
            );
            return Ok(v);
        }
    }
    anyhow::bail!(
        "无可用 VAAPI {} 解码设备（已尝试 {:?}）",
        codec.as_str(),
        devices
    )
}

#[cfg(target_os = "windows")]
fn open_decoder(
    _device: Option<&str>,
    w: u16,
    h: u16,
    fps: u32,
    codec: control::VideoCodec,
    _gpu: bool,
) -> Result<Decoder> {
    winmedia::com_init();
    let win_codec = match codec {
        control::VideoCodec::H264 => winmedia::VideoCodec::H264,
        control::VideoCodec::Hevc => winmedia::VideoCodec::Hevc,
    };
    unsafe { Decoder::new_with_codec(win_codec, w, h, fps) }
}

fn finish(args: &ViewerOpts, trace: &TraceLog) {
    let s = trace.summary(args.warmup_frames);
    println!("=== viewer 摘要 ===");
    println!(
        "预热前：观察 {} 帧，解码 {} 帧，完成 {} 帧；预热剔除 {}/{} 帧（{}）",
        s.observed_frames,
        s.decoded_frames,
        s.presented_frames,
        s.warmup_frames_skipped,
        s.warmup_frames_requested,
        if args.headless {
            "无头完成点，不代表屏幕呈现"
        } else {
            "窗口呈现提交"
        }
    );
    if s.frames_total == 0 {
        eprintln!("无预热后样本：请延长运行时间；下面的零值不代表实际 FPS 或延迟。");
    }
    println!(
        "预热后完整帧 {}  FEC 恢复 {}  FPS {:.2}  帧间距 P50/P95/P99/Max {}/{}/{}/{} µs",
        s.frames_complete,
        s.fec_recovered,
        s.fps,
        s.present_gap_us.p50_us,
        s.present_gap_us.p95_us,
        s.present_gap_us.p99_us,
        s.present_gap_us.max_us
    );
    println!(
        "线路/组装/解码 P95: {}/{}/{} µs  端到端 P50/P95/P99: {}/{}/{} µs",
        s.wire_us.p95_us,
        s.assemble_us.p95_us,
        s.decode_us.p95_us,
        s.e2e_us.p50_us,
        s.e2e_us.p95_us,
        s.e2e_us.p99_us
    );
    if !args.json.trim().is_empty() {
        if let Err(e) = trace.export_json(args.warmup_frames, &args.json) {
            eprintln!("指标导出失败: {e}");
        } else {
            println!("指标已写入 {}", args.json);
        }
    }
}

#[cfg(target_os = "windows")]
fn apply_windows_dark_titlebar(window: &winit::window::Window) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DwmSetWindowAttribute,
    };

    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as HWND;
    let dark_val: i32 = 1;
    let caption_color: u32 = 11u32 | (14u32 << 8) | (20u32 << 16); // #0B0E14
    let text_color: u32 = 238u32 | (242u32 << 8) | (246u32 << 16); // #EEF2F6
    let border_color: u32 = 36u32 | (41u32 << 8) | (51u32 << 16); // #242933
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark_val as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        // Fallback attribute ID 19 for Windows 10 1903/1909 builds.
        let _ = DwmSetWindowAttribute(
            hwnd,
            19,
            &dark_val as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR as u32,
            &caption_color as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR as u32,
            &text_color as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR as u32,
            &border_color as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn pick_target_monitor(
    event_loop: &winit::event_loop::ActiveEventLoop,
) -> Option<winit::monitor::MonitorHandle> {
    event_loop.primary_monitor().or_else(|| {
        let all: Vec<_> = event_loop.available_monitors().collect();
        let pick_largest = |iter: Vec<winit::monitor::MonitorHandle>| {
            iter.into_iter().max_by_key(|m| {
                let s = m.size();
                u64::from(s.width) * u64::from(s.height)
            })
        };
        let real: Vec<_> = all
            .iter()
            .filter(|m| {
                !m.name()
                    .is_some_and(|n| n.starts_with("Virtual-") || n.starts_with("HEADLESS-"))
            })
            .cloned()
            .collect();
        if !real.is_empty() {
            pick_largest(real)
        } else {
            pick_largest(all)
        }
    })
}

/// 仅手机投屏需要在远端横竖屏切换时自动调整本地窗口尺寸；
/// 桌面串流窗口由用户自主最大化/全屏/拖拽，若在远端分辨率回报时反向缩放本地窗口，
/// 会与 `--auto-resolution` 形成“最大化 -> 1920x1080 -> 强行缩回 90% -> 1600x900”的死循环。
fn should_auto_resize_window_on_dims_change(
    is_android_host: bool,
    fullscreen: bool,
    dims_changed: bool,
    android_just_detected: bool,
) -> bool {
    is_android_host && !fullscreen && (dims_changed || android_just_detected)
}

fn fit_window_size_with_insets(
    monitor: winit::dpi::PhysicalSize<u32>,
    video: (u16, u16),
    top_h: u32,
    dock_h: u32,
) -> winit::dpi::PhysicalSize<u32> {
    let max_monitor_fraction: f64 = if video.1 > video.0 { 0.78 } else { 0.90 };
    const MIN_WIDTH: u32 = 320;
    const MIN_HEIGHT: u32 = 180;
    let video_w = f64::from(video.0.max(1));
    let video_h = f64::from(video.1.max(1));
    let max_w = (f64::from(monitor.width) * max_monitor_fraction)
        .floor()
        .max(f64::from(MIN_WIDTH));
    let max_h = ((f64::from(monitor.height) * max_monitor_fraction)
        - f64::from(top_h.saturating_add(dock_h)))
    .floor()
    .max(f64::from(MIN_HEIGHT));
    let scale = (max_w / video_w).min(max_h / video_h);
    winit::dpi::PhysicalSize::new(
        (video_w * scale).floor().max(f64::from(MIN_WIDTH)) as u32,
        ((video_h * scale).floor().max(f64::from(MIN_HEIGHT)) as u32)
            .saturating_add(top_h)
            .saturating_add(dock_h),
    )
}

/// 手机窗口拖拽缩放结束后按视频宽高比吸附，消除两侧/上下黑边。
/// 当误差已在 ±6 px 内时返回 `None`，避免触发重复 resize 震荡。
fn compute_phone_snap_size(
    cur: (u32, u32),
    dims: (u16, u16),
    top_h: u32,
    dock_h: u32,
    monitor: (u32, u32),
) -> Option<(u32, u32)> {
    let (vw, vh) = (f64::from(dims.0), f64::from(dims.1));
    if vw <= 1.0 || vh <= 1.0 || cur.0 < 120 || cur.1 < 120 {
        return None;
    }
    let chrome_h = top_h.saturating_add(dock_h);
    let max_w = (f64::from(monitor.0.max(640)) * 0.94).floor();
    let max_h = (f64::from(monitor.1.max(480)) * 0.92).floor();
    let max_vid_h = (max_h - f64::from(chrome_h)).max(240.0);
    let desired_vid_h = f64::from(cur.1.saturating_sub(chrome_h)).clamp(240.0, max_vid_h);
    let mut target_w = (desired_vid_h * (vw / vh)).round().clamp(240.0, max_w);
    let mut target_vid_h = (target_w * (vh / vw)).round();
    if target_vid_h > max_vid_h {
        target_vid_h = max_vid_h;
        target_w = (target_vid_h * (vw / vh)).round().clamp(240.0, max_w);
    }
    let tw = target_w.round() as u32;
    let th = (target_vid_h.round() as u32).saturating_add(chrome_h);
    if tw.abs_diff(cur.0) <= 6 && th.abs_diff(cur.1) <= 6 {
        return None;
    }
    Some((tw, th))
}

fn is_android_repeatable_key(code: winit::keyboard::KeyCode) -> bool {
    use winit::keyboard::KeyCode::*;
    matches!(
        code,
        Backspace
            | Delete
            | ArrowUp
            | ArrowDown
            | ArrowLeft
            | ArrowRight
            | PageUp
            | PageDown
            | Tab
            | Space
    )
}

fn is_modifier_key(code: winit::keyboard::KeyCode) -> bool {
    use winit::keyboard::KeyCode::*;
    matches!(
        code,
        ShiftLeft
            | ShiftRight
            | ControlLeft
            | ControlRight
            | AltLeft
            | AltRight
            | SuperLeft
            | SuperRight
            | CapsLock
            | NumLock
            | ScrollLock
    )
}

fn is_ime_commit_trigger_key(code: winit::keyboard::KeyCode) -> bool {
    use winit::keyboard::KeyCode::*;
    matches!(
        code,
        Space
            | Enter
            | NumpadEnter
            | Escape
            | Tab
            | Backspace
            | Digit0
            | Digit1
            | Digit2
            | Digit3
            | Digit4
            | Digit5
            | Digit6
            | Digit7
            | Digit8
            | Digit9
            | Numpad0
            | Numpad1
            | Numpad2
            | Numpad3
            | Numpad4
            | Numpad5
            | Numpad6
            | Numpad7
            | Numpad8
            | Numpad9
            | Minus
            | Equal
            | BracketLeft
            | BracketRight
            | Comma
            | Period
            | Semicolon
            | Quote
            | Slash
            | Backslash
            | Backquote
            | ArrowUp
            | ArrowDown
            | ArrowLeft
            | ArrowRight
            | PageUp
            | PageDown
    )
}

fn keycode_matches_ascii_char(code: winit::keyboard::KeyCode, ch: char) -> bool {
    use winit::keyboard::KeyCode::*;
    match code {
        KeyA => matches!(ch, 'a' | 'A'),
        KeyB => matches!(ch, 'b' | 'B'),
        KeyC => matches!(ch, 'c' | 'C'),
        KeyD => matches!(ch, 'd' | 'D'),
        KeyE => matches!(ch, 'e' | 'E'),
        KeyF => matches!(ch, 'f' | 'F'),
        KeyG => matches!(ch, 'g' | 'G'),
        KeyH => matches!(ch, 'h' | 'H'),
        KeyI => matches!(ch, 'i' | 'I'),
        KeyJ => matches!(ch, 'j' | 'J'),
        KeyK => matches!(ch, 'k' | 'K'),
        KeyL => matches!(ch, 'l' | 'L'),
        KeyM => matches!(ch, 'm' | 'M'),
        KeyN => matches!(ch, 'n' | 'N'),
        KeyO => matches!(ch, 'o' | 'O'),
        KeyP => matches!(ch, 'p' | 'P'),
        KeyQ => matches!(ch, 'q' | 'Q'),
        KeyR => matches!(ch, 'r' | 'R'),
        KeyS => matches!(ch, 's' | 'S'),
        KeyT => matches!(ch, 't' | 'T'),
        KeyU => matches!(ch, 'u' | 'U'),
        KeyV => matches!(ch, 'v' | 'V'),
        KeyW => matches!(ch, 'w' | 'W'),
        KeyX => matches!(ch, 'x' | 'X'),
        KeyY => matches!(ch, 'y' | 'Y'),
        KeyZ => matches!(ch, 'z' | 'Z'),
        Digit0 | Numpad0 => matches!(ch, '0' | ')'),
        Digit1 | Numpad1 => matches!(ch, '1' | '!'),
        Digit2 | Numpad2 => matches!(ch, '2' | '@'),
        Digit3 | Numpad3 => matches!(ch, '3' | '#'),
        Digit4 | Numpad4 => matches!(ch, '4' | '$'),
        Digit5 | Numpad5 => matches!(ch, '5' | '%'),
        Digit6 | Numpad6 => matches!(ch, '6' | '^'),
        Digit7 | Numpad7 => matches!(ch, '7' | '&'),
        Digit8 | Numpad8 => matches!(ch, '8' | '*'),
        Digit9 | Numpad9 => matches!(ch, '9' | '('),
        Space => ch == ' ',
        Minus | NumpadSubtract => matches!(ch, '-' | '_'),
        Equal => matches!(ch, '=' | '+'),
        NumpadAdd => ch == '+',
        NumpadMultiply => ch == '*',
        NumpadDivide => ch == '/',
        NumpadDecimal => ch == '.',
        BracketLeft => matches!(ch, '[' | '{'),
        BracketRight => matches!(ch, ']' | '}'),
        Backslash | IntlBackslash => matches!(ch, '\\' | '|'),
        Semicolon => matches!(ch, ';' | ':'),
        Quote => matches!(ch, '\'' | '"'),
        Backquote => matches!(ch, '`' | '~'),
        Comma => matches!(ch, ',' | '<'),
        Period => matches!(ch, '.' | '>'),
        Slash => matches!(ch, '/' | '?'),
        _ => false,
    }
}

fn ascii_char_to_scancode(ch: char) -> Option<(u16, bool)> {
    let pair = match ch {
        '1' => (0x0002, false),
        '!' => (0x0002, true),
        '2' => (0x0003, false),
        '@' => (0x0003, true),
        '3' => (0x0004, false),
        '#' => (0x0004, true),
        '4' => (0x0005, false),
        '$' => (0x0005, true),
        '5' => (0x0006, false),
        '%' => (0x0006, true),
        '6' => (0x0007, false),
        '^' => (0x0007, true),
        '7' => (0x0008, false),
        '&' => (0x0008, true),
        '8' => (0x0009, false),
        '*' => (0x0009, true),
        '9' => (0x000a, false),
        '(' => (0x000a, true),
        '0' => (0x000b, false),
        ')' => (0x000b, true),
        '-' => (0x000c, false),
        '_' => (0x000c, true),
        '=' => (0x000d, false),
        '+' => (0x000d, true),
        'q' => (0x0010, false),
        'Q' => (0x0010, true),
        'w' => (0x0011, false),
        'W' => (0x0011, true),
        'e' => (0x0012, false),
        'E' => (0x0012, true),
        'r' => (0x0013, false),
        'R' => (0x0013, true),
        't' => (0x0014, false),
        'T' => (0x0014, true),
        'y' => (0x0015, false),
        'Y' => (0x0015, true),
        'u' => (0x0016, false),
        'U' => (0x0016, true),
        'i' => (0x0017, false),
        'I' => (0x0017, true),
        'o' => (0x0018, false),
        'O' => (0x0018, true),
        'p' => (0x0019, false),
        'P' => (0x0019, true),
        '[' => (0x001a, false),
        '{' => (0x001a, true),
        ']' => (0x001b, false),
        '}' => (0x001b, true),
        'a' => (0x001e, false),
        'A' => (0x001e, true),
        's' => (0x001f, false),
        'S' => (0x001f, true),
        'd' => (0x0020, false),
        'D' => (0x0020, true),
        'f' => (0x0021, false),
        'F' => (0x0021, true),
        'g' => (0x0022, false),
        'G' => (0x0022, true),
        'h' => (0x0023, false),
        'H' => (0x0023, true),
        'j' => (0x0024, false),
        'J' => (0x0024, true),
        'k' => (0x0025, false),
        'K' => (0x0025, true),
        'l' => (0x0026, false),
        'L' => (0x0026, true),
        ';' => (0x0027, false),
        ':' => (0x0027, true),
        '\'' => (0x0028, false),
        '"' => (0x0028, true),
        '`' => (0x0029, false),
        '~' => (0x0029, true),
        '\\' => (0x002b, false),
        '|' => (0x002b, true),
        'z' => (0x002c, false),
        'Z' => (0x002c, true),
        'x' => (0x002d, false),
        'X' => (0x002d, true),
        'c' => (0x002e, false),
        'C' => (0x002e, true),
        'v' => (0x002f, false),
        'V' => (0x002f, true),
        'b' => (0x0030, false),
        'B' => (0x0030, true),
        'n' => (0x0031, false),
        'N' => (0x0031, true),
        'm' => (0x0032, false),
        'M' => (0x0032, true),
        ',' => (0x0033, false),
        '<' => (0x0033, true),
        '.' => (0x0034, false),
        '>' => (0x0034, true),
        '/' => (0x0035, false),
        '?' => (0x0035, true),
        ' ' => (0x0039, false),
        _ => return None,
    };
    Some(pair)
}

#[derive(Debug, PartialEq, Eq)]
enum ImeCommitAction {
    Ignore,
    PasteText(String),
    InjectAscii { scan_code: u16, shift: bool },
}

/// Coordinates `WindowEvent::Ime` and `WindowEvent::KeyboardInput` so local IME engines
/// (fcitx5 / MoraKeyboard / Microsoft Pinyin) never leak raw pinyin keystrokes during
/// preedit or double-emit committed text alongside raw key events.
#[derive(Default)]
struct ViewerImeGuard {
    preedit_active: bool,
    preedit_ended_at: Option<Instant>,
    last_commit: Option<(String, Instant)>,
    last_raw_key: Option<(winit::keyboard::KeyCode, Instant)>,
}

impl ViewerImeGuard {
    const DUPLICATE_COMMIT_WINDOW: Duration = Duration::from_millis(25);
    const RAW_BEFORE_COMMIT_WINDOW: Duration = Duration::from_millis(45);
    const POST_PREEDIT_SUPPRESS_WINDOW: Duration = Duration::from_millis(60);
    const POST_COMMIT_SUPPRESS_WINDOW: Duration = Duration::from_millis(60);
    const POST_COMMIT_ANY_KEY_WINDOW: Duration = Duration::from_millis(35);

    fn reset(&mut self) {
        self.preedit_active = false;
        self.preedit_ended_at = None;
        self.last_commit = None;
        self.last_raw_key = None;
    }

    fn on_preedit(&mut self, text: &str, now: Instant) {
        if !text.is_empty() {
            self.preedit_active = true;
            self.preedit_ended_at = None;
        } else if self.preedit_active {
            self.preedit_active = false;
            self.preedit_ended_at = Some(now);
        }
    }

    fn on_commit(
        &mut self,
        is_android_host: bool,
        text: String,
        now: Instant,
    ) -> ImeCommitAction {
        if self.preedit_active {
            self.preedit_active = false;
            self.preedit_ended_at = Some(now);
        }
        if !is_android_host || text.is_empty() || text.chars().all(char::is_control) {
            return ImeCommitAction::Ignore;
        }
        if self.last_commit.as_ref().is_some_and(|(prev, at)| {
            prev == &text && now.saturating_duration_since(*at) < Self::DUPLICATE_COMMIT_WINDOW
        }) {
            return ImeCommitAction::Ignore;
        }
        if text.len() == 1 && text.is_ascii() {
            let ch = text.chars().next().unwrap();
            if self.last_raw_key.is_some_and(|(kc, at)| {
                now.saturating_duration_since(at) < Self::RAW_BEFORE_COMMIT_WINDOW
                    && keycode_matches_ascii_char(kc, ch)
            }) {
                self.last_commit = Some((text, now));
                return ImeCommitAction::Ignore;
            }
            self.last_commit = Some((text.clone(), now));
            if let Some((scan_code, shift)) = ascii_char_to_scancode(ch) {
                return ImeCommitAction::InjectAscii { scan_code, shift };
            }
            return ImeCommitAction::PasteText(text);
        }
        self.last_commit = Some((text.clone(), now));
        ImeCommitAction::PasteText(text)
    }

    fn should_suppress_key_press(
        &mut self,
        is_android_host: bool,
        code: winit::keyboard::KeyCode,
        logical_key: &winit::keyboard::Key,
        is_synthetic: bool,
        has_shortcut_mod: bool,
        now: Instant,
    ) -> bool {
        if is_synthetic {
            return true;
        }
        if matches!(
            logical_key,
            winit::keyboard::Key::Named(winit::keyboard::NamedKey::Process)
        ) {
            return true;
        }
        if is_modifier_key(code) || has_shortcut_mod {
            return false;
        }
        if is_android_host {
            if self.preedit_active {
                return true;
            }
            if self.preedit_ended_at.is_some_and(|at| {
                now.saturating_duration_since(at) < Self::POST_PREEDIT_SUPPRESS_WINDOW
            }) && is_ime_commit_trigger_key(code)
            {
                return true;
            }
            if let Some((ref committed, at)) = self.last_commit {
                let elapsed = now.saturating_duration_since(at);
                if elapsed < Self::POST_COMMIT_SUPPRESS_WINDOW {
                    if committed.len() == 1 && committed.is_ascii() {
                        if let Some(ch) = committed.chars().next() {
                            if keycode_matches_ascii_char(code, ch) {
                                return true;
                            }
                        }
                    } else if elapsed < Self::POST_COMMIT_ANY_KEY_WINDOW
                        || is_ime_commit_trigger_key(code)
                    {
                        return true;
                    }
                }
            }
        }
        self.last_raw_key = Some((code, now));
        false
    }
}

struct App {
    window: Option<Arc<winit::window::Window>>,
    presenter: Option<presenter_wgpu::WgpuPresenter>,
    dims: (u16, u16),
    mailbox: FrameMailbox,
    trace: TraceLog,
    clock: Arc<Clock>,
    warmup: usize,
    running: Arc<AtomicBool>,
    receive_done: Arc<AtomicBool>,
    host: std::net::SocketAddr,
    input_tx: InputSender,
    control_tx: PacketSender,
    shared: Arc<Mutex<ViewerSharedState>>,
    audio_enabled: Arc<AtomicBool>,
    window_title: Option<String>,
    keys_down: HashSet<u16>,
    buttons_down: HashSet<wire::input::MouseButton>,
    pointer_in_video: bool,
    last_cursor_pos: Option<winit::dpi::PhysicalPosition<f64>>,
    mouse: MouseCapture,
    keyboard_capture: crate::keyboard_capture::KeyboardFocusCapture,
    keyboard_grab: Option<crate::keyboard_grab::KeyboardGrab>,
    initial_focus_captured: bool,
    swallow_activate_button: Option<winit::event::MouseButton>,
    fullscreen: bool,
    user_toggled_fullscreen: bool,
    is_android_host: bool,
    ime_allowed_applied: bool,
    ime_guard: ViewerImeGuard,
    top_bar_height_px: u32,
    top_hovered: Option<TopBarHit>,
    top_pressed: Option<TopBarHit>,
    dock_height_px: u32,
    dock_hovered: Option<DockButton>,
    dock_pressed: Option<DockButton>,
    stream_bar_expanded: bool,
    stream_bar_hovered: Option<StreamBarButton>,
    stream_bar_pressed: Option<StreamBarButton>,
    hud_toast: Option<(String, HudTone, Instant)>,
    hud_toast_btn: Option<StreamBarButton>,
    phone_screen_off: bool,
    always_on_top: bool,
    show_perf_hud: bool,
    dock_dirty: bool,
    fit_mode: presenter_wgpu::VideoFitMode,
    target_fps: u32,
    target_bitrate: u32,
    #[cfg(target_os = "linux")]
    niri: crate::niri::NiriFloatHandle,
    #[cfg(target_os = "linux")]
    niri_target_logical: Option<(u32, u32)>,
    split_in_flight: Arc<AtomicBool>,
    phone_apps_data: Arc<Mutex<PhoneAppsData>>,
    phone_panel_mode: Option<PhonePanelMode>,
    phone_panel_query: String,
    phone_panel_show_system: bool,
    phone_panel_scroll: i32,
    phone_panel_hovered: Option<PhonePanelHit>,
    phone_panel_pressed: Option<PhonePanelHit>,
    proxy: Option<winit::event_loop::EventLoopProxy<()>>,
    file_transfer: Arc<Mutex<FileTransferUiState>>,
    gpu_decode: bool,
    auto_resolution: bool,
    scale_policy: control::ScalePolicy,
    pending_auto_res: Option<(Instant, winit::dpi::PhysicalSize<u32>)>,
    pending_phone_snap: Option<(Instant, winit::dpi::PhysicalSize<u32>)>,
    last_requested_res: Option<(u16, u16, Option<u16>)>,
    last_ime_cursor: Option<(i32, i32)>,
    cursor_applied: Option<(bool, CursorShape)>,
    display_error: Option<anyhow::Error>,
    shutdown: PresentationShutdown,
    last_hud: Instant,
    showed_window: bool,
}

impl winit::application::ApplicationHandler for App {
    fn user_event(&mut self, _el: &winit::event_loop::ActiveEventLoop, _ev: ()) {
        self.sync_shared();
        self.drain_grabbed_keys();
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn exiting(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) {
        self.release_mouse_capture();
        self.exit_keyboard_capture(false);
        self.keyboard_grab.take();
        self.reset_remote_inputs();
        self.running.store(false, Ordering::Relaxed);
        // run_app consumes the event loop: destroy EGL/surface resources while
        // its Wayland display is still alive, not when App is later dropped.
        self.presenter.take();
        self.window.take();
    }

    fn suspended(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) {
        self.release_mouse_capture();
        self.exit_keyboard_capture(false);
        self.reset_remote_inputs();
        self.mouse.set_focused(false);
    }

    fn device_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _device_id: winit::event::DeviceId,
        event: winit::event::DeviceEvent,
    ) {
        if let winit::event::DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            if let Some(event) = self.mouse.motion(dx, dy) {
                self.send_input(event);
            }
        }
    }

    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self.presenter.is_some() {
            return;
        }
        event_loop.listen_device_events(winit::event_loop::DeviceEvents::WhenFocused);
        let (w, h) = self.dims;
        let monitor = pick_target_monitor(event_loop);
        let mut attrs = winit::window::Window::default_attributes()
            .with_title(self.window_title(None))
            .with_fullscreen(
                self.fullscreen
                    .then_some(winit::window::Fullscreen::Borderless(monitor.clone())),
            );
        #[cfg(target_os = "windows")]
        {
            use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
            attrs = attrs.with_theme(Some(winit::window::Theme::Dark));
            if let Ok(icon) = winit::window::Icon::from_resource(1, None) {
                attrs = attrs
                    .with_window_icon(Some(icon.clone()))
                    .with_taskbar_icon(Some(icon));
            }
        }
        // 给 Wayland/Niri 和 X11 都提供统一的应用标识：手机模式用 ai.astmora.moralink.phone 浮窗隔离，PC 串流用 ai.astmora.moralink。
        #[cfg(target_os = "linux")]
        {
            let app_name = if self.is_android_host {
                "ai.astmora.moralink.phone"
            } else {
                "ai.astmora.moralink"
            };
            attrs = <winit::window::WindowAttributes as winit::platform::wayland::WindowAttributesExtWayland>::with_name(
                attrs,
                app_name,
                app_name,
            );
            attrs = <winit::window::WindowAttributes as winit::platform::x11::WindowAttributesExtX11>::with_name(
                attrs,
                app_name,
                app_name,
            );
        }
        #[cfg(target_os = "linux")]
        let niri_phone_mode = self.is_android_host && !self.fullscreen && self.niri.is_enabled();
        #[cfg(not(target_os = "linux"))]
        let niri_phone_mode = false;

        if niri_phone_mode {
            #[cfg(target_os = "linux")]
            {
                let focused = self.niri.query_focused_output();
                let out_logical = focused
                    .map(|o| (o.width, o.height))
                    .or_else(|| {
                        monitor.as_ref().map(|m| {
                            let sf = m.scale_factor().clamp(1.0, 3.0);
                            let s = m.size();
                            (
                                (f64::from(s.width) / sf).round() as u32,
                                (f64::from(s.height) / sf).round() as u32,
                            )
                        })
                    })
                    .unwrap_or((1920, 1080));
                let sf = focused
                    .map(|o| o.scale)
                    .or_else(|| monitor.as_ref().map(|m| m.scale_factor()))
                    .unwrap_or(1.0)
                    .clamp(1.0, 3.0);
                self.top_bar_height_px =
                    (f64::from(crate::niri::TOP_BAR_LOGICAL_PX) * sf).round() as u32;
                self.dock_height_px =
                    (f64::from(crate::niri::DOCK_BAR_LOGICAL_PX) * sf).round() as u32;
                let (lw, lh) = crate::niri::compute_phone_logical_size(
                    (w, h),
                    out_logical,
                    crate::niri::PHONE_CHROME_LOGICAL_PX,
                );
                self.niri_target_logical = Some((lw, lh));
                let log_size = winit::dpi::LogicalSize::new(lw, lh);
                eprintln!(
                    "[display] niri phone float: stream={}x{}, output={}x{}, logical={}x{} (scale {:.2})",
                    w, h, out_logical.0, out_logical.1, lw, lh, sf
                );
                attrs = attrs
                    .with_decorations(false)
                    .with_inner_size(log_size)
                    .with_min_inner_size(log_size)
                    .with_max_inner_size(log_size);
            }
        } else {
            self.top_bar_height_px = 0;
            let init_dock = if self.is_android_host {
                let sf = monitor.as_ref().map_or(1.0, |m| m.scale_factor()).clamp(1.0, 3.0);
                (44.0 * sf).round() as u32
            } else {
                0
            };
            if init_dock > 0 {
                self.dock_height_px = init_dock;
            }
            // 即使以 --fullscreen 启动也预置合理的窗口还原尺寸，避免 F11 退出全屏时退化成 800x600。
            let size = monitor
                .as_ref()
                .map(|m| fit_window_size_with_insets(m.size(), (w, h), 0, init_dock))
                .unwrap_or_else(|| winit::dpi::PhysicalSize::new(1280, 720));
            eprintln!(
                "[display] stream={}x{}, monitor={}x{}, initial window={}x{} physical px (fullscreen={})",
                w,
                h,
                monitor.as_ref().map(|m| m.size().width).unwrap_or(0),
                monitor.as_ref().map(|m| m.size().height).unwrap_or(0),
                size.width,
                size.height,
                self.fullscreen,
            );
            attrs = attrs.with_inner_size(size);
        }
        let window = match event_loop.create_window(attrs).context("创建窗口") {
            Ok(window) => Arc::new(window),
            Err(err) => {
                self.display_error = Some(err);
                self.running.store(false, Ordering::Relaxed);
                event_loop.exit();
                return;
            }
        };
        #[cfg(target_os = "windows")]
        apply_windows_dark_titlebar(&window);
        window.set_ime_allowed(self.is_android_host);
        self.ime_allowed_applied = self.is_android_host;
        self.mouse.set_focused(window.has_focus());
        if let Some(monitor) = window.current_monitor() {
            if let Some(refresh) = monitor.refresh_rate_millihertz() {
                eprintln!(
                    "[display] monitor refresh {:.3}Hz; FIFO presentation follows compositor/display, not requested stream FPS",
                    refresh as f64 / 1000.0
                );
            }
        }
        let mut p =
            match presenter_wgpu::WgpuPresenter::with_dmabuf(window.clone(), w, h, self.gpu_decode)
                .context("初始化呈现器")
            {
                Ok(presenter) => presenter,
                Err(err) => {
                    self.display_error = Some(err);
                    self.running.store(false, Ordering::Relaxed);
                    event_loop.exit();
                    return;
                }
            };
        self.window = Some(window.clone());
        self.keyboard_grab = Some(crate::keyboard_grab::KeyboardGrab::new(
            &window,
            self.proxy.clone(),
        ));
        if window.has_focus() {
            self.initial_focus_captured = true;
            self.enter_keyboard_capture(false);
        }
        let sf = window.scale_factor().clamp(1.0, 3.0);
        if niri_phone_mode {
            #[cfg(target_os = "linux")]
            {
                self.top_bar_height_px =
                    (f64::from(crate::niri::TOP_BAR_LOGICAL_PX) * sf).round() as u32;
                self.dock_height_px =
                    (f64::from(crate::niri::DOCK_BAR_LOGICAL_PX) * sf).round() as u32;
            }
        } else {
            self.top_bar_height_px = 0;
            self.dock_height_px = (44.0 * sf).round() as u32;
        }
        p.set_phone_dock(self.current_dock_state());
        p.set_stream_bar(self.current_stream_bar_state());
        p.set_fit_mode(self.fit_mode);
        if niri_phone_mode {
            if p.present_clear().is_ok() {
                self.showed_window = true;
            }
            #[cfg(target_os = "linux")]
            if let (Some(target), Some(proxy)) = (self.niri_target_logical, self.proxy.clone()) {
                self.niri.spawn_initial_placement(std::process::id(), target, proxy);
            }
        }
        window.request_redraw();
        if self.should_sync_display_settings() {
            self.pending_auto_res = Some((
                Instant::now() + Duration::from_millis(400),
                window.inner_size(),
            ));
            self.last_requested_res = None;
        }
        self.presenter = Some(p);
    }

    fn window_event(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        _wid: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
        use winit::keyboard::PhysicalKey;

        match event {
            WindowEvent::RedrawRequested => self.redraw(event_loop),
            WindowEvent::CloseRequested => {
                self.release_mouse_capture();
                self.reset_remote_inputs();
                self.running.store(false, Ordering::Relaxed);
            }
            WindowEvent::Resized(size) => {
                if let Some(presenter) = self.presenter.as_mut() {
                    presenter.resize(size.width, size.height);
                }
                self.dock_dirty = true;
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                if self.is_android_host && !self.fullscreen && size.width > 0 && size.height > 0 {
                    #[cfg(target_os = "linux")]
                    let snap_allowed = !self.niri.is_enabled();
                    #[cfg(not(target_os = "linux"))]
                    let snap_allowed = true;
                    if snap_allowed {
                        self.pending_phone_snap =
                            Some((Instant::now() + Duration::from_millis(320), size));
                    }
                } else if self.auto_resolution && size.width > 0 && size.height > 0 {
                    let aligned = align_remote_resolution(size.width, size.height);
                    let prev_dims = self.last_requested_res.map(|(w, h, _)| (w, h));
                    if aligned != prev_dims {
                        self.last_requested_res = None;
                    }
                    self.pending_auto_res =
                        Some((Instant::now() + Duration::from_millis(400), size));
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(window) = &self.window {
                    let size = window.inner_size();
                    let sf = window.scale_factor().clamp(1.0, 3.0);
                    #[cfg(target_os = "linux")]
                    if self.is_android_host && self.niri.is_enabled() && !self.fullscreen {
                        self.top_bar_height_px =
                            (f64::from(crate::niri::TOP_BAR_LOGICAL_PX) * sf).round() as u32;
                        self.dock_height_px =
                            (f64::from(crate::niri::DOCK_BAR_LOGICAL_PX) * sf).round() as u32;
                    } else {
                        self.top_bar_height_px = 0;
                        self.dock_height_px = (44.0 * sf).round() as u32;
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        self.top_bar_height_px = 0;
                        self.dock_height_px = (44.0 * sf).round() as u32;
                    }
                    let dock_state = self.current_dock_state();
                    if let Some(presenter) = self.presenter.as_mut() {
                        presenter.set_phone_dock(dock_state);
                        presenter.resize(size.width, size.height);
                    }
                    self.dock_dirty = true;
                    window.request_redraw();
                    if self.auto_resolution {
                        self.pending_auto_res =
                            Some((Instant::now() + Duration::from_millis(400), size));
                        self.last_requested_res = None;
                    }
                }
            }
            WindowEvent::DroppedFile(path) => {
                self.start_file_drop_transfer(path);
            }
            WindowEvent::Focused(focused) => {
                if !focused {
                    self.release_mouse_capture();
                    self.exit_keyboard_capture(false);
                    self.reset_remote_inputs();
                    self.ime_guard.reset();
                    self.mouse.set_focused(false);
                } else {
                    self.mouse.set_focused(true);
                    self.ime_guard.reset();
                    if !self.initial_focus_captured {
                        self.initial_focus_captured = true;
                        self.enter_keyboard_capture(false);
                    } else {
                        self.dock_dirty = true;
                        if let Some(window) = &self.window {
                            window.set_title(&self.window_title(None));
                            window.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => self.mouse.set_modifiers(modifiers.state()),
            WindowEvent::Ime(ime_event) => {
                let now = Instant::now();
                match ime_event {
                    winit::event::Ime::Enabled => {}
                    winit::event::Ime::Preedit(text, _) => {
                        self.ime_guard.on_preedit(&text, now);
                    }
                    winit::event::Ime::Disabled => {
                        self.ime_guard.reset();
                    }
                    winit::event::Ime::Commit(text) => {
                        if self.phone_panel_mode == Some(PhonePanelMode::Apps) {
                            let clean: String =
                                text.chars().filter(|c| !c.is_control()).collect();
                            if !clean.is_empty() {
                                match self.ime_guard.on_commit(true, clean.clone(), now) {
                                    ImeCommitAction::Ignore => {}
                                    ImeCommitAction::PasteText(s) => {
                                        self.phone_panel_query.push_str(&s);
                                        self.phone_panel_scroll = 0;
                                        self.dock_dirty = true;
                                        if let Some(w) = &self.window {
                                            w.request_redraw();
                                        }
                                    }
                                    ImeCommitAction::InjectAscii { .. } => {
                                        self.phone_panel_query.push_str(&clean);
                                        self.phone_panel_scroll = 0;
                                        self.dock_dirty = true;
                                        if let Some(w) = &self.window {
                                            w.request_redraw();
                                        }
                                    }
                                }
                            }
                            return;
                        }
                        if self.phone_panel_mode.is_some() {
                            return;
                        }
                        if !self.keyboard_capture.is_captured() {
                            return;
                        }
                        match self.ime_guard.on_commit(self.is_android_host, text, now) {
                            ImeCommitAction::Ignore => {}
                            ImeCommitAction::PasteText(text) => {
                                self.shared.lock().unwrap().ime_commits.push_back(text);
                            }
                            ImeCommitAction::InjectAscii { scan_code, shift } => {
                                let shift_held = self.keys_down.contains(&0x002a)
                                    || self.keys_down.contains(&0x0036);
                                if shift && !shift_held {
                                    self.send_input(wire::input::InputEvent::Key {
                                        scan_code: 0x002a,
                                        pressed: true,
                                    });
                                }
                                self.send_input(wire::input::InputEvent::Key {
                                    scan_code,
                                    pressed: true,
                                });
                                self.send_input(wire::input::InputEvent::Key {
                                    scan_code,
                                    pressed: false,
                                });
                                if shift && !shift_held {
                                    self.send_input(wire::input::InputEvent::Key {
                                        scan_code: 0x002a,
                                        pressed: false,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if let Some(panel_mode) = self.phone_panel_mode {
                    if event.state == ElementState::Pressed && !is_synthetic {
                        if let PhysicalKey::Code(code) = event.physical_key {
                            let mods = self.mouse.modifiers();
                            let has_mod =
                                mods.control_key() || mods.alt_key() || mods.super_key();
                            match code {
                                winit::keyboard::KeyCode::Escape => {
                                    if panel_mode == PhonePanelMode::Apps
                                        && !self.phone_panel_query.is_empty()
                                    {
                                        self.phone_panel_query.clear();
                                        self.phone_panel_scroll = 0;
                                        self.dock_dirty = true;
                                        if let Some(w) = &self.window {
                                            w.request_redraw();
                                        }
                                    } else {
                                        self.close_phone_panel();
                                    }
                                    return;
                                }
                                winit::keyboard::KeyCode::Backspace
                                    if panel_mode == PhonePanelMode::Apps =>
                                {
                                    if !self.ime_guard.preedit_active
                                        && self.phone_panel_query.pop().is_some()
                                    {
                                        self.phone_panel_scroll = 0;
                                        self.dock_dirty = true;
                                        if let Some(w) = &self.window {
                                            w.request_redraw();
                                        }
                                    }
                                    return;
                                }
                                winit::keyboard::KeyCode::Enter
                                | winit::keyboard::KeyCode::NumpadEnter
                                    if panel_mode == PhonePanelMode::Apps && !event.repeat =>
                                {
                                    if !self.ime_guard.preedit_active {
                                        self.activate_phone_panel_hit(PhonePanelHit::LaunchApp(0));
                                    }
                                    return;
                                }
                                _ if panel_mode == PhonePanelMode::Apps && !has_mod => {
                                    let now = Instant::now();
                                    if !self.ime_guard.should_suppress_key_press(
                                        true,
                                        code,
                                        &event.logical_key,
                                        is_synthetic,
                                        has_mod,
                                        now,
                                    ) {
                                        if let Some(txt) = event.text.as_deref() {
                                            let clean: String = txt
                                                .chars()
                                                .filter(|c| !c.is_control())
                                                .collect();
                                            if !clean.is_empty()
                                                && self.phone_panel_query.chars().count() < 40
                                            {
                                                self.phone_panel_query.push_str(&clean);
                                                self.phone_panel_scroll = 0;
                                                self.dock_dirty = true;
                                                if let Some(w) = &self.window {
                                                    w.request_redraw();
                                                }
                                            }
                                        }
                                    }
                                    return;
                                }
                                _ => {}
                            }
                        }
                    }
                    return;
                }
                if let PhysicalKey::Code(code) = event.physical_key {
                    // F11 is a local viewer shortcut; F9 toggles performance HUD in titlebar.
                    if code == winit::keyboard::KeyCode::F9 {
                        if event.state == ElementState::Pressed && !event.repeat {
                            self.show_perf_hud = !self.show_perf_hud;
                            if let Some(window) = &self.window {
                                window.set_title(&self.window_title(None));
                            }
                        }
                        return;
                    }
                    if code == winit::keyboard::KeyCode::F11 {
                        if event.state == ElementState::Pressed && !event.repeat {
                            self.toggle_fullscreen();
                        }
                        return;
                    }
                    match self
                        .mouse
                        .shortcut(code, event.state, event.repeat, is_synthetic)
                    {
                        Shortcut::ToggleCapture => {
                            self.toggle_mouse_capture();
                            return;
                        }
                        Shortcut::CycleDisplay => {
                            self.cycle_remote_display();
                            return;
                        }
                        Shortcut::FitResolution => {
                            if self.is_android_host {
                                self.send_phone_action(control::PhoneAction::Rotate);
                            } else {
                                self.request_window_resolution();
                            }
                            return;
                        }
                        Shortcut::CycleAudioMode => {
                            self.cycle_audio_mode();
                            return;
                        }
                        Shortcut::ToggleScreenOff => {
                            self.toggle_phone_screen_power();
                            return;
                        }
                        Shortcut::ToggleAlwaysOnTop => {
                            self.toggle_always_on_top();
                            return;
                        }
                        Shortcut::SplitForegroundApp => {
                            if self.is_android_host {
                                self.split_foreground_app_window();
                            }
                            return;
                        }
                        Shortcut::CycleFitMode => {
                            self.cycle_fit_mode();
                            return;
                        }
                        Shortcut::CycleBitrate => {
                            self.cycle_remote_bitrate();
                            return;
                        }
                        Shortcut::CycleFps => {
                            self.cycle_remote_fps();
                            return;
                        }
                        Shortcut::Consume => return,
                        Shortcut::Forward => {}
                    }
                    if self.keyboard_capture.is_captured() {
                        self.handle_remote_key(
                            code,
                            None,
                            event.state,
                            event.repeat,
                            is_synthetic,
                            Some(&event.logical_key),
                        );
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } if !self.mouse.captured() => {
                self.last_cursor_pos = Some(position);
                let top_hit = self.hit_test_top(position);
                let dock_hit = if top_hit.is_some() {
                    None
                } else {
                    self.hit_test_dock(position)
                };
                let mut ui_changed = false;
                if top_hit != self.top_hovered {
                    self.top_hovered = top_hit;
                    self.dock_dirty = true;
                    ui_changed = true;
                }
                if dock_hit != self.dock_hovered {
                    self.dock_hovered = dock_hit;
                    self.dock_dirty = true;
                    ui_changed = true;
                }
                let mut stream_bar_captures = false;
                let mut stream_bar_hit = None;
                if !self.is_android_host {
                    if let Some(win_size) = self.window.as_ref().map(|w| w.inner_size()) {
                        let win = (win_size.width, win_size.height);
                        let bar = self.current_stream_bar_state();
                        if !self.stream_bar_expanded {
                            if bar.hits_expand_trigger(win, position.x, position.y) {
                                self.stream_bar_expanded = true;
                                self.dock_dirty = true;
                                ui_changed = true;
                            }
                        } else if !bar.contains_keep_open(win, position.x, position.y)
                            && self.stream_bar_pressed.is_none()
                        {
                            self.stream_bar_expanded = false;
                            self.stream_bar_hovered = None;
                            self.dock_dirty = true;
                            ui_changed = true;
                        }
                        let bar = self.current_stream_bar_state();
                        stream_bar_captures = bar.captures_pointer(win, position.x, position.y);
                        stream_bar_hit = bar.hit_test(win, position.x, position.y);
                        if stream_bar_hit != self.stream_bar_hovered {
                            self.stream_bar_hovered = stream_bar_hit;
                            if stream_bar_hit != self.hud_toast_btn {
                                self.hud_toast_btn = None;
                            }
                            self.dock_dirty = true;
                            ui_changed = true;
                        }
                    }
                }
                let mut panel_hit = None;
                if self.phone_panel_mode.is_some() {
                    if top_hit.is_none() && dock_hit.is_none() {
                        panel_hit = self.hit_test_phone_panel(position);
                    }
                    if panel_hit != self.phone_panel_hovered {
                        self.phone_panel_hovered = panel_hit;
                        self.dock_dirty = true;
                        ui_changed = true;
                    }
                }
                if ui_changed {
                    if let Some(window) = &self.window {
                        window.set_title(&self.window_title(None));
                        window.request_redraw();
                    }
                }
                if let Some(hit) = top_hit {
                    self.pointer_in_video = false;
                    let icon = match hit {
                        TopBarHit::Drag => winit::window::CursorIcon::Grab,
                        TopBarHit::SplitApp | TopBarHit::Close => winit::window::CursorIcon::Pointer,
                    };
                    self.apply_local_cursor(icon);
                } else if dock_hit.is_some() {
                    self.pointer_in_video = false;
                    self.apply_local_cursor(winit::window::CursorIcon::Pointer);
                } else if self.phone_panel_mode.is_some() {
                    self.pointer_in_video = false;
                    let icon = match panel_hit {
                        Some(PhonePanelHit::SearchBox) => winit::window::CursorIcon::Text,
                        Some(PhonePanelHit::Background) | None => winit::window::CursorIcon::Default,
                        Some(_) => winit::window::CursorIcon::Pointer,
                    };
                    self.apply_local_cursor(icon);
                } else if stream_bar_captures {
                    self.pointer_in_video = false;
                    let icon = if stream_bar_hit.is_some() {
                        winit::window::CursorIcon::Pointer
                    } else {
                        winit::window::CursorIcon::Default
                    };
                    self.apply_local_cursor(icon);
                } else {
                    self.update_pointer_from_pos(position, true);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.last_cursor_pos = None;
                self.pointer_in_video = false;
                if self.top_hovered.is_some()
                    || self.top_pressed.is_some()
                    || self.dock_hovered.is_some()
                    || self.dock_pressed.is_some()
                    || self.phone_panel_hovered.is_some()
                    || self.phone_panel_pressed.is_some()
                    || self.stream_bar_expanded
                    || self.stream_bar_hovered.is_some()
                    || self.stream_bar_pressed.is_some()
                {
                    self.top_hovered = None;
                    self.top_pressed = None;
                    self.dock_hovered = None;
                    self.dock_pressed = None;
                    self.phone_panel_hovered = None;
                    self.phone_panel_pressed = None;
                    self.stream_bar_expanded = false;
                    self.stream_bar_hovered = None;
                    self.stream_bar_pressed = None;
                    self.dock_dirty = true;
                    if let Some(window) = &self.window {
                        window.set_title(&self.window_title(None));
                        window.request_redraw();
                    }
                }
                self.sync_shared();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if state == ElementState::Released
                    && self.swallow_activate_button == Some(button)
                {
                    self.swallow_activate_button = None;
                    return;
                }
                if !self.is_android_host && !self.mouse.captured() {
                    let (bar_expand_hit, bar_captures, bar_hit) = self
                        .last_cursor_pos
                        .zip(self.window.as_ref())
                        .map(|(pos, w)| {
                            let s = w.inner_size();
                            let win = (s.width, s.height);
                            let bar = self.current_stream_bar_state();
                            (
                                !self.stream_bar_expanded
                                    && bar.hits_expand_trigger(win, pos.x, pos.y),
                                bar.captures_pointer(win, pos.x, pos.y),
                                bar.hit_test(win, pos.x, pos.y),
                            )
                        })
                        .unwrap_or((false, false, None));
                    if button == MouseButton::Left {
                        match state {
                            ElementState::Pressed if bar_expand_hit => {
                                self.stream_bar_expanded = true;
                                self.mouse.set_focused(true);
                                self.dock_dirty = true;
                                if let Some(window) = &self.window {
                                    window.focus_window();
                                    window.request_redraw();
                                }
                                return;
                            }
                            ElementState::Pressed if bar_captures => {
                                self.mouse.set_focused(true);
                                self.stream_bar_pressed = bar_hit;
                                self.dock_dirty = true;
                                if let Some(window) = &self.window {
                                    window.focus_window();
                                    window.request_redraw();
                                }
                                return;
                            }
                            ElementState::Released if self.stream_bar_pressed.is_some() => {
                                let pressed = self.stream_bar_pressed.take();
                                self.mouse.set_focused(true);
                                self.dock_dirty = true;
                                if let Some(btn) = pressed {
                                    if Some(btn) == bar_hit {
                                        self.activate_stream_bar_button(btn);
                                    }
                                }
                                if let Some(window) = &self.window {
                                    window.set_title(&self.window_title(None));
                                    window.request_redraw();
                                }
                                return;
                            }
                            _ => {}
                        }
                    } else if bar_captures || bar_expand_hit {
                        return;
                    }
                }
                let top_hit = (!self.mouse.captured())
                    .then(|| self.last_cursor_pos.and_then(|pos| self.hit_test_top(pos)))
                    .flatten();
                let dock_hit = (!self.mouse.captured() && top_hit.is_none())
                    .then(|| self.last_cursor_pos.and_then(|pos| self.hit_test_dock(pos)))
                    .flatten();
                let in_bottom_bar = !self.mouse.captured()
                    && self
                        .last_cursor_pos
                        .zip(self.window.as_ref())
                        .is_some_and(|(pos, w)| {
                            let h = w.inner_size().height;
                            let eff = self.current_dock_state().effective_height(h);
                            eff > 0 && pos.y >= f64::from(h - eff)
                        });
                if button == MouseButton::Left {
                    match state {
                        ElementState::Pressed if top_hit == Some(TopBarHit::Drag) => {
                            if let Some(window) = &self.window {
                                let _ = window.drag_window();
                            }
                            return;
                        }
                        ElementState::Pressed
                            if matches!(
                                top_hit,
                                Some(TopBarHit::Close | TopBarHit::SplitApp)
                            ) =>
                        {
                            self.top_pressed = top_hit;
                            self.dock_dirty = true;
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                            return;
                        }
                        ElementState::Released if self.top_pressed.is_some() => {
                            let pressed_top = self.top_pressed.take();
                            self.dock_dirty = true;
                            if pressed_top == Some(TopBarHit::Close)
                                && top_hit == Some(TopBarHit::Close)
                            {
                                self.release_mouse_capture();
                                self.reset_remote_inputs();
                                self.running.store(false, Ordering::Relaxed);
                                return;
                            }
                            if pressed_top == Some(TopBarHit::SplitApp)
                                && top_hit == Some(TopBarHit::SplitApp)
                            {
                                self.split_foreground_app_window();
                                return;
                            }
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                            return;
                        }
                        ElementState::Pressed if dock_hit.is_some() => {
                            self.dock_pressed = dock_hit;
                            self.dock_dirty = true;
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                            return;
                        }
                        ElementState::Pressed if in_bottom_bar => {
                            if let Some(window) = &self.window {
                                let _ = window.drag_window();
                            }
                            return;
                        }
                        ElementState::Released if self.dock_pressed.is_some() => {
                            let pressed_btn = self.dock_pressed.take();
                            self.dock_dirty = true;
                            if let Some(btn) = pressed_btn {
                                if Some(btn) == dock_hit {
                                    self.activate_dock_button(btn);
                                }
                            }
                            if let Some(window) = &self.window {
                                window.request_redraw();
                            }
                            return;
                        }
                        _ => {}
                    }
                }
                if self.phone_panel_mode.is_some() && !self.mouse.captured() {
                    let panel_hit = self
                        .last_cursor_pos
                        .and_then(|pos| self.hit_test_phone_panel(pos));
                    if button == MouseButton::Left {
                        match state {
                            ElementState::Pressed => {
                                self.mouse.set_focused(true);
                                if let Some(hit) = panel_hit {
                                    self.phone_panel_pressed = Some(hit);
                                    self.dock_dirty = true;
                                    if let Some(window) = &self.window {
                                        window.request_redraw();
                                    }
                                } else {
                                    self.close_phone_panel();
                                }
                                return;
                            }
                            ElementState::Released => {
                                let pressed = self.phone_panel_pressed.take();
                                self.dock_dirty = true;
                                if let Some(hit) = pressed {
                                    if Some(hit) == panel_hit {
                                        self.activate_phone_panel_hit(hit);
                                    }
                                }
                                if let Some(window) = &self.window {
                                    window.request_redraw();
                                }
                                return;
                            }
                        }
                    } else if button == MouseButton::Right && state == ElementState::Released {
                        self.close_phone_panel();
                        return;
                    } else {
                        return;
                    }
                }
                if (top_hit.is_some() || dock_hit.is_some() || in_bottom_bar)
                    && state == ElementState::Pressed
                {
                    return;
                }
                if state == ElementState::Pressed && !self.mouse.captured() {
                    if let Some(pos) = self.last_cursor_pos {
                        self.update_pointer_from_pos(pos, true);
                    }
                    // On Wayland/Niri click-to-focus, MouseInput(Pressed) can arrive
                    // immediately before Focused(true).
                    if !self.mouse.focused()
                        && (self.pointer_in_video || !self.keyboard_capture.is_captured())
                    {
                        self.mouse.set_focused(true);
                    }
                }
                if !self.keyboard_capture.is_captured() {
                    if state == ElementState::Pressed {
                        self.initial_focus_captured = true;
                        self.swallow_activate_button = Some(button);
                        self.enter_keyboard_capture(true);
                        if let Some(window) = &self.window {
                            window.focus_window();
                        }
                    }
                    return;
                }
                if self.is_android_host
                    && !self.mouse.captured()
                    && button == MouseButton::Right
                    && state == ElementState::Released
                    && self.mouse.focused()
                    && self.pointer_in_video
                {
                    self.send_phone_action(control::PhoneAction::Back);
                    return;
                }
                let button = match button {
                    MouseButton::Left => Some(wire::input::MouseButton::Left),
                    MouseButton::Right => Some(wire::input::MouseButton::Right),
                    MouseButton::Middle => Some(wire::input::MouseButton::Middle),
                    MouseButton::Back => Some(wire::input::MouseButton::Back),
                    MouseButton::Forward => Some(wire::input::MouseButton::Forward),
                    MouseButton::Other(_) => None,
                };
                if let Some(button) = button {
                    match state {
                        ElementState::Pressed
                            if self.mouse.focused()
                                && (self.mouse.captured() || self.pointer_in_video)
                                && self.buttons_down.insert(button) =>
                        {
                            let pending = self.keyboard_capture.on_pointer_click();
                            self.emit_remote_key_events(&pending, false, None);
                            self.send_input(wire::input::InputEvent::Button {
                                button,
                                pressed: true,
                            });
                        }
                        ElementState::Released if self.buttons_down.remove(&button) => {
                            self.send_input(wire::input::InputEvent::Button {
                                button,
                                pressed: false,
                            });
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.phone_panel_mode.is_some() {
                    if self.phone_panel_mode == Some(PhonePanelMode::Apps) {
                        let step = match delta {
                            MouseScrollDelta::LineDelta(_, y) => (-f64::from(y) * 48.0).round() as i32,
                            MouseScrollDelta::PixelDelta(p) => (-p.y).round() as i32,
                        };
                        if step != 0 {
                            let max_scroll = self
                                .current_phone_panel_state()
                                .zip(self.window.as_ref())
                                .map(|(st, w)| {
                                    let s = w.inner_size();
                                    st.max_scroll_px((s.width, s.height))
                                })
                                .unwrap_or(0);
                            let next = self.phone_panel_scroll.saturating_add(step).clamp(0, max_scroll);
                            if next != self.phone_panel_scroll {
                                self.phone_panel_scroll = next;
                                if let Some(pos) = self.last_cursor_pos {
                                    self.phone_panel_hovered = self.hit_test_phone_panel(pos);
                                }
                                self.dock_dirty = true;
                                if let Some(w) = &self.window {
                                    w.request_redraw();
                                }
                            }
                        }
                    }
                    return;
                }
                let delta = match delta {
                    MouseScrollDelta::LineDelta(_, y) => (f64::from(y) * 120.0).round(),
                    MouseScrollDelta::PixelDelta(p) => (p.y * 3.0).round(),
                }
                .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
                if delta != 0
                    && self.mouse.focused()
                    && (self.mouse.captured() || self.pointer_in_video)
                {
                    self.send_input(wire::input::InputEvent::Wheel { delta });
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        self.drain_grabbed_keys();
        let now = Instant::now();
        self.poll_keyboard_capture_timers(now);
        if let Some((due, size)) = self.pending_auto_res {
            if now >= due {
                self.pending_auto_res = None;
                self.sync_shared();
                if self.auto_resolution {
                    if let Some((tw, th)) = align_remote_resolution(size.width, size.height) {
                        let win_scale = self
                            .window
                            .as_ref()
                            .and_then(|w| window_scale_percent(w.scale_factor()));
                        let scale = self.scale_policy.resolve_scale(win_scale);
                        let needs_update = (tw, th) != self.dims
                            || matches!(self.scale_policy, control::ScalePolicy::Fixed(_))
                            || scale.is_some_and(|s| s != 100);
                        if needs_update && self.last_requested_res != Some((tw, th, scale)) {
                            self.last_requested_res = Some((tw, th, scale));
                            self.reset_remote_inputs();
                            let _ = self.control_tx.send(
                                Kind::Control,
                                &control::encode(&control::Msg::SetResolution {
                                    v: 1,
                                    w: tw,
                                    h: th,
                                    scale,
                                }),
                            );
                        }
                    }
                } else if let control::ScalePolicy::Fixed(pct) = self.scale_policy {
                    let (tw, th) = self.dims;
                    if tw > 0 && th > 0 && self.last_requested_res != Some((tw, th, Some(pct))) {
                        self.last_requested_res = Some((tw, th, Some(pct)));
                        self.reset_remote_inputs();
                        let _ = self.control_tx.send(
                            Kind::Control,
                            &control::encode(&control::Msg::SetResolution {
                                v: 1,
                                w: tw,
                                h: th,
                                scale: Some(pct),
                            }),
                        );
                    }
                }
            }
        }
        if let Some((due, size)) = self.pending_phone_snap {
            if now >= due {
                self.pending_phone_snap = None;
                if self.is_android_host && !self.fullscreen {
                    if let Some(window) = &self.window {
                        let mon = window
                            .current_monitor()
                            .or_else(|| window.available_monitors().next())
                            .map(|m| (m.size().width, m.size().height))
                            .unwrap_or((1920, 1080));
                        let top_h = self.active_top_bar_height();
                        let dock_h = self.active_dock_height();
                        if let Some((tw, th)) =
                            compute_phone_snap_size((size.width, size.height), self.dims, top_h, dock_h, mon)
                        {
                            let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(tw, th));
                        }
                    }
                }
            }
        }
        if self.hud_toast.as_ref().is_some_and(|(_, _, until)| now >= *until) {
            self.hud_toast = None;
            self.hud_toast_btn = None;
            self.dock_dirty = true;
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
        let pending_due = merge_deadline(
            merge_deadline(
                self.pending_auto_res.map(|(due, _)| due),
                self.pending_phone_snap.map(|(due, _)| due),
            ),
            self.keyboard_capture.next_deadline(),
        );
        let toast_due = self.hud_toast.as_ref().map(|(_, _, due)| *due);
        let receive_done = self.receive_done.load(Ordering::Acquire);
        let pending_frames = self.mailbox.counters().pending_frames;
        match self
            .shutdown
            .poll(now, &self.running, receive_done, pending_frames)
        {
            Ok(ShutdownAction::Exit) => event_loop.exit(),
            Ok(ShutdownAction::Wait(deadline)) => {
                let banner_due = self.file_transfer.lock().unwrap().banner_until;
                let target = merge_deadline(
                    merge_deadline(merge_deadline(deadline, pending_due), banner_due),
                    toast_due,
                );
                event_loop.set_control_flow(target.map_or(
                    winit::event_loop::ControlFlow::Wait,
                    winit::event_loop::ControlFlow::WaitUntil,
                ));
            }
            Ok(ShutdownAction::Redraw(deadline)) => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                let banner_due = self.file_transfer.lock().unwrap().banner_until;
                let target = merge_deadline(
                    merge_deadline(merge_deadline(Some(deadline), pending_due), banner_due),
                    toast_due,
                )
                .unwrap_or(deadline);
                event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(target));
            }
            Err(err) => {
                self.display_error = Some(err);
                event_loop.exit();
            }
        }
    }
}

impl App {
    fn redraw(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self
            .hud_toast
            .as_ref()
            .is_some_and(|(_, _, until)| Instant::now() >= *until)
        {
            self.hud_toast = None;
            self.hud_toast_btn = None;
            self.dock_dirty = true;
        }
        let dock_state = self.current_dock_state();
        let stream_bar_state = self.current_stream_bar_state();
        let panel_state = self.current_phone_panel_state();
        let hud_hint = self.current_hud_hint();
        let Some(pres) = self.presenter.as_mut() else {
            return;
        };
        pres.set_phone_dock(dock_state);
        pres.set_stream_bar(stream_bar_state);
        if pres.phone_panel() != panel_state.as_ref() {
            pres.set_phone_panel(panel_state);
            self.dock_dirty = true;
        }
        if pres.hud_hint() != hud_hint.as_ref() {
            pres.set_hud_hint(hud_hint);
            self.dock_dirty = true;
        }
        let dock_dirty = std::mem::take(&mut self.dock_dirty);
        let prepare_start_us = self.clock.now_us();
        let presented = pres.present_latest(&self.mailbox, |meta| {
            let selected_us = self.clock.now_us();
            self.trace
                .mark(meta.frame_id, Stage::PresentPrepareStart, prepare_start_us);
            self.trace
                .mark(meta.frame_id, Stage::PresentStart, selected_us);
        });
        match presented {
            Ok(Some(meta)) => {
                self.trace
                    .mark(meta.frame_id, Stage::Present, self.clock.now_us());
                if self.mailbox.counters().pending_frames > 0 {
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            Ok(None) => {
                if !self.showed_window {
                    if let Err(err) = pres.present_clear() {
                        eprintln!("[display] present failed: {err:#}");
                        self.display_error = Some(err);
                        self.running.store(false, Ordering::Relaxed);
                        event_loop.exit();
                        return;
                    }
                    self.showed_window = true;
                } else if dock_dirty {
                    if let Ok(false) = pres.redraw_cached() {
                        let _ = pres.present_clear();
                    }
                }
            }
            Err(err) => {
                eprintln!("[display] present failed: {err:#}");
                self.display_error = Some(err);
                self.running.store(false, Ordering::Relaxed);
                event_loop.exit();
                return;
            }
        }
        let expire_banner = {
            let mut ft = self.file_transfer.lock().unwrap();
            if ft.banner_until.is_some_and(|t| Instant::now() >= t) {
                ft.banner = None;
                ft.banner_until = None;
                true
            } else {
                false
            }
        };
        if (expire_banner || self.last_hud.elapsed() >= Duration::from_millis(500))
            && self.window.as_ref().is_some()
        {
            self.last_hud = Instant::now();
            // Only compute expensive full TraceLog percentiles when user explicitly toggled F9 HUD.
            let stats = if self.show_perf_hud {
                let s = self.trace.summary(self.warmup);
                Some((s.fps, s.e2e_us.p95_us, s.decode_us.p95_us, s.fec_recovered))
            } else {
                None
            };
            let title = self.window_title(stats);
            self.window.as_ref().unwrap().set_title(&title);
        }
    }
}

impl App {
    fn active_top_bar_height(&self) -> u32 {
        if self.is_android_host && !self.fullscreen {
            self.top_bar_height_px
        } else {
            0
        }
    }

    fn active_dock_height(&self) -> u32 {
        if self.is_android_host && !self.fullscreen {
            self.dock_height_px
        } else {
            0
        }
    }

    fn current_dock_state(&self) -> PhoneDockState {
        let transfer_permille = self.file_transfer.lock().unwrap().permille;
        let top_raw = self.active_top_bar_height();
        let dock_raw = self.active_dock_height();
        let (eff_top, eff_h) = self
            .window
            .as_ref()
            .map_or((top_raw, dock_raw), |w| {
                let win_h = w.inner_size().height;
                let probe = PhoneDockState {
                    visible: self.is_android_host && !self.fullscreen,
                    top_height_px: top_raw,
                    height_px: dock_raw,
                    ..Default::default()
                };
                (
                    probe.effective_top_height(win_h),
                    probe.effective_height(win_h),
                )
            });
        PhoneDockState {
            visible: self.is_android_host && !self.fullscreen && (eff_h > 0 || eff_top > 0),
            top_height_px: eff_top,
            top_hovered: self.top_hovered,
            top_pressed: self.top_pressed,
            height_px: eff_h,
            hovered: self.dock_hovered,
            pressed: self.dock_pressed,
            screen_off: self.phone_screen_off,
            always_on_top: self.always_on_top,
            apps_open: self.phone_panel_mode == Some(PhonePanelMode::Apps),
            settings_open: self.phone_panel_mode == Some(PhonePanelMode::Settings),
            transfer_permille,
        }
    }

    fn current_stream_bar_state(&self) -> StreamBarState {
        let visible = !self.is_android_host && !self.mouse.captured();
        let scale_pct = self.window.as_ref().map_or(100, |w| {
            (w.scale_factor().clamp(1.0, 3.0) * 100.0).round() as u16
        });
        let audio_mode_idx = match self.shared.lock().unwrap().audio_mode {
            control::AudioMode::Viewer => 0,
            control::AudioMode::Host => 1,
            control::AudioMode::Both => 2,
        };
        StreamBarState {
            visible,
            expanded: visible && self.stream_bar_expanded,
            scale_pct,
            hovered: if visible { self.stream_bar_hovered } else { None },
            pressed: if visible { self.stream_bar_pressed } else { None },
            fullscreen: self.fullscreen,
            audio_mode_idx,
            always_on_top: self.always_on_top,
        }
    }

    fn show_hud_toast(
        &mut self,
        text: impl Into<String>,
        tone: HudTone,
        duration_ms: u64,
        on_btn: Option<StreamBarButton>,
    ) {
        self.hud_toast = Some((
            text.into(),
            tone,
            Instant::now() + Duration::from_millis(duration_ms),
        ));
        self.hud_toast_btn = on_btn;
        self.dock_dirty = true;
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn stream_bar_tooltip_text(&self, btn: StreamBarButton, win: (u32, u32)) -> String {
        let (displays, active_disp, audio_mode) = {
            let s = self.shared.lock().unwrap();
            (s.displays.clone(), s.active_display.clone(), s.audio_mode)
        };
        match btn {
            StreamBarButton::Fullscreen => {
                if self.fullscreen {
                    "退出全屏 (F11)".to_string()
                } else {
                    "切换全屏 (F11)".to_string()
                }
            }
            StreamBarButton::MouseCapture => "相对鼠标锁定 · 游戏视角模式 (Ctrl+Alt+M)".to_string(),
            StreamBarButton::CycleDisplay => {
                if displays.len() > 1 {
                    let cur = active_disp
                        .as_deref()
                        .unwrap_or(displays[0].name.as_str());
                    let idx = displays
                        .iter()
                        .position(|d| d.name.eq_ignore_ascii_case(cur))
                        .map(|i| i + 1)
                        .unwrap_or(1);
                    format!(
                        "切换显示器 · 当前 {cur} ({idx}/{}) (Ctrl+Alt+D)",
                        displays.len()
                    )
                } else if displays.len() == 1 {
                    format!("切换显示器 · 远端仅 1 屏 ({})", displays[0].name)
                } else {
                    "切换远端显示器 (Ctrl+Alt+D)".to_string()
                }
            }
            StreamBarButton::FitResolution => {
                if let Some((tw, th)) = align_remote_resolution(win.0, win.1) {
                    if (tw, th) == self.dims {
                        format!("适配窗口分辨率 · 当前已匹配 {tw}×{th} (Ctrl+Alt+R)")
                    } else {
                        format!(
                            "适配窗口分辨率 → {tw}×{th}（当前 {}×{} · Ctrl+Alt+R）",
                            self.dims.0, self.dims.1
                        )
                    }
                } else {
                    btn.label_zh().to_string()
                }
            }
            StreamBarButton::AudioMode => {
                format!("声音：{} · 点击切换 (Ctrl+Alt+A)", audio_mode.label_zh())
            }
            StreamBarButton::AlwaysOnTop => {
                if self.always_on_top {
                    "取消窗口置顶 (Ctrl+Alt+T)".to_string()
                } else {
                    "开启窗口置顶 (Ctrl+Alt+T)".to_string()
                }
            }
            StreamBarButton::Disconnect => "断开当前串流连接".to_string(),
        }
    }

    fn current_hud_hint(&self) -> Option<HudHintState> {
        let window = self.window.as_ref()?;
        let sz = window.inner_size();
        if sz.width == 0 || sz.height == 0 {
            return None;
        }
        let win = (sz.width, sz.height);
        let scale_f = window.scale_factor().clamp(1.0, 3.0) as f32;
        let scale_pct = (scale_f * 100.0).round() as u16;
        let active_toast = self
            .hud_toast
            .as_ref()
            .filter(|(_, _, until)| Instant::now() < *until);

        if !self.is_android_host {
            let bar = self.current_stream_bar_state();
            if bar.expanded {
                if let Some(btn) = self.stream_bar_hovered {
                    let anchor_x = bar.button_center_x(win, btn);
                    let anchor_y = bar.tooltip_anchor_y(win);
                    if let Some((text, tone, _)) =
                        active_toast.filter(|_| self.hud_toast_btn == Some(btn))
                    {
                        return Some(HudHintState {
                            text: text.clone(),
                            tone: *tone,
                            anchor_x_px: anchor_x,
                            anchor_y_px: anchor_y,
                            scale_pct,
                            above_anchor: false,
                        });
                    }
                    return Some(HudHintState {
                        text: self.stream_bar_tooltip_text(btn, win),
                        tone: HudTone::Tooltip,
                        anchor_x_px: anchor_x,
                        anchor_y_px: anchor_y,
                        scale_pct,
                        above_anchor: false,
                    });
                }
            }
            if let Some((text, tone, _)) = active_toast {
                let anchor_y = if bar.visible {
                    bar.tooltip_anchor_y(win)
                } else {
                    14.0 * scale_f
                };
                return Some(HudHintState {
                    text: text.clone(),
                    tone: *tone,
                    anchor_x_px: None,
                    anchor_y_px: anchor_y,
                    scale_pct,
                    above_anchor: false,
                });
            }
            if let Some(msg) = self.file_transfer.lock().unwrap().banner.clone() {
                return Some(HudHintState {
                    text: msg,
                    tone: HudTone::Info,
                    anchor_x_px: None,
                    anchor_y_px: bar.tooltip_anchor_y(win),
                    scale_pct,
                    above_anchor: false,
                });
            }
            if self.mouse.focused() && !self.keyboard_capture.is_captured() {
                return Some(HudHintState {
                    text: "键盘未捕获 · 点击画面进入焦点".to_string(),
                    tone: HudTone::Info,
                    anchor_x_px: None,
                    anchor_y_px: if bar.visible {
                        bar.tooltip_anchor_y(win)
                    } else {
                        14.0 * scale_f
                    },
                    scale_pct,
                    above_anchor: false,
                });
            }
            return None;
        }

        // Android 手机浮窗：顶部按钮、底部控制栏悬停提示 + 操作反馈气泡
        let dock = self.current_dock_state();
        let eff_top = dock.effective_top_height(win.1) as f32;
        let eff_dock = dock.effective_height(win.1) as f32;
        if let Some(hit) = self.top_hovered {
            let text = match hit {
                TopBarHit::SplitApp => "独立小窗打开前台应用 (Ctrl+Alt+N)",
                TopBarHit::Drag => "按住拖动妙享浮窗",
                TopBarHit::Close => "关闭连接",
            };
            return Some(HudHintState {
                text: text.to_string(),
                tone: HudTone::Tooltip,
                anchor_x_px: dock.top_button_center_x(win, hit),
                anchor_y_px: eff_top + 6.0 * scale_f,
                scale_pct,
                above_anchor: false,
            });
        }
        if let Some(btn) = self.dock_hovered {
            let text = match btn {
                DockButton::ScreenOff => {
                    if self.phone_screen_off {
                        "点亮手机屏幕 (Ctrl+Alt+O)"
                    } else {
                        "息屏控机 (Ctrl+Alt+O)"
                    }
                }
                DockButton::AlwaysOnTop => {
                    if self.always_on_top {
                        "取消浮窗置顶 (Ctrl+Alt+T)"
                    } else {
                        "开启浮窗置顶 (Ctrl+Alt+T)"
                    }
                }
                DockButton::AppPanel => {
                    if self.phone_panel_mode == Some(PhonePanelMode::Apps) {
                        "关闭应用面板"
                    } else {
                        "应用面板 · 小窗启动 App"
                    }
                }
                DockButton::Settings => {
                    if self.phone_panel_mode == Some(PhonePanelMode::Settings) {
                        "关闭串流设置"
                    } else {
                        "串流与浮窗设置"
                    }
                }
                _ => btn.label_zh(),
            };
            return Some(HudHintState {
                text: text.to_string(),
                tone: HudTone::Tooltip,
                anchor_x_px: dock.dock_button_center_x(win, btn),
                anchor_y_px: (win.1 as f32 - eff_dock) - 6.0 * scale_f,
                scale_pct,
                above_anchor: true,
            });
        }
        if let Some((text, tone, _)) = active_toast {
            return Some(HudHintState {
                text: text.clone(),
                tone: *tone,
                anchor_x_px: None,
                anchor_y_px: eff_top + 8.0 * scale_f,
                scale_pct,
                above_anchor: false,
            });
        }
        if let Some(msg) = self.file_transfer.lock().unwrap().banner.clone() {
            return Some(HudHintState {
                text: msg,
                tone: HudTone::Info,
                anchor_x_px: None,
                anchor_y_px: eff_top + 8.0 * scale_f,
                scale_pct,
                above_anchor: false,
            });
        }
        if self.mouse.focused()
            && !self.keyboard_capture.is_captured()
            && self.phone_panel_mode.is_none()
        {
            return Some(HudHintState {
                text: "键盘未捕获 · 点击画面进入焦点".to_string(),
                tone: HudTone::Info,
                anchor_x_px: None,
                anchor_y_px: eff_top + 8.0 * scale_f,
                scale_pct,
                above_anchor: false,
            });
        }
        None
    }

    fn toggle_fullscreen(&mut self) {
        self.user_toggled_fullscreen = true;
        self.fullscreen = !self.fullscreen;
        self.stream_bar_expanded = false;
        self.stream_bar_hovered = None;
        self.stream_bar_pressed = None;
        self.phone_panel_mode = None;
        self.phone_panel_hovered = None;
        self.phone_panel_pressed = None;
        self.dock_dirty = true;
        self.last_requested_res = None;
        self.pending_phone_snap = None;
        if let Some(window) = &self.window {
            let target_monitor = window.current_monitor();
            window.set_fullscreen(
                self.fullscreen
                    .then_some(winit::window::Fullscreen::Borderless(target_monitor)),
            );
            if self.auto_resolution {
                let sz = window.inner_size();
                if sz.width > 0 && sz.height > 0 {
                    self.pending_auto_res =
                        Some((Instant::now() + Duration::from_millis(350), sz));
                }
            }
            window.request_redraw();
        }
        if self.fullscreen {
            self.show_hud_toast(
                "已进入全屏 · 顶部居中悬停可展开工具栏 (F11)",
                HudTone::Success,
                2600,
                None,
            );
        } else {
            self.show_hud_toast("已退出全屏", HudTone::Info, 1800, None);
        }
    }

    fn activate_stream_bar_button(&mut self, btn: StreamBarButton) {
        match btn {
            StreamBarButton::Fullscreen => self.toggle_fullscreen(),
            StreamBarButton::MouseCapture => {
                self.stream_bar_expanded = false;
                self.stream_bar_hovered = None;
                self.stream_bar_pressed = None;
                self.toggle_mouse_capture();
            }
            StreamBarButton::CycleDisplay => self.cycle_remote_display(),
            StreamBarButton::FitResolution => self.request_window_resolution(),
            StreamBarButton::AudioMode => self.cycle_audio_mode(),
            StreamBarButton::AlwaysOnTop => self.toggle_always_on_top(),
            StreamBarButton::Disconnect => {
                self.release_mouse_capture();
                self.reset_remote_inputs();
                self.running.store(false, Ordering::Relaxed);
            }
        }
    }

    fn hit_test_top(&self, pos: winit::dpi::PhysicalPosition<f64>) -> Option<TopBarHit> {
        let window = self.window.as_ref()?;
        let size = window.inner_size();
        self.current_dock_state()
            .hit_test_top((size.width, size.height), pos.x, pos.y)
    }

    fn hit_test_dock(&self, pos: winit::dpi::PhysicalPosition<f64>) -> Option<DockButton> {
        let window = self.window.as_ref()?;
        let size = window.inner_size();
        self.current_dock_state()
            .hit_test((size.width, size.height), pos.x, pos.y)
    }

    fn send_phone_action(&mut self, action: control::PhoneAction) {
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::PhoneControl { v: 1, action }),
        );
    }

    fn toggle_phone_screen_power(&mut self) {
        self.phone_screen_off = !self.phone_screen_off;
        let action = if self.phone_screen_off {
            control::PhoneAction::ScreenOff
        } else {
            control::PhoneAction::ScreenOn
        };
        self.send_phone_action(action);
        self.dock_dirty = true;
        self.show_hud_toast(
            if self.phone_screen_off {
                "息屏控机：已关闭手机屏幕"
            } else {
                "已点亮手机屏幕"
            },
            HudTone::Success,
            2200,
            None,
        );
        if let Some(window) = &self.window {
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }
    }

    fn toggle_always_on_top(&mut self) {
        self.always_on_top = !self.always_on_top;
        self.dock_dirty = true;
        #[cfg(target_os = "linux")]
        let handled_by_niri = if self.is_android_host && self.niri.is_enabled() {
            self.niri.set_floating_mode(
                self.always_on_top,
                self.dims,
                crate::niri::PHONE_CHROME_LOGICAL_PX,
            );
            true
        } else {
            false
        };
        #[cfg(not(target_os = "linux"))]
        let handled_by_niri = false;

        if let Some(window) = &self.window {
            if !handled_by_niri {
                let level = if self.always_on_top {
                    winit::window::WindowLevel::AlwaysOnTop
                } else {
                    winit::window::WindowLevel::Normal
                };
                window.set_window_level(level);
            }
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }
        let msg = if self.always_on_top {
            if self.fullscreen {
                "已开启窗口置顶（退出全屏后保持最前）"
            } else {
                "窗口置顶：已开启"
            }
        } else {
            "窗口置顶：已取消"
        };
        self.show_hud_toast(
            msg,
            if self.always_on_top {
                HudTone::Success
            } else {
                HudTone::Info
            },
            2200,
            (!self.is_android_host).then_some(StreamBarButton::AlwaysOnTop),
        );
    }

    fn activate_dock_button(&mut self, btn: DockButton) {
        match btn {
            DockButton::Back => self.send_phone_action(control::PhoneAction::Back),
            DockButton::Recents => self.send_phone_action(control::PhoneAction::Recents),
            DockButton::Home => self.send_phone_action(control::PhoneAction::Home),
            DockButton::ScreenOff => self.toggle_phone_screen_power(),
            DockButton::Rotate => {
                self.send_phone_action(control::PhoneAction::Rotate);
                self.show_hud_toast("正在切换手机屏幕方向…", HudTone::Info, 1800, None);
            }
            DockButton::AlwaysOnTop => self.toggle_always_on_top(),
            DockButton::AppPanel => self.toggle_phone_panel(PhonePanelMode::Apps),
            DockButton::Settings => self.toggle_phone_panel(PhonePanelMode::Settings),
        }
    }

    fn current_phone_panel_state(&self) -> Option<PhonePanelState> {
        let mode = self.phone_panel_mode?;
        if !self.is_android_host || self.fullscreen {
            return None;
        }
        let window = self.window.as_ref()?;
        let sz = window.inner_size();
        if sz.width == 0 || sz.height == 0 {
            return None;
        }
        let scale_pct = (window.scale_factor().clamp(1.0, 3.0) * 100.0).round() as u16;
        let dock = self.current_dock_state();
        let top_inset_px = dock.effective_top_height(sz.height);
        let bottom_inset_px = dock.effective_height(sz.height);
        let audio_mode_idx = match self.shared.lock().unwrap().audio_mode {
            control::AudioMode::Viewer => 0,
            control::AudioMode::Host => 1,
            control::AudioMode::Both => 2,
        };
        let (apps, sessions, apps_loading, apps_error, launching_pkg) = {
            let d = self.phone_apps_data.lock().unwrap();
            (
                d.apps.clone(),
                d.sessions.clone(),
                d.loading,
                d.error.clone(),
                d.launching_pkg.clone(),
            )
        };
        Some(PhonePanelState {
            mode,
            scale_pct,
            top_inset_px,
            bottom_inset_px,
            hovered: self.phone_panel_hovered,
            pressed: self.phone_panel_pressed,
            apps,
            sessions,
            query: self.phone_panel_query.clone(),
            show_system: self.phone_panel_show_system,
            apps_loading,
            apps_error,
            launching_pkg,
            scroll_px: self.phone_panel_scroll,
            dims: self.dims,
            target_fps: self.target_fps,
            target_bitrate_mbps: (self.target_bitrate + 500_000) / 1_000_000,
            audio_mode_idx,
            fit_mode: self.fit_mode,
            show_perf_hud: self.show_perf_hud,
            always_on_top: self.always_on_top,
            screen_off: self.phone_screen_off,
        })
    }

    fn hit_test_phone_panel(
        &self,
        pos: winit::dpi::PhysicalPosition<f64>,
    ) -> Option<PhonePanelHit> {
        let window = self.window.as_ref()?;
        let sz = window.inner_size();
        let st = self.current_phone_panel_state()?;
        st.hit_test((sz.width, sz.height), pos.x, pos.y)
    }

    fn toggle_phone_panel(&mut self, mode: PhonePanelMode) {
        if !self.is_android_host || self.fullscreen {
            return;
        }
        if self.phone_panel_mode == Some(mode) {
            self.close_phone_panel();
            return;
        }
        self.phone_panel_mode = Some(mode);
        self.phone_panel_hovered = None;
        self.phone_panel_pressed = None;
        self.phone_panel_scroll = 0;
        self.dock_dirty = true;
        if mode == PhonePanelMode::Apps {
            self.fetch_phone_apps_async();
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn close_phone_panel(&mut self) {
        if self.phone_panel_mode.is_none() {
            return;
        }
        self.phone_panel_mode = None;
        self.phone_panel_hovered = None;
        self.phone_panel_pressed = None;
        self.dock_dirty = true;
        if let Some(pos) = self.last_cursor_pos {
            self.update_pointer_from_pos(pos, false);
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn fetch_phone_apps_async(&mut self) {
        if !self.is_android_host {
            return;
        }
        {
            let mut d = self.phone_apps_data.lock().unwrap();
            if d.loading {
                return;
            }
            d.loading = true;
            d.error = None;
        }
        self.dock_dirty = true;
        if let Some(window) = &self.window {
            window.request_redraw();
        }
        let rpc_addr = std::net::SocketAddr::new(self.host.ip(), 5556);
        let data = Arc::clone(&self.phone_apps_data);
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("moradesk-list-apps".into())
            .spawn(move || {
                let apps_res = session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    r#"{"cmd":"list_apps"}"#,
                    Duration::from_secs(8),
                )
                .map_err(|e| format!("{e}"))
                .and_then(|raw| parse_phone_apps_json(&raw));

                let sessions_res = session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    r#"{"cmd":"virtual.list"}"#,
                    Duration::from_secs(4),
                )
                .ok()
                .map(|raw| parse_phone_sessions_json(&raw));

                {
                    let mut d = data.lock().unwrap();
                    d.loading = false;
                    d.loaded_once = true;
                    match apps_res {
                        Ok(apps) => {
                            d.apps = apps;
                            d.error = None;
                        }
                        Err(err) => {
                            d.error = Some(err);
                        }
                    }
                    if let Some(sessions) = sessions_res {
                        d.sessions = sessions;
                    }
                }
                if let Some(p) = &proxy {
                    let _ = p.send_event(());
                }
            });
    }

    fn launch_phone_app_in_window(&mut self, pkg: String, fallback_label: String) {
        if !self.is_android_host || pkg.is_empty() {
            return;
        }
        {
            let mut d = self.phone_apps_data.lock().unwrap();
            if d.launching_pkg.is_some() {
                drop(d);
                self.show_hud_toast("正在启动上一款应用，请稍候…", HudTone::Warn, 1800, None);
                return;
            }
            d.launching_pkg = Some(pkg.clone());
        }
        {
            let mut ft = self.file_transfer.lock().unwrap();
            ft.banner = Some(format!("正在小窗启动 {fallback_label}…"));
            ft.banner_until = Some(Instant::now() + Duration::from_secs(8));
        }
        self.dock_dirty = true;
        if let Some(window) = &self.window {
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }

        let ip = self.host.ip();
        let rpc_addr = std::net::SocketAddr::new(ip, 5556);
        let data = Arc::clone(&self.phone_apps_data);
        let ft_state = Arc::clone(&self.file_transfer);
        let proxy = self.proxy.clone();
        let req_json = serde_json::json!({
            "cmd": "open_app",
            "pkg": pkg,
        })
        .to_string();

        let _ = std::thread::Builder::new()
            .name("moradesk-open-app".into())
            .spawn(move || {
                let msg_banner = match session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    &req_json,
                    Duration::from_secs(10),
                ) {
                    Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
                        Ok(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => {
                            let port = v
                                .get("port")
                                .and_then(|p| p.as_u64())
                                .and_then(|p| u16::try_from(p).ok())
                                .unwrap_or(0);
                            if port == 0 {
                                "✗ 应用小窗返回端口无效".to_string()
                            } else {
                                let label = v
                                    .get("label")
                                    .and_then(|s| s.as_str())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or(&fallback_label);
                                let reused =
                                    v.get("reused").and_then(|b| b.as_bool()).unwrap_or(false);
                                match spawn_phone_app_viewer(ip, port, label) {
                                    Ok(()) => {
                                        if reused {
                                            format!("✓ 已打开运行中小窗: {label} (:{port})")
                                        } else {
                                            format!("✓ 已小窗启动: {label} (:{port})")
                                        }
                                    }
                                    Err(e) => format!("✗ 启动独立小窗失败: {e:#}"),
                                }
                            }
                        }
                        Ok(v) => {
                            let err = v
                                .get("error")
                                .and_then(|s| s.as_str())
                                .unwrap_or("启动应用小窗失败");
                            format!("✗ {err}")
                        }
                        Err(e) => format!("✗ 解析响应失败: {e}"),
                    },
                    Err(e) => format!("✗ {e}"),
                };

                let refreshed_sessions = session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    r#"{"cmd":"virtual.list"}"#,
                    Duration::from_secs(4),
                )
                .ok()
                .map(|raw| parse_phone_sessions_json(&raw));

                {
                    let mut d = data.lock().unwrap();
                    d.launching_pkg = None;
                    if let Some(sessions) = refreshed_sessions {
                        d.sessions = sessions;
                    }
                }
                {
                    let mut ft = ft_state.lock().unwrap();
                    ft.banner = Some(msg_banner);
                    ft.banner_until = Some(Instant::now() + Duration::from_secs(4));
                }
                if let Some(p) = &proxy {
                    let _ = p.send_event(());
                }
            });
    }

    fn close_phone_virtual_session(&mut self, display_id: i32, pkg: String, label: String) {
        if !self.is_android_host {
            return;
        }
        {
            let mut ft = self.file_transfer.lock().unwrap();
            ft.banner = Some(format!("正在关闭小窗 {label}…"));
            ft.banner_until = Some(Instant::now() + Duration::from_secs(4));
        }
        self.dock_dirty = true;
        if let Some(window) = &self.window {
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }
        let rpc_addr = std::net::SocketAddr::new(self.host.ip(), 5556);
        let data = Arc::clone(&self.phone_apps_data);
        let ft_state = Arc::clone(&self.file_transfer);
        let proxy = self.proxy.clone();
        let req_json = serde_json::json!({
            "cmd": "virtual.close",
            "displayId": display_id,
            "pkg": pkg,
        })
        .to_string();

        let _ = std::thread::Builder::new()
            .name("moradesk-close-vdisp".into())
            .spawn(move || {
                let msg_banner = match session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    &req_json,
                    Duration::from_secs(6),
                ) {
                    Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
                        Ok(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => {
                            format!("✓ 已关闭虚拟小窗: {label}")
                        }
                        Ok(v) => {
                            let err = v
                                .get("error")
                                .and_then(|s| s.as_str())
                                .unwrap_or("关闭小窗失败");
                            format!("✗ {err}")
                        }
                        Err(e) => format!("✗ 解析响应失败: {e}"),
                    },
                    Err(e) => format!("✗ {e}"),
                };

                let refreshed_sessions = session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    r#"{"cmd":"virtual.list"}"#,
                    Duration::from_secs(4),
                )
                .ok()
                .map(|raw| parse_phone_sessions_json(&raw));

                if let Some(sessions) = refreshed_sessions {
                    data.lock().unwrap().sessions = sessions;
                }
                {
                    let mut ft = ft_state.lock().unwrap();
                    ft.banner = Some(msg_banner);
                    ft.banner_until = Some(Instant::now() + Duration::from_secs(3));
                }
                if let Some(p) = &proxy {
                    let _ = p.send_event(());
                }
            });
    }

    fn activate_phone_panel_hit(&mut self, hit: PhonePanelHit) {
        match hit {
            PhonePanelHit::Background | PhonePanelHit::SearchBox => {}
            PhonePanelHit::Close => self.close_phone_panel(),
            PhonePanelHit::DetachTopApp => {
                self.close_phone_panel();
                self.split_foreground_app_window();
            }
            PhonePanelHit::RefreshApps => self.fetch_phone_apps_async(),
            PhonePanelHit::ClearSearch => {
                if !self.phone_panel_query.is_empty() {
                    self.phone_panel_query.clear();
                    self.phone_panel_scroll = 0;
                    self.dock_dirty = true;
                }
            }
            PhonePanelHit::ToggleSystemApps => {
                self.phone_panel_show_system = !self.phone_panel_show_system;
                self.phone_panel_scroll = 0;
                self.dock_dirty = true;
            }
            PhonePanelHit::OpenSession(idx) => {
                let target = self
                    .phone_apps_data
                    .lock()
                    .unwrap()
                    .sessions
                    .get(idx)
                    .cloned();
                if let Some(sess) = target {
                    let ip = self.host.ip();
                    match spawn_phone_app_viewer(ip, sess.port, &sess.label) {
                        Ok(()) => self.show_hud_toast(
                            format!("✓ 已打开小窗: {} (:{})", sess.label, sess.port),
                            HudTone::Success,
                            2400,
                            None,
                        ),
                        Err(e) => self.show_hud_toast(
                            format!("✗ 打开小窗失败: {e:#}"),
                            HudTone::Warn,
                            2600,
                            None,
                        ),
                    }
                }
            }
            PhonePanelHit::CloseSession(idx) => {
                let target = self
                    .phone_apps_data
                    .lock()
                    .unwrap()
                    .sessions
                    .get(idx)
                    .cloned();
                if let Some(sess) = target {
                    self.close_phone_virtual_session(sess.display_id, sess.pkg, sess.label);
                }
            }
            PhonePanelHit::LaunchApp(filtered_idx) => {
                let target = self.current_phone_panel_state().and_then(|st| {
                    let &app_idx = st.filtered_app_indices().get(filtered_idx)?;
                    st.apps.get(app_idx).cloned()
                });
                if let Some(app) = target {
                    self.launch_phone_app_in_window(app.pkg, app.label);
                }
            }
            PhonePanelHit::SetFps(fps) => self.set_remote_fps(fps),
            PhonePanelHit::SetBitrateMbps(mbps) => self.set_remote_bitrate_mbps(mbps),
            PhonePanelHit::SetAudioMode(idx) => {
                let mode = match idx {
                    0 => control::AudioMode::Viewer,
                    1 => control::AudioMode::Host,
                    _ => control::AudioMode::Both,
                };
                self.set_audio_mode(mode);
            }
            PhonePanelHit::SetFitMode(mode) => self.set_fit_mode_direct(mode),
            PhonePanelHit::TogglePerfHud => self.toggle_perf_hud(),
            PhonePanelHit::ToggleAlwaysOnTop => self.toggle_always_on_top(),
            PhonePanelHit::ToggleScreenOff => self.toggle_phone_screen_power(),
            PhonePanelHit::OpenAndroidSettings => {
                self.close_phone_panel();
                self.launch_phone_app_in_window(
                    "com.android.settings".to_string(),
                    "手机设置".to_string(),
                );
            }
            PhonePanelHit::OpenAppsPanel => {
                self.phone_panel_mode = Some(PhonePanelMode::Apps);
                self.phone_panel_hovered = None;
                self.phone_panel_pressed = None;
                self.phone_panel_scroll = 0;
                self.dock_dirty = true;
                self.fetch_phone_apps_async();
            }
            PhonePanelHit::ResetInputs => {
                self.reset_remote_inputs();
                self.show_hud_toast("已重置远端键鼠状态", HudTone::Info, 1800, None);
            }
        }
    }

    fn set_remote_fps(&mut self, fps: u32) {
        self.target_fps = fps;
        self.dock_dirty = true;
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SetStreamParams {
                v: 1,
                fps: Some(fps),
                bitrate: None,
                parity: None,
            }),
        );
        self.show_hud_toast(
            format!("远端帧率目标 → {fps} FPS"),
            HudTone::Success,
            2000,
            None,
        );
    }

    fn set_remote_bitrate_mbps(&mut self, mbps: u32) {
        self.target_bitrate = mbps.saturating_mul(1_000_000);
        self.dock_dirty = true;
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SetStreamParams {
                v: 1,
                fps: None,
                bitrate: Some(self.target_bitrate),
                parity: None,
            }),
        );
        self.show_hud_toast(
            format!("远端码率上限 → {mbps} Mbps"),
            HudTone::Success,
            2000,
            None,
        );
    }

    fn set_audio_mode(&mut self, mode: control::AudioMode) {
        {
            let mut s = self.shared.lock().unwrap();
            s.audio_mode = mode;
        }
        self.audio_enabled
            .store(mode.streams_to_viewer(), Ordering::Relaxed);
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SetAudioMode { v: 1, mode }),
        );
        self.show_hud_toast(
            format!("声音模式：{}", mode.label_zh()),
            HudTone::Success,
            2200,
            (!self.is_android_host).then_some(StreamBarButton::AudioMode),
        );
        self.capture_status_changed();
    }

    fn set_fit_mode_direct(&mut self, mode: VideoFitMode) {
        self.fit_mode = mode;
        if let Some(p) = self.presenter.as_mut() {
            p.set_fit_mode(mode);
        }
        self.dock_dirty = true;
        self.show_hud_toast(
            format!("画面比例：{}", mode.label_zh()),
            HudTone::Success,
            2200,
            None,
        );
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn toggle_perf_hud(&mut self) {
        self.show_perf_hud = !self.show_perf_hud;
        self.dock_dirty = true;
        self.show_hud_toast(
            if self.show_perf_hud {
                "标题栏性能指标 HUD：已开启 (F9)"
            } else {
                "标题栏性能指标 HUD：已关闭 (F9)"
            },
            HudTone::Info,
            2000,
            None,
        );
        if let Some(window) = &self.window {
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }
    }

    fn start_file_drop_transfer(&mut self, path: std::path::PathBuf) {
        {
            let mut ft = self.file_transfer.lock().unwrap();
            if ft.in_flight {
                ft.banner = Some("正在传输上一份文件，请稍候…".to_string());
                ft.banner_until = Some(Instant::now() + Duration::from_secs(3));
                if let Some(w) = &self.window {
                    w.set_title(&self.window_title(None));
                }
                return;
            }
            if !path.is_file() {
                ft.banner = Some("暂仅支持拖放单个文件（不支持文件夹）".to_string());
                ft.banner_until = Some(Instant::now() + Duration::from_secs(3));
                if let Some(w) = &self.window {
                    w.set_title(&self.window_title(None));
                }
                return;
            }
            ft.in_flight = true;
            ft.permille = Some(0);
            ft.banner = Some("正在发送文件到手机 Download/MoraLink…".to_string());
            ft.banner_until = None;
        }
        self.dock_dirty = true;
        if let Some(w) = &self.window {
            w.set_title(&self.window_title(None));
            w.request_redraw();
        }
        let peer = if self.is_android_host {
            std::net::SocketAddr::new(self.host.ip(), 5556)
        } else {
            self.host
        };
        let state = Arc::clone(&self.file_transfer);
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("moradesk-fsend".into())
            .spawn(move || {
                let mut last_pm = 0u16;
                let res = session::file_transfer::send_file_blocking(peer, &path, |sent, total| {
                    let pm = if total == 0 {
                        1000
                    } else {
                        ((sent.saturating_mul(1000)) / total).min(1000) as u16
                    };
                    if pm >= last_pm.saturating_add(15) || pm == 1000 {
                        last_pm = pm;
                        let mut ft = state.lock().unwrap();
                        ft.permille = Some(pm);
                        ft.banner = Some(format!(
                            "传输至手机 {}%…",
                            (u32::from(pm) * 100) / 1000
                        ));
                        drop(ft);
                        if let Some(p) = &proxy {
                            let _ = p.send_event(());
                        }
                    }
                });
                let mut ft = state.lock().unwrap();
                ft.in_flight = false;
                ft.permille = None;
                match res {
                    Ok(saved_name) => {
                        ft.banner = Some(format!("✓ 已发送至手机 Download/MoraLink/{saved_name}"));
                    }
                    Err(e) => {
                        ft.banner = Some(format!("✗ 文件发送失败: {e}"));
                    }
                }
                ft.banner_until = Some(Instant::now() + Duration::from_secs(4));
                drop(ft);
                if let Some(p) = &proxy {
                    let _ = p.send_event(());
                }
            });
    }

    fn split_foreground_app_window(&mut self) {
        if !self.is_android_host || self.split_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let mut ft = self.file_transfer.lock().unwrap();
            ft.banner = Some("正在提取前台应用为独立妙享小窗…".to_string());
            ft.banner_until = Some(Instant::now() + Duration::from_secs(6));
        }
        self.dock_dirty = true;
        if let Some(w) = &self.window {
            w.set_title(&self.window_title(None));
            w.request_redraw();
        }

        let ip = self.host.ip();
        let rpc_addr = std::net::SocketAddr::new(ip, 5556);
        let in_flight = Arc::clone(&self.split_in_flight);
        let apps_data = Arc::clone(&self.phone_apps_data);
        let ft_state = Arc::clone(&self.file_transfer);
        let proxy = self.proxy.clone();
        let _ = std::thread::Builder::new()
            .name("moradesk-split-app".into())
            .spawn(move || {
                let msg_banner = match session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    r#"{"cmd":"detach_top_app"}"#,
                    Duration::from_secs(6),
                ) {
                    Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
                        Ok(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => {
                            let port = v
                                .get("port")
                                .and_then(|p| p.as_u64())
                                .and_then(|p| u16::try_from(p).ok())
                                .unwrap_or(0);
                            if port == 0 {
                                "✗ 应用小窗返回端口无效".to_string()
                            } else {
                                let label = v
                                    .get("label")
                                    .and_then(|s| s.as_str())
                                    .filter(|s| !s.is_empty())
                                    .unwrap_or("独立应用");
                                match spawn_phone_app_viewer(ip, port, label) {
                                    Ok(()) => format!("✓ 已分身独立小窗: {label} (:{port})"),
                                    Err(e) => format!("✗ 启动独立小窗失败: {e:#}"),
                                }
                            }
                        }
                        Ok(v) => {
                            let err = v
                                .get("error")
                                .and_then(|s| s.as_str())
                                .unwrap_or("分身命令执行失败");
                            format!("✗ {err}")
                        }
                        Err(e) => format!("✗ 解析响应失败: {e}"),
                    },
                    Err(e) => format!("✗ {e}"),
                };

                if let Ok(raw) = session::file_transfer::send_rpc_blocking(
                    rpc_addr,
                    r#"{"cmd":"virtual.list"}"#,
                    Duration::from_secs(4),
                ) {
                    apps_data.lock().unwrap().sessions = parse_phone_sessions_json(&raw);
                }

                {
                    let mut ft = ft_state.lock().unwrap();
                    ft.banner = Some(msg_banner);
                    ft.banner_until = Some(Instant::now() + Duration::from_secs(4));
                }
                in_flight.store(false, Ordering::Release);
                if let Some(p) = &proxy {
                    let _ = p.send_event(());
                }
            });
    }

    fn mouse_hint(&self) -> &'static str {
        match (self.mouse.captured(), self.keyboard_capture.is_captured()) {
            (true, true) => "mouse: relative | 键盘已捕获 (双击Win退出)",
            (true, false) => "mouse: relative | 键盘未捕获 (点击画面捕获)",
            (false, true) => "键盘已捕获 · 双击 Win 退出焦点 | Ctrl+Alt+M 锁鼠",
            (false, false) => "键盘未捕获 · 点击画面进入焦点 | Ctrl+Alt+M 锁鼠",
        }
    }

    fn enter_keyboard_capture(&mut self, from_click: bool) {
        let changed = self.keyboard_capture.enter_capture();
        if let Some(grab) = &mut self.keyboard_grab {
            grab.set_enabled(true);
        }
        self.dock_dirty = true;
        if let Some(window) = &self.window {
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }
        if changed {
            let msg = if from_click {
                "已捕获键盘焦点 · 双击 Win 退出"
            } else {
                "键盘已捕获 · 双击 Win 退出焦点"
            };
            self.show_hud_toast(msg, HudTone::Success, 2400, None);
        }
    }

    fn exit_keyboard_capture(&mut self, notify_user: bool) {
        self.keyboard_capture.exit_capture();
        if let Some(grab) = &mut self.keyboard_grab {
            grab.set_enabled(false);
        }
        self.swallow_activate_button = None;
        if notify_user {
            self.release_mouse_capture();
            self.reset_remote_inputs();
            self.show_hud_toast("已退出键盘焦点 · 点击画面重新捕获", HudTone::Warn, 2600, None);
        } else {
            self.dock_dirty = true;
        }
        if let Some(window) = &self.window {
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }
    }

    fn emit_remote_key_events(
        &mut self,
        events: &[(u16, bool)],
        allow_repeat: bool,
        code: Option<winit::keyboard::KeyCode>,
    ) {
        for &(scan_code, pressed) in events {
            if pressed {
                let first_press = self.keys_down.insert(scan_code);
                let do_repeat = !first_press
                    && allow_repeat
                    && self.is_android_host
                    && code.is_some_and(is_android_repeatable_key);
                if first_press || do_repeat {
                    self.send_input(wire::input::InputEvent::Key {
                        scan_code,
                        pressed: true,
                    });
                }
            } else if self.keys_down.remove(&scan_code) {
                self.send_input(wire::input::InputEvent::Key {
                    scan_code,
                    pressed: false,
                });
            }
        }
    }

    fn handle_remote_key(
        &mut self,
        code: winit::keyboard::KeyCode,
        explicit_scan_code: Option<u16>,
        state: winit::event::ElementState,
        repeat: bool,
        is_synthetic: bool,
        logical_key: Option<&winit::keyboard::Key>,
    ) {
        if !self.keyboard_capture.is_captured() {
            return;
        }
        let Some(scan_code) = explicit_scan_code.or_else(|| windows_scan_code(code)) else {
            return;
        };
        let mods = self.mouse.modifiers();
        if state == winit::event::ElementState::Pressed {
            if let Some(lk) = logical_key {
                let has_shortcut_mod = mods.control_key() || mods.alt_key() || mods.super_key();
                if self.ime_guard.should_suppress_key_press(
                    self.is_android_host,
                    code,
                    lk,
                    is_synthetic,
                    has_shortcut_mod,
                    Instant::now(),
                ) {
                    return;
                }
            }
        }
        let other_keys_or_mods_held = mods.shift_key()
            || mods.control_key()
            || mods.alt_key()
            || !self.keys_down.is_empty();
        match self.keyboard_capture.on_key_event(
            code,
            scan_code,
            state,
            repeat,
            other_keys_or_mods_held,
            Instant::now(),
        ) {
            crate::keyboard_capture::KeyboardCaptureAction::Ignore => {}
            crate::keyboard_capture::KeyboardCaptureAction::ExitCapture => {
                self.exit_keyboard_capture(true);
            }
            crate::keyboard_capture::KeyboardCaptureAction::Emit(events) => {
                self.emit_remote_key_events(&events, repeat, Some(code));
            }
        }
    }

    fn drain_grabbed_keys(&mut self) {
        let events = if let Some(grab) = &mut self.keyboard_grab {
            grab.drain_events()
        } else {
            Vec::new()
        };
        for ev in events {
            let state = if ev.pressed {
                winit::event::ElementState::Pressed
            } else {
                winit::event::ElementState::Released
            };
            self.handle_remote_key(
                ev.code,
                Some(ev.scan_code),
                state,
                ev.repeat,
                false,
                None,
            );
        }
    }

    fn poll_keyboard_capture_timers(&mut self, now: Instant) {
        let events = self.keyboard_capture.poll_timer(now);
        if !events.is_empty() {
            self.emit_remote_key_events(&events, false, None);
        }
    }

    fn window_title(&self, stats: Option<(f64, u64, u64, u64)>) -> String {
        let (disp, audio_mode) = {
            let s = self.shared.lock().unwrap();
            (s.active_display.clone(), s.audio_mode)
        };
        let clean_disp = disp.filter(|d| !d.eq_ignore_ascii_case("Android"));
        let host_label = match &self.window_title {
            Some(custom) => match clean_disp {
                Some(d) => format!("{custom} [{d}]"),
                None => custom.clone(),
            },
            None => match clean_disp {
                Some(d) => format!("MoraLink → {} [{d}]", self.host),
                None => format!("MoraLink → {}", self.host),
            },
        };
        let ft_banner = self.file_transfer.lock().unwrap().banner.clone();
        if self.is_android_host && !self.show_perf_hud {
            let mut tags = Vec::new();
            if self.phone_screen_off {
                tags.push("息屏控机");
            }
            if self.always_on_top {
                tags.push("置顶");
            }
            if !self.keyboard_capture.is_captured() && self.mouse.focused() {
                tags.push("键盘未捕获");
            }
            if let Some(btn) = self.dock_hovered {
                return format!("{host_label} · {}", btn.label_zh());
            }
            if let Some(hit) = self.top_hovered {
                let label = match hit {
                    TopBarHit::SplitApp => "独立小窗打开前台应用 (Ctrl+Alt+N)",
                    TopBarHit::Drag => "拖动妙享浮窗",
                    TopBarHit::Close => "关闭连接",
                };
                return format!("{host_label} · {label}");
            }
            if let Some(msg) = ft_banner {
                return format!("{host_label} · {msg}");
            }
            let base = if tags.is_empty() {
                format!("{host_label} · 可拖入文件传手机 · F9显示指标")
            } else {
                format!("{host_label} · [{}]", tags.join("/"))
            };
            return base;
        }
        let control_hint = if self.is_android_host {
            "右键/Esc:返回 · Ctrl+Alt+N:应用分身 · Ctrl+Alt+O:息屏 · Ctrl+Alt+T:置顶"
        } else {
            if let Some(btn) = self.stream_bar_hovered {
                return match btn {
                    StreamBarButton::AudioMode => format!(
                        "{host_label} · 声音：{} · 点击切换 (Ctrl+Alt+A)",
                        audio_mode.label_zh()
                    ),
                    _ => format!("{host_label} · {}", btn.label_zh()),
                };
            }
            self.mouse_hint()
        };
        let title = match stats {
            Some((fps, e2e, dec, fec)) => format!(
                "{host_label} | {fps:.1} fps | e2e P95 {e2e} µs | dec {dec} µs | fec {fec} | {control_hint} | {} (Ctrl+Alt+A)",
                audio_mode.label_zh(),
            ),
            None => format!(
                "{host_label} | {control_hint} | {} (Ctrl+Alt+A)",
                audio_mode.label_zh(),
            ),
        };
        if let Some(msg) = ft_banner {
            format!("{title} · {msg}")
        } else {
            title
        }
    }

    fn sync_shared(&mut self) {
        let (dims, shape, is_android) = {
            let s = self.shared.lock().unwrap();
            (s.dims, s.cursor, s.is_android)
        };
        let dims_changed = dims != self.dims;
        self.dims = dims;
        let android_just_detected = is_android && !self.is_android_host;
        if is_android {
            self.is_android_host = true;
            self.auto_resolution = false;
            self.pending_auto_res = None;
            if android_just_detected {
                self.show_perf_hud = false;
                self.dock_dirty = true;
            }
        }
        let dock_state = self.current_dock_state();
        let stream_bar_state = self.current_stream_bar_state();
        let panel_state = self.current_phone_panel_state();
        let hud_hint = self.current_hud_hint();
        if let Some(pres) = self.presenter.as_mut() {
            if pres.phone_dock() != dock_state {
                pres.set_phone_dock(dock_state);
                self.dock_dirty = true;
            }
            if pres.stream_bar() != stream_bar_state {
                pres.set_stream_bar(stream_bar_state);
                self.dock_dirty = true;
            }
            if pres.phone_panel() != panel_state.as_ref() {
                pres.set_phone_panel(panel_state);
                self.dock_dirty = true;
            }
            if pres.hud_hint() != hud_hint.as_ref() {
                pres.set_hud_hint(hud_hint);
                self.dock_dirty = true;
            }
        }
        if let Some(window) = &self.window {
            #[cfg(target_os = "linux")]
            if self.niri.take_unlock_bounds() {
                window.set_min_inner_size(Some(winit::dpi::LogicalSize::new(240u32, 360u32)));
                window.set_max_inner_size::<winit::dpi::LogicalSize<u32>>(None);
            }
            if self.is_android_host && !self.ime_allowed_applied {
                window.set_ime_allowed(true);
                self.ime_allowed_applied = true;
            }
            let monitor_size = || {
                window
                    .current_monitor()
                    .or_else(|| window.available_monitors().next())
                    .map(|m| m.size())
                    .unwrap_or_else(|| winit::dpi::PhysicalSize::new(1920, 1080))
            };
            let target_top = self.active_top_bar_height();
            let target_dock = self.active_dock_height();
            if self.is_android_host && self.fullscreen && !self.user_toggled_fullscreen {
                self.fullscreen = false;
                window.set_fullscreen(None);
                let target =
                    fit_window_size_with_insets(monitor_size(), self.dims, target_top, target_dock);
                let _ = window.request_inner_size(target);
                window.request_redraw();
            } else if should_auto_resize_window_on_dims_change(
                self.is_android_host,
                self.fullscreen,
                dims_changed,
                android_just_detected,
            ) {
                #[cfg(target_os = "linux")]
                let resized_by_niri = if self.is_android_host
                    && self.niri.is_enabled()
                    && self.niri.is_floating()
                {
                    if let Some((lw, lh)) = self
                        .niri
                        .resize_floating(self.dims, crate::niri::PHONE_CHROME_LOGICAL_PX)
                    {
                        let _ = window.request_inner_size(winit::dpi::LogicalSize::new(lw, lh));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                #[cfg(not(target_os = "linux"))]
                let resized_by_niri = false;

                if !resized_by_niri {
                    self.pending_phone_snap = None;
                    let target = fit_window_size_with_insets(
                        monitor_size(),
                        self.dims,
                        target_top,
                        target_dock,
                    );
                    let _ = window.request_inner_size(target);
                }
                window.request_redraw();
            } else if self.dock_dirty {
                window.request_redraw();
            }
            if android_just_detected || dims_changed || self.dock_dirty {
                window.set_title(&self.window_title(None));
            }
        }
        if self.top_hovered.is_none()
            && self.dock_hovered.is_none()
            && self.stream_bar_hovered.is_none()
            && self.phone_panel_mode.is_none()
        {
            self.apply_remote_cursor(shape);
        }
    }

    fn apply_local_cursor(&mut self, icon: winit::window::CursorIcon) {
        if self.mouse.captured() {
            return;
        }
        if let Some(window) = &self.window {
            window.set_cursor_visible(true);
            window.set_cursor(icon);
        }
        self.cursor_applied = None;
    }

    fn apply_remote_cursor(&mut self, shape: CursorShape) {
        if self.mouse.captured() {
            self.cursor_applied = None;
            return;
        }
        let target = (self.pointer_in_video, shape);
        if self.cursor_applied == Some(target) {
            return;
        }
        let Some(window) = &self.window else {
            return;
        };
        if !self.pointer_in_video {
            window.set_cursor_visible(true);
            window.set_cursor(winit::window::CursorIcon::Default);
        } else if let Some(icon) = to_winit_cursor(shape) {
            window.set_cursor_visible(true);
            window.set_cursor(icon);
        } else {
            window.set_cursor_visible(false);
        }
        self.cursor_applied = Some(target);
    }

    fn cycle_remote_display(&mut self) {
        self.reset_remote_inputs();
        self.last_requested_res = None;
        self.sync_shared();
        let (next_name, toast_msg, toast_tone, should_send) = {
            let s = self.shared.lock().unwrap();
            if s.displays.len() > 1 {
                let cur = s.active_display.as_deref();
                let next_idx = cur
                    .and_then(|a| {
                        s.displays
                            .iter()
                            .position(|d| d.name.eq_ignore_ascii_case(a))
                    })
                    .map(|i| (i + 1) % s.displays.len())
                    .unwrap_or(0);
                let target = s.displays[next_idx].name.clone();
                let msg = format!(
                    "正在切换显示器 → {} ({}/{})",
                    target,
                    next_idx + 1,
                    s.displays.len()
                );
                (target, msg, HudTone::Info, true)
            } else if s.displays.len() == 1 {
                let only = s.displays[0].name.clone();
                (
                    only.clone(),
                    format!("远端仅有 1 个显示器（{only}），无需切换"),
                    HudTone::Warn,
                    false,
                )
            } else {
                (
                    "next".to_string(),
                    "正在请求切换远端显示器…".to_string(),
                    HudTone::Info,
                    true,
                )
            }
        };
        self.show_hud_toast(
            toast_msg,
            toast_tone,
            2400,
            Some(StreamBarButton::CycleDisplay),
        );
        if !should_send {
            return;
        }
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SelectDisplay {
                v: 1,
                name: next_name,
            }),
        );
        if self.should_sync_display_settings() {
            if let Some(w) = &self.window {
                self.pending_auto_res =
                    Some((Instant::now() + Duration::from_millis(350), w.inner_size()));
            }
        }
    }

    fn should_sync_display_settings(&self) -> bool {
        self.auto_resolution || matches!(self.scale_policy, control::ScalePolicy::Fixed(_))
    }

    fn request_window_resolution(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let size = window.inner_size();
        let Some((tw, th)) = align_remote_resolution(size.width, size.height) else {
            self.show_hud_toast(
                "窗口尺寸过小，无法适配远端分辨率",
                HudTone::Warn,
                2200,
                Some(StreamBarButton::FitResolution),
            );
            return;
        };
        let scale = self
            .scale_policy
            .resolve_scale(window_scale_percent(window.scale_factor()));
        let already_matched = (tw, th) == self.dims;
        self.reset_remote_inputs();
        self.last_requested_res = Some((tw, th, scale));
        self.sync_shared();
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SetResolution {
                v: 1,
                w: tw,
                h: th,
                scale,
            }),
        );
        let scale_txt = scale.map(|p| format!(" · 缩放 {p}%")).unwrap_or_default();
        if already_matched {
            self.show_hud_toast(
                format!("已同步窗口分辨率 {tw}×{th}{scale_txt}（当前已匹配）"),
                HudTone::Success,
                2400,
                Some(StreamBarButton::FitResolution),
            );
        } else {
            self.show_hud_toast(
                format!("正在适配远端分辨率 → {tw}×{th}{scale_txt}…"),
                HudTone::Info,
                2600,
                Some(StreamBarButton::FitResolution),
            );
        }
    }

    fn cycle_audio_mode(&mut self) {
        let next_mode = {
            let mut s = self.shared.lock().unwrap();
            let next = s.audio_mode.next();
            s.audio_mode = next;
            next
        };
        self.audio_enabled
            .store(next_mode.streams_to_viewer(), Ordering::Relaxed);
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SetAudioMode {
                v: 1,
                mode: next_mode,
            }),
        );
        println!("声音模式切换：{}（Ctrl+Alt+A）", next_mode.label_zh());
        self.show_hud_toast(
            format!("声音模式：{}", next_mode.label_zh()),
            HudTone::Success,
            2400,
            Some(StreamBarButton::AudioMode),
        );
        self.capture_status_changed();
    }

    fn cycle_fit_mode(&mut self) {
        self.fit_mode = self.fit_mode.next();
        if let Some(p) = self.presenter.as_mut() {
            p.set_fit_mode(self.fit_mode);
        }
        self.dock_dirty = true;
        self.show_hud_toast(
            format!("画面比例：{} (Ctrl+Alt+F)", self.fit_mode.label_zh()),
            HudTone::Success,
            2400,
            None,
        );
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn cycle_remote_bitrate(&mut self) {
        const STEPS_MBPS: &[u32] = &[6, 12, 20, 32, 50];
        let cur_mbps = (self.target_bitrate + 500_000) / 1_000_000;
        let next_mbps = STEPS_MBPS
            .iter()
            .copied()
            .find(|&m| m > cur_mbps)
            .unwrap_or(STEPS_MBPS[0]);
        self.target_bitrate = next_mbps * 1_000_000;
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SetStreamParams {
                v: 1,
                fps: None,
                bitrate: Some(self.target_bitrate),
                parity: None,
            }),
        );
        self.show_hud_toast(
            format!("远端码率上限 → {next_mbps} Mbps (Ctrl+Alt+B)"),
            HudTone::Success,
            2400,
            None,
        );
    }

    fn cycle_remote_fps(&mut self) {
        const STEPS_FPS: &[u32] = &[30, 60, 90, 120, 144];
        let next_fps = STEPS_FPS
            .iter()
            .copied()
            .find(|&f| f > self.target_fps)
            .unwrap_or(STEPS_FPS[0]);
        self.target_fps = next_fps;
        let _ = self.control_tx.send(
            Kind::Control,
            &control::encode(&control::Msg::SetStreamParams {
                v: 1,
                fps: Some(next_fps),
                bitrate: None,
                parity: None,
            }),
        );
        self.show_hud_toast(
            format!("远端帧率目标 → {next_fps} FPS (Ctrl+Alt+P)"),
            HudTone::Success,
            2400,
            None,
        );
    }

    fn capture_status_changed(&mut self) {
        self.dock_dirty = true;
        if self.mouse.captured() {
            self.stream_bar_expanded = false;
            self.stream_bar_hovered = None;
            self.stream_bar_pressed = None;
        }
        if let Some(window) = &self.window {
            window.set_title(&self.window_title(None));
            window.request_redraw();
        }
    }

    fn toggle_mouse_capture(&mut self) {
        use winit::window::CursorGrabMode;

        if self.mouse.captured() {
            self.release_mouse_capture();
            self.reset_remote_inputs();
            self.show_hud_toast("已退出相对鼠标锁定", HudTone::Info, 2000, None);
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        if !self.mouse.focused() {
            window.focus_window();
            self.mouse.set_focused(true);
        }
        // X11 supports Confined; Wayland/Windows may support Locked.
        // Activate relative input and hide the cursor only after a successful grab.
        if let Err(err) = window
            .set_cursor_grab(CursorGrabMode::Locked)
            .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined))
        {
            eprintln!("[input] mouse capture failed: {err}");
            self.show_hud_toast(
                "无法锁定相对鼠标（请先点击画面激活窗口）",
                HudTone::Warn,
                2600,
                Some(StreamBarButton::MouseCapture),
            );
            return;
        }
        window.set_cursor_visible(false);
        self.reset_remote_inputs();
        self.mouse.set_captured(true);
        self.initial_focus_captured = true;
        self.enter_keyboard_capture(false);
        self.cursor_applied = None;
        let _ = self.control_tx.send(
            wire::Kind::Control,
            &control::encode(&control::Msg::SetCaptureCursor {
                v: 1,
                enabled: true,
            }),
        );
        self.show_hud_toast(
            "相对鼠标已锁定 · 按 Ctrl+Alt+M 解锁",
            HudTone::Success,
            2800,
            None,
        );
        self.capture_status_changed();
    }

    fn release_mouse_capture(&mut self) {
        if self.mouse.captured() {
            if let Some(window) = &self.window {
                if let Err(err) = window.set_cursor_grab(winit::window::CursorGrabMode::None) {
                    eprintln!("[input] mouse release failed: {err}");
                }
                window.set_cursor_visible(true);
            }
            let _ = self.control_tx.send(
                wire::Kind::Control,
                &control::encode(&control::Msg::SetCaptureCursor {
                    v: 1,
                    enabled: false,
                }),
            );
        }
        self.mouse.set_captured(false);
        self.cursor_applied = None;
        self.sync_shared();
        self.capture_status_changed();
    }

    fn send_input(&mut self, event: wire::input::InputEvent) {
        if let Err(error) = self.input_tx.send(event) {
            if error.kind() == std::io::ErrorKind::WouldBlock {
                // The dispatcher already reserved Reset. Forget local held
                // state too, so a new press can be sent after recovery.
                self.keys_down.clear();
                self.buttons_down.clear();
                self.pointer_in_video = false;
                self.mouse.set_captured(self.mouse.captured());
                eprintln!("[input] queue full; local held state cleared, remote reset scheduled");
            } else if self.running.swap(false, Ordering::Relaxed) {
                eprintln!("[input] event submission failed: {error}");
            }
        }
    }

    fn update_pointer_from_pos(
        &mut self,
        position: winit::dpi::PhysicalPosition<f64>,
        emit_move: bool,
    ) -> bool {
        let Some(window) = &self.window else {
            self.pointer_in_video = false;
            return false;
        };
        let size = window.inner_size();
        let dock_state = self.current_dock_state();
        let top_h = dock_state.effective_top_height(size.height);
        let dock_h = dock_state.effective_height(size.height);
        let viewport = VideoViewport::fit_with_insets_mode(
            (u32::from(self.dims.0), u32::from(self.dims.1)),
            (size.width, size.height),
            top_h,
            dock_h,
            self.fit_mode,
        );
        // winit CursorMoved and inner_size are both physical pixels.
        let mapped = viewport.and_then(|v| v.pointer(position.x, position.y));
        let prev_in = self.pointer_in_video;
        self.pointer_in_video = mapped.is_some();
        if self.pointer_in_video != prev_in {
            self.sync_shared();
        }
        if emit_move {
            if let Some((x, y)) = mapped {
                self.send_input(wire::input::InputEvent::Pointer { x, y });
            }
        }
        if self.pointer_in_video && self.is_android_host && self.ime_allowed_applied {
            let ix = position.x.round() as i32;
            let iy = position.y.round() as i32;
            let moved_enough = self
                .last_ime_cursor
                .is_none_or(|(px, py)| px.abs_diff(ix) + py.abs_diff(iy) >= 12);
            if moved_enough {
                self.last_ime_cursor = Some((ix, iy));
                if let Some(window) = &self.window {
                    window.set_ime_cursor_area(
                        winit::dpi::PhysicalPosition::new(ix.max(0), iy.max(0)),
                        winit::dpi::PhysicalSize::new(2u32, 24u32),
                    );
                }
            }
        }
        self.pointer_in_video
    }

    fn reset_remote_inputs(&mut self) {
        self.keys_down.clear();
        self.buttons_down.clear();
        self.ime_guard.reset();
        self.pointer_in_video = false;
        self.send_input(wire::input::InputEvent::Reset);
        if !self.mouse.captured() {
            if let Some(pos) = self.last_cursor_pos {
                self.update_pointer_from_pos(pos, false);
            }
        }
    }
}

/// Convert W3C physical `KeyCode` positions into IBM Set-1 scan codes for Windows.
/// E0-prefixed keys use the high byte to distinguish the extended scan code.
fn windows_scan_code(code: winit::keyboard::KeyCode) -> Option<u16> {
    use winit::keyboard::KeyCode::*;

    Some(match code {
        Escape => 0x0001,
        Digit1 => 0x0002,
        Digit2 => 0x0003,
        Digit3 => 0x0004,
        Digit4 => 0x0005,
        Digit5 => 0x0006,
        Digit6 => 0x0007,
        Digit7 => 0x0008,
        Digit8 => 0x0009,
        Digit9 => 0x000a,
        Digit0 => 0x000b,
        Minus => 0x000c,
        Equal => 0x000d,
        Backspace => 0x000e,
        Tab => 0x000f,
        KeyQ => 0x0010,
        KeyW => 0x0011,
        KeyE => 0x0012,
        KeyR => 0x0013,
        KeyT => 0x0014,
        KeyY => 0x0015,
        KeyU => 0x0016,
        KeyI => 0x0017,
        KeyO => 0x0018,
        KeyP => 0x0019,
        BracketLeft => 0x001a,
        BracketRight => 0x001b,
        Enter => 0x001c,
        ControlLeft => 0x001d,
        KeyA => 0x001e,
        KeyS => 0x001f,
        KeyD => 0x0020,
        KeyF => 0x0021,
        KeyG => 0x0022,
        KeyH => 0x0023,
        KeyJ => 0x0024,
        KeyK => 0x0025,
        KeyL => 0x0026,
        Semicolon => 0x0027,
        Quote => 0x0028,
        Backquote => 0x0029,
        ShiftLeft => 0x002a,
        Backslash => 0x002b,
        KeyZ => 0x002c,
        KeyX => 0x002d,
        KeyC => 0x002e,
        KeyV => 0x002f,
        KeyB => 0x0030,
        KeyN => 0x0031,
        KeyM => 0x0032,
        Comma => 0x0033,
        Period => 0x0034,
        Slash => 0x0035,
        ShiftRight => 0x0036,
        NumpadMultiply => 0x0037,
        AltLeft => 0x0038,
        Space => 0x0039,
        CapsLock => 0x003a,
        F1 => 0x003b,
        F2 => 0x003c,
        F3 => 0x003d,
        F4 => 0x003e,
        F5 => 0x003f,
        F6 => 0x0040,
        F7 => 0x0041,
        F8 => 0x0042,
        F9 => 0x0043,
        F10 => 0x0044,
        NumLock => 0x0045,
        ScrollLock => 0x0046,
        Numpad7 => 0x0047,
        Numpad8 => 0x0048,
        Numpad9 => 0x0049,
        NumpadSubtract => 0x004a,
        Numpad4 => 0x004b,
        Numpad5 => 0x004c,
        Numpad6 => 0x004d,
        NumpadAdd => 0x004e,
        Numpad1 => 0x004f,
        Numpad2 => 0x0050,
        Numpad3 => 0x0051,
        Numpad0 => 0x0052,
        NumpadDecimal => 0x0053,
        IntlBackslash => 0x0056,
        F11 => 0x0057,
        F12 => 0x0058,
        ControlRight => 0xe01d,
        AltRight => 0xe038,
        NumpadEnter => 0xe01c,
        NumpadDivide => 0xe035,
        Insert => 0xe052,
        Delete => 0xe053,
        Home => 0xe047,
        End => 0xe04f,
        PageUp => 0xe049,
        PageDown => 0xe051,
        ArrowUp => 0xe048,
        ArrowLeft => 0xe04b,
        ArrowDown => 0xe050,
        ArrowRight => 0xe04d,
        SuperLeft => 0xe05b,
        SuperRight => 0xe05c,
        ContextMenu => 0xe05d,
        PrintScreen => 0xe037,
        _ => return None,
    })
}

#[cfg(test)]
mod presentation_shutdown_tests {
    use super::*;

    fn shutdown(deadline: Option<Instant>) -> PresentationShutdown {
        PresentationShutdown {
            deadline,
            drain_deadline: None,
        }
    }

    #[test]
    fn active_stream_preserves_event_driven_wait_and_duration() {
        let now = Instant::now();
        let running = AtomicBool::new(true);
        for deadline in [None, Some(now + Duration::from_secs(30))] {
            let mut shutdown = shutdown(deadline);
            assert_eq!(
                shutdown.poll(now, &running, false, 1).unwrap(),
                ShutdownAction::Wait(deadline)
            );
            assert!(shutdown.drain_deadline.is_none());
        }
    }

    #[test]
    fn deadline_waits_for_inflight_decode_then_presents_final_frame() {
        let now = Instant::now();
        let running = AtomicBool::new(true);
        let mailbox = PresentationMailbox::default();
        let mut shutdown = shutdown(Some(now));
        assert!(matches!(
            shutdown.poll(now, &running, false, 0).unwrap(),
            ShutdownAction::Wait(Some(_))
        ));
        assert!(!running.load(Ordering::Relaxed));
        // A decode already in progress may publish after the stop request.
        mailbox.push(42u64);
        assert!(matches!(
            shutdown
                .poll(now, &running, true, mailbox.counters().pending_frames)
                .unwrap(),
            ShutdownAction::Redraw(_)
        ));
        assert_eq!(mailbox.take_latest(), Some(42));
        assert_eq!(
            shutdown
                .poll(now, &running, true, mailbox.counters().pending_frames)
                .unwrap(),
            ShutdownAction::Exit
        );
    }

    #[test]
    fn receive_completion_still_drains_pending_frames() {
        let now = Instant::now();
        let running = AtomicBool::new(false);
        let mut shutdown = shutdown(None);
        assert!(matches!(
            shutdown.poll(now, &running, true, 1).unwrap(),
            ShutdownAction::Redraw(_)
        ));
        assert_eq!(
            shutdown.poll(now, &running, true, 0).unwrap(),
            ShutdownAction::Exit
        );
    }

    #[test]
    fn shutdown_has_a_bounded_drain_and_does_not_report_success_on_timeout() {
        for (done, pending) in [(false, 0), (true, 1)] {
            let now = Instant::now();
            let running = AtomicBool::new(false);
            let mut shutdown = shutdown(None);
            assert_ne!(
                shutdown.poll(now, &running, done, pending).unwrap(),
                ShutdownAction::Exit
            );
            assert!(shutdown
                .poll(now + Duration::from_secs(2), &running, done, pending)
                .is_err());
        }
    }
}

#[cfg(test)]
mod input_mapping_tests {
    use super::windows_scan_code;
    use winit::keyboard::KeyCode;

    #[test]
    fn maps_game_keys_and_extended_navigation_keys_to_windows_scan_codes() {
        assert_eq!(windows_scan_code(KeyCode::KeyW), Some(0x0011));
        assert_eq!(windows_scan_code(KeyCode::KeyA), Some(0x001e));
        assert_eq!(windows_scan_code(KeyCode::ArrowUp), Some(0xe048));
        assert_eq!(windows_scan_code(KeyCode::ControlRight), Some(0xe01d));
        assert_eq!(windows_scan_code(KeyCode::Fn), None);
    }

    #[test]
    fn desktop_dims_change_never_shrinks_user_window_but_android_rotation_does() {
        use super::should_auto_resize_window_on_dims_change;
        assert!(!should_auto_resize_window_on_dims_change(false, false, true, false));
        assert!(!should_auto_resize_window_on_dims_change(false, true, true, false));
        assert!(should_auto_resize_window_on_dims_change(true, false, true, false));
        assert!(should_auto_resize_window_on_dims_change(true, false, false, true));
        assert!(!should_auto_resize_window_on_dims_change(true, true, true, false));
    }

    #[test]
    fn phone_window_aspect_snap_and_repeatable_keys() {
        use super::{compute_phone_snap_size, is_android_repeatable_key};
        // 1080x2400 portrait stream with 44px dock: dragged too wide (600x844) -> snaps to ~360x844
        let snapped = compute_phone_snap_size((600, 844), (1080, 2400), 0, 44, (1920, 1080));
        assert_eq!(snapped, Some((360, 844)));
        // Already snapped within ±6px -> None (no resize loop)
        assert_eq!(
            compute_phone_snap_size((362, 844), (1080, 2400), 0, 44, (1920, 1080)),
            None
        );
        // Repeatable edit/nav keys allowed, system/global keys not repeated
        assert!(is_android_repeatable_key(KeyCode::Backspace));
        assert!(is_android_repeatable_key(KeyCode::Delete));
        assert!(is_android_repeatable_key(KeyCode::ArrowLeft));
        assert!(!is_android_repeatable_key(KeyCode::Escape));
        assert!(!is_android_repeatable_key(KeyCode::SuperLeft));
    }

    #[test]
    fn ime_guard_blocks_preedit_pinyin_and_commit_trigger_leak_on_android() {
        use super::{ImeCommitAction, ViewerImeGuard};
        use std::time::{Duration, Instant};
        use winit::keyboard::{Key, NamedKey};

        let mut guard = ViewerImeGuard::default();
        let t0 = Instant::now();
        let key_n = Key::Character("n".into());
        let key_space = Key::Named(NamedKey::Space);

        guard.on_preedit("n", t0);
        assert!(guard.should_suppress_key_press(true, KeyCode::KeyN, &key_n, false, false, t0));
        // Ctrl shortcuts still pass through even during preedit
        assert!(!guard.should_suppress_key_press(true, KeyCode::KeyC, &Key::Character("c".into()), false, true, t0));

        // Preedit ends and Chinese commits; trailing Space must be suppressed
        let t1 = t0 + Duration::from_millis(80);
        guard.on_preedit("", t1);
        assert_eq!(
            guard.on_commit(true, "你好".to_string(), t1),
            ImeCommitAction::PasteText("你好".to_string())
        );
        // Duplicate identical commit within 25ms is ignored
        assert_eq!(
            guard.on_commit(true, "你好".to_string(), t1 + Duration::from_millis(5)),
            ImeCommitAction::Ignore
        );
        // Commit trigger key Space immediately after commit is suppressed
        assert!(guard.should_suppress_key_press(
            true,
            KeyCode::Space,
            &key_space,
            false,
            false,
            t1 + Duration::from_millis(10)
        ));
        // Normal typing after cooldown passes through cleanly
        assert!(!guard.should_suppress_key_press(
            true,
            KeyCode::KeyA,
            &Key::Character("a".into()),
            false,
            false,
            t1 + Duration::from_millis(80)
        ));
    }

    #[test]
    fn ime_guard_deduplicates_wayland_fcitx5_single_ascii_double_emission() {
        use super::{ImeCommitAction, ViewerImeGuard};
        use std::time::{Duration, Instant};
        use winit::keyboard::{Key, NamedKey};

        let mut guard = ViewerImeGuard::default();
        let t0 = Instant::now();
        let key_a = Key::Character("a".into());

        // Case 1: KeyboardInput arrives first, followed immediately by Ime::Commit("a")
        assert!(!guard.should_suppress_key_press(true, KeyCode::KeyA, &key_a, false, false, t0));
        assert_eq!(
            guard.on_commit(true, "a".to_string(), t0 + Duration::from_millis(5)),
            ImeCommitAction::Ignore
        );

        // Case 2: Ime::Commit("b") arrives first (Wayland text-input-v3 grab), then trailing KeyboardInput(KeyB)
        let t1 = t0 + Duration::from_millis(120);
        assert_eq!(
            guard.on_commit(true, "b".to_string(), t1),
            ImeCommitAction::InjectAscii {
                scan_code: 0x0030,
                shift: false,
            }
        );
        assert!(guard.should_suppress_key_press(
            true,
            KeyCode::KeyB,
            &Key::Character("b".into()),
            false,
            false,
            t1 + Duration::from_millis(5)
        ));

        // Case 3: Process key (VK_PROCESSKEY) and synthetic presses are always suppressed even for PC hosts
        let t2 = t1 + Duration::from_millis(120);
        assert!(guard.should_suppress_key_press(
            false,
            KeyCode::KeyA,
            &Key::Named(NamedKey::Process),
            false,
            false,
            t2
        ));
        assert!(guard.should_suppress_key_press(false, KeyCode::KeyA, &key_a, true, false, t2));
        // Genuine PC-to-PC keypress passes through
        assert!(!guard.should_suppress_key_press(false, KeyCode::KeyA, &key_a, false, false, t2));
    }
}

#[cfg(test)]
mod input_lifecycle_tests {
    use super::*;

    #[test]
    fn duplicate_encrypted_ack_is_ignored_and_next_packet_still_opens() {
        use wire::input::ReliableInput;
        let mut sealer = Sealer::aes([0x31; 32]);
        let mut opener = Opener::aes([0x31; 32], sealer.crypto_prefix().unwrap());
        let mut packet = Vec::new();
        for through in [1, 2] {
            let body = ReliableInput::Ack { through }.encode().unwrap();
            sealer.seal(Kind::Input, &body, &mut packet);
            assert_eq!(
                open_stream_packet(&mut opener, &packet).unwrap(),
                Some((Kind::Input, body))
            );
            assert!(open_stream_packet(&mut opener, &packet).unwrap().is_none());
        }
        packet[0] = 0;
        assert!(matches!(
            open_stream_packet(&mut opener, &packet),
            Err(wire::WireError::BadMagic(_))
        ));
    }

    #[test]
    fn recv_failure_confirms_reliable_reset_before_close_without_opening_decoder() {
        use wire::input::{InputEvent, ReliableInput};
        let peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let tp = UdpTransport::connect(peer.local_addr().unwrap(), 3).unwrap();
        let packets = PacketSender::new(tp.sender(), Sealer::plain());
        let worker = InputDispatcher::spawn(packets.clone()).unwrap();
        let sender = worker.sender();
        let server = std::thread::spawn(move || {
            let mut opener = Opener::plain();
            let mut sealer = Sealer::plain();
            let mut buf = [0; 256];
            let mut packet = Vec::new();
            let mut reset_acknowledged = false;
            loop {
                let (n, from) = peer.recv_from(&mut buf).unwrap();
                let (kind, body) = opener.open(&buf[..n]).unwrap();
                match kind {
                    Kind::Input => {
                        let Some(ReliableInput::Transition { seq, event }) =
                            ReliableInput::decode(&body)
                        else {
                            panic!("expected reliable edge");
                        };
                        reset_acknowledged |= event == InputEvent::Reset;
                        sealer.seal(
                            Kind::Input,
                            &ReliableInput::Ack { through: seq }.encode().unwrap(),
                            &mut packet,
                        );
                        peer.send_to(&packet, from).unwrap();
                    }
                    Kind::Control
                        if matches!(control::decode(&body), Some(control::Msg::Close { .. })) =>
                    {
                        assert!(reset_acknowledged, "Close preceded release confirmation");
                        break;
                    }
                    _ => panic!("unexpected fixture packet"),
                }
            }
        });
        sender
            .send(InputEvent::Key {
                scan_code: 0x1e,
                pressed: true,
            })
            .unwrap();
        let shared = Arc::new(Mutex::new(ViewerSharedState {
            dims: (1920, 1080),
            cursor: CursorShape::Default,
            displays: Vec::new(),
            active_display: None,
            audio_mode: control::AudioMode::default(),
            is_android: false,
            ime_commits: VecDeque::new(),
        }));
        let result = recv_loop(
            &ViewerOpts::default(),
            control::Msg::Ping { v: 1 },
            Clock::shared(),
            TraceLog::new(16),
            Arc::new(AtomicBool::new(true)),
            Opener::plain(),
            packets,
            tp,
            shared,
            None,
            Some(worker),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(result.is_err());
        server.join().unwrap();
        assert!(sender.counters().acknowledged >= 1);
    }

    #[test]
    fn align_remote_resolution_clamps_and_aligns_even() {
        assert_eq!(align_remote_resolution(319, 480), None);
        assert_eq!(align_remote_resolution(640, 239), None);
        assert_eq!(align_remote_resolution(400, 300), Some((640, 480)));
        assert_eq!(align_remote_resolution(1921, 1081), Some((1920, 1080)));
        assert_eq!(align_remote_resolution(5000, 3000), Some((3840, 2160)));
    }

    #[test]
    fn window_scale_percent_clamps_and_rejects_invalid() {
        assert_eq!(window_scale_percent(1.75), Some(175));
        assert_eq!(window_scale_percent(1.0), Some(100));
        assert_eq!(window_scale_percent(4.0), Some(350));
        assert_eq!(window_scale_percent(0.5), Some(100));
        assert_eq!(window_scale_percent(0.0), None);
        assert_eq!(window_scale_percent(f64::NAN), None);
    }

    #[test]
    fn parse_phone_apps_and_sessions_json_extracts_valid_entries() {
        let apps_raw = r#"{
            "ok": true,
            "apps": [
                {"pkg": "com.tencent.mm", "label": "微信", "system": false},
                {"pkg": "com.android.settings", "label": "", "system": true},
                {"pkg": "   ", "label": "无效"}
            ]
        }"#;
        let apps = parse_phone_apps_json(apps_raw).expect("valid apps json");
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].pkg, "com.tencent.mm");
        assert_eq!(apps[0].label, "微信");
        assert!(!apps[0].system);
        assert_eq!(apps[1].pkg, "com.android.settings");
        assert_eq!(apps[1].label, "com.android.settings");
        assert!(apps[1].system);

        let err = parse_phone_apps_json(r#"{"ok":false,"error":"shell 未就绪"}"#).unwrap_err();
        assert!(err.contains("shell 未就绪"));

        let sess_raw = r#"{
            "ok": true,
            "sessions": [
                {"pkg": "com.tencent.mm", "label": "微信", "displayId": 3, "port": 16891},
                {"pkg": "com.bad", "label": "坏端口", "displayId": 4, "port": 0}
            ]
        }"#;
        let sessions = parse_phone_sessions_json(sess_raw);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].pkg, "com.tencent.mm");
        assert_eq!(sessions[0].display_id, 3);
        assert_eq!(sessions[0].port, 16891);
    }
}

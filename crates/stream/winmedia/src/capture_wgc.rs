//! Windows Graphics Capture 采集（Windows 主路径）。
//!
//! 硬件路径：选择独立/性能最高物理 GPU → WGC BGRA 帧 → GPU ID3D11VideoProcessor
//!（RGB Full BT.709 → NV12 Studio BT.709）→ 池化 D3D11 NV12 表面零拷贝送硬编；
//! 显式回退（`--sw` / 无可用硬件编码器）：staging 读回 + 单遍 BT.709 LUT。

use anyhow::{anyhow, Context, Result};
use media::{CpuNv12, D3d11Frame, FrameMeta, FrameSource, GpuFrame};
use metrics::Clock;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIDeviceManager, IMFSample, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateSample,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSConnectState, WTSDisconnected, WTSFreeMemory,
    WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTS_CONNECTSTATE_CLASS,
    WTS_CURRENT_SERVER_HANDLE,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn is_current_session_disconnected(session_id: u32) -> bool {
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session_id,
            WTSConnectState,
            &mut buf,
            &mut bytes,
        )
        .is_err()
            || buf.is_null()
        {
            return WTSGetActiveConsoleSessionId() != session_id;
        }
        let disconnected = (bytes as usize) >= std::mem::size_of::<WTS_CONNECTSTATE_CLASS>()
            && (*(buf.0 as *const WTS_CONNECTSTATE_CLASS)).0 == WTSDisconnected.0;
        WTSFreeMemory(buf.0.cast());
        disconnected
    }
}

/// 当前进程所在的用户会话是否处于断开状态（如关闭 RDP 后处于 Disc 状态，而非控制台或活跃 RDP）。
pub fn is_session_off_console() -> bool {
    unsafe {
        let mut session_id = 0u32;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id).is_err() {
            return false;
        }
        if session_id == 0 {
            return false;
        }
        is_current_session_disconnected(session_id)
    }
}

/// 若当前桌面会话处于断开状态（`WTSDisconnected`），通过一次性 SYSTEM 任务将当前会话切回 console。
/// 活跃控制台或活跃 RDP 会话保持原状不打断。
/// 返回 `true` 表示确实执行了切换并已成功挂载回物理控制台。
pub fn ensure_console_session() -> bool {
    let session_id = unsafe {
        let mut id = 0u32;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut id).is_err() {
            return false;
        }
        id
    };
    if session_id == 0 || !is_current_session_disconnected(session_id) {
        return false;
    }
    let console_id = unsafe { WTSGetActiveConsoleSessionId() };
    eprintln!(
        "[capture] 检测到会话 {session_id} 处于断开状态 (console={console_id})，自动执行 tscon 切回控制台..."
    );
    let tr = format!("C:\\Windows\\System32\\tscon.exe {session_id} /dest:console");
    let created = Command::new("schtasks.exe")
        .args([
            "/Create",
            "/TN",
            "MoraDesk-Tscon",
            "/TR",
            &tr,
            "/SC",
            "ONCE",
            "/ST",
            "00:00",
            "/RU",
            "SYSTEM",
            "/RL",
            "HIGHEST",
            "/F",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match created {
        Ok(out) if !out.status.success() => {
            eprintln!(
                "[capture] 创建 MoraDesk-Tscon 任务失败 ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
            return false;
        }
        Err(e) => {
            eprintln!("[capture] 执行 schtasks /Create 失败: {e}");
            return false;
        }
        Ok(_) => {}
    }

    let run = Command::new("schtasks.exe")
        .args(["/Run", "/TN", "MoraDesk-Tscon"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    if let Err(e) = &run {
        eprintln!("[capture] 运行 MoraDesk-Tscon 失败: {e}");
    }

    let mut attached = false;
    for _ in 0..30 {
        if unsafe { WTSGetActiveConsoleSessionId() } == session_id {
            attached = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let _ = Command::new("schtasks.exe")
        .args(["/Delete", "/TN", "MoraDesk-Tscon", "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    if attached {
        // Give DWM & indirect/physical display drivers time to resume composition on Console.
        std::thread::sleep(Duration::from_millis(400));
        eprintln!("[capture] 会话 {session_id} 已切回物理控制台，准备恢复采集");
        true
    } else {
        eprintln!(
            "[capture] tscon 超时：会话 {session_id} 仍未挂载控制台 (当前 console={})",
            unsafe { WTSGetActiveConsoleSessionId() }
        );
        false
    }
}

unsafe impl Send for WgcCapture {}
unsafe impl Send for WgcInner {}
unsafe impl Send for crate::capture_gdi::GdiFallbackCapture {}

const RGB_FULL_BT709_BITFIELD: u32 = 1 << 2;
const YCBCR_STUDIO_BT709_BITFIELD: u32 = (1 << 2) | (1 << 4);
const NV12_POOL_LEN: usize = 8;

/// Held inside `media::D3d11Frame.handle`; marks the surface busy until every consumer drops it.
pub(crate) struct D3d11Nv12Sample {
    pub sample: IMFSample,
    in_use: Arc<AtomicBool>,
}

unsafe impl Send for D3d11Nv12Sample {}
unsafe impl Sync for D3d11Nv12Sample {}

impl Drop for D3d11Nv12Sample {
    fn drop(&mut self) {
        self.in_use.store(false, Ordering::Release);
    }
}

struct Nv12PoolSlot {
    _tex: ID3D11Texture2D,
    out_view: ID3D11VideoProcessorOutputView,
    sample: IMFSample,
    in_use: Arc<AtomicBool>,
}

unsafe fn select_hardware_adapter(factory: &IDXGIFactory1) -> Option<IDXGIAdapter1> {
    let mut best: Option<((u8, u64), IDXGIAdapter1, String, u32, u64)> = None;
    for idx in 0..16 {
        let Ok(adapter) = factory.EnumAdapters1(idx) else {
            break;
        };
        let Ok(desc) = adapter.GetDesc1() else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        if name.contains("Basic Render") {
            continue;
        }
        let vendor_rank = match desc.VendorId {
            0x8086 | 0x10DE | 0x1002 => 2u8,
            _ => 1u8,
        };
        let vram_mb = (desc.DedicatedVideoMemory as u64) / (1024 * 1024);
        let score = (vendor_rank, desc.DedicatedVideoMemory as u64);
        if best.as_ref().is_none_or(|(b_score, ..)| score > *b_score) {
            best = Some((score, adapter, name, desc.VendorId, vram_mb));
        }
    }
    if let Some((_, adapter, name, vendor, vram_mb)) = best {
        eprintln!("[capture] D3D11 适配器: {name} vendor=0x{vendor:04x} vram={vram_mb}MB");
        Some(adapter)
    } else {
        None
    }
}

enum CaptureBackend {
    Wgc(Box<WgcInner>),
    Dxgi(Box<crate::capture_dxgi::DxgiDuplCapture>),
    Gdi(crate::capture_gdi::GdiFallbackCapture),
}

/// Unified Windows capture source: GPU-accelerated WGC on interactive user desktops, DXGI Desktop
/// Duplication (`IDXGIOutput1::DuplicateOutput`) as SYSTEM/Session-1 or WARP/KVM high-FPS path,
/// and GDI `BitBlt` as last-resort fallback on secure desktops (`Winlogon` / UAC).
pub struct WgcCapture {
    backend: CaptureBackend,
}

struct WgcInner {
    pool: crate::wgc_pool::WgcPool,
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vdevice: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    vp: ID3D11VideoProcessor,
    venum: ID3D11VideoProcessorEnumerator,
    dxgi_manager: Option<IMFDXGIDeviceManager>,
    rt: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    snapshot_staging: Option<(u32, u32, ID3D11Texture2D)>,
    out_view: ID3D11VideoProcessorOutputView,
    nv12_pool: Vec<Nv12PoolSlot>,
    gpu_output: bool,
    cached_d3d11: Option<D3d11Frame>,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    clock: Arc<Clock>,
    fps: u32,
    frame_id: u64,
    /// Two-slot NV12 ring so steady CPU-path streaming avoids per-frame 4MB alloc+memcpy.
    nv12_ring: [Arc<Vec<u8>>; 2],
    nv12_active: usize,
    nv12_valid: bool,
    last_capture_fresh: bool,
    nudged_initial_frame: bool,
    refine_remaining: u8,
    last_emit_at: Option<Instant>,
    last_fresh_at: Option<Instant>,
    last_secure_check: Instant,
}

impl WgcCapture {
    pub fn set_fps(&mut self, fps: u32) {
        match &mut self.backend {
            CaptureBackend::Wgc(w) => w.set_fps(fps),
            CaptureBackend::Dxgi(d) => d.set_fps(fps),
            CaptureBackend::Gdi(g) => g.set_fps(fps),
        }
    }
    pub fn set_cursor_capture(&mut self, enabled: bool) -> Result<()> {
        match &mut self.backend {
            CaptureBackend::Wgc(w) => w.set_cursor_capture(enabled),
            CaptureBackend::Dxgi(d) => {
                d.set_cursor_capture(enabled);
                Ok(())
            }
            CaptureBackend::Gdi(g) => {
                g.set_cursor_capture(enabled);
                Ok(())
            }
        }
    }
    pub fn capture_display(&self) -> Option<&crate::CaptureDisplay> {
        match &self.backend {
            CaptureBackend::Wgc(w) => w.capture_display(),
            CaptureBackend::Dxgi(d) => d.capture_display(),
            CaptureBackend::Gdi(g) => g.capture_display(),
        }
    }
    pub fn display_name(&self) -> Option<&str> {
        match &self.backend {
            CaptureBackend::Wgc(w) => w.display_name(),
            CaptureBackend::Dxgi(d) => d.display_name(),
            CaptureBackend::Gdi(g) => g.display_name(),
        }
    }
    pub fn dxgi_manager(&self) -> Option<&IMFDXGIDeviceManager> {
        match &self.backend {
            CaptureBackend::Wgc(w) => w.dxgi_manager(),
            CaptureBackend::Dxgi(_) | CaptureBackend::Gdi(_) => None,
        }
    }
    pub fn set_gpu_output(&mut self, enabled: bool) -> Result<()> {
        match &mut self.backend {
            CaptureBackend::Wgc(w) => w.set_gpu_output(enabled),
            CaptureBackend::Dxgi(_) | CaptureBackend::Gdi(_) => {
                if enabled {
                    anyhow::bail!("DXGI/GDI 采集当前仅支持 CPU NV12 输出");
                }
                Ok(())
            }
        }
    }

    pub fn new(clock: Arc<Clock>, fps: u32, max_w: u32, max_h: u32) -> Result<Self> {
        Self::for_display(clock, fps, max_w, max_h, None)
    }

    pub fn for_display(
        clock: Arc<Clock>,
        fps: u32,
        max_w: u32,
        max_h: u32,
        display: Option<&str>,
    ) -> Result<Self> {
        Self::for_display_with_cursor(clock, fps, max_w, max_h, display, false)
    }

    pub fn for_display_with_cursor(
        clock: Arc<Clock>,
        fps: u32,
        max_w: u32,
        max_h: u32,
        display: Option<&str>,
        capture_cursor: bool,
    ) -> Result<Self> {
        let _ = crate::sync_thread_to_input_desktop();
        let is_secure = crate::is_input_desktop_secure();
        let is_session_worker = std::env::var_os("ASTMORA_SESSION_WORKER").is_some();

        // SYSTEM Session-1 workers lack per-user WinRT CaptureService (0x80070424), and Winlogon
        // secure desktops disallow WGC. Try 60fps DXGI Desktop Duplication first before GDI.
        if is_secure || is_session_worker {
            match crate::capture_dxgi::DxgiDuplCapture::open(
                Arc::clone(&clock),
                fps,
                max_w,
                max_h,
                display,
                capture_cursor,
            ) {
                Ok(dxgi) => {
                    return Ok(Self {
                        backend: CaptureBackend::Dxgi(Box::new(dxgi)),
                    });
                }
                Err(dxgi_err) => {
                    eprintln!("[capture] DXGI 桌面复制不可用 ({dxgi_err:#})，继续尝试回退路径");
                }
            }
            if is_secure {
                eprintln!("[capture] 当前位于锁屏/安全桌面 (Winlogon)，回退至 GDI 安全桌面采集模式");
                let gdi = crate::capture_gdi::GdiFallbackCapture::open(
                    clock,
                    fps,
                    max_w,
                    max_h,
                    display,
                    capture_cursor,
                )?;
                return Ok(Self {
                    backend: CaptureBackend::Gdi(gdi),
                });
            }
        }

        match WgcInner::for_display_with_cursor(
            Arc::clone(&clock),
            fps,
            max_w,
            max_h,
            display,
            capture_cursor,
        ) {
            Ok(wgc) => Ok(Self {
                backend: CaptureBackend::Wgc(Box::new(wgc)),
            }),
            Err(err) => {
                if !is_session_worker {
                    eprintln!("[capture] WGC 初始化不可用 ({err:#})，尝试 DXGI 桌面复制");
                    if let Ok(dxgi) = crate::capture_dxgi::DxgiDuplCapture::open(
                        Arc::clone(&clock),
                        fps,
                        max_w,
                        max_h,
                        display,
                        capture_cursor,
                    ) {
                        return Ok(Self {
                            backend: CaptureBackend::Dxgi(Box::new(dxgi)),
                        });
                    }
                }
                eprintln!("[capture] WGC/DXGI 均不可用 ({err:#})，自动回退至 GDI 安全桌面采集模式");
                let gdi = crate::capture_gdi::GdiFallbackCapture::open(
                    clock,
                    fps,
                    max_w,
                    max_h,
                    display,
                    capture_cursor,
                )?;
                Ok(Self {
                    backend: CaptureBackend::Gdi(gdi),
                })
            }
        }
    }

    pub fn next_frame_with_refresh(
        &mut self,
        deadline: Instant,
        refresh_pending: bool,
    ) -> Result<Option<(GpuFrame, FrameMeta)>> {
        match &mut self.backend {
            CaptureBackend::Wgc(w) => w.next_frame_with_refresh(deadline, refresh_pending),
            CaptureBackend::Dxgi(d) => d.next_frame_with_refresh(deadline, refresh_pending),
            CaptureBackend::Gdi(g) => g.next_frame_with_refresh(deadline, refresh_pending),
        }
    }

    pub fn src_dims(&self) -> (u32, u32) {
        match &self.backend {
            CaptureBackend::Wgc(w) => w.src_dims(),
            CaptureBackend::Dxgi(d) => d.src_dims(),
            CaptureBackend::Gdi(g) => g.src_dims(),
        }
    }

    pub fn last_capture_fresh(&self) -> bool {
        match &self.backend {
            CaptureBackend::Wgc(w) => w.last_capture_fresh(),
            CaptureBackend::Dxgi(d) => d.last_capture_fresh(),
            CaptureBackend::Gdi(g) => g.last_capture_fresh(),
        }
    }
}

impl WgcInner {
    pub fn set_fps(&mut self, fps: u32) {
        self.fps = fps.max(1);
    }
    pub fn capture_display(&self) -> Option<&crate::CaptureDisplay> {
        self.pool.display()
    }
    pub fn display_name(&self) -> Option<&str> {
        self.pool.display().map(|d| d.device_name.as_str())
    }
    pub fn dxgi_manager(&self) -> Option<&IMFDXGIDeviceManager> {
        self.dxgi_manager.as_ref()
    }
    pub fn set_gpu_output(&mut self, enabled: bool) -> Result<()> {
        if enabled && self.dxgi_manager.is_none() {
            anyhow::bail!("当前 D3D11 设备未创建 DXGI DeviceManager");
        }
        unsafe {
            if enabled {
                if self.nv12_pool.is_empty() {
                    self.nv12_pool = create_nv12_pool(
                        &self.device,
                        &self.vdevice,
                        &self.venum,
                        self.dst_w,
                        self.dst_h,
                    )?;
                }
                self.vctx.VideoProcessorSetOutputColorSpace(
                    &self.vp,
                    &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                        _bitfield: YCBCR_STUDIO_BT709_BITFIELD,
                    },
                );
            } else {
                self.vctx.VideoProcessorSetOutputColorSpace(
                    &self.vp,
                    &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                        _bitfield: RGB_FULL_BT709_BITFIELD,
                    },
                );
                self.cached_d3d11 = None;
            }
        }
        self.gpu_output = enabled;
        Ok(())
    }

    pub fn for_display_with_cursor(
        clock: Arc<Clock>,
        fps: u32,
        max_w: u32,
        max_h: u32,
        display: Option<&str>,
        capture_cursor: bool,
    ) -> Result<Self> {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let adapter = select_hardware_adapter(&factory);
            if adapter.is_none() {
                eprintln!("[capture] 未找到独立/核显 D3D11 适配器，将使用系统默认/WARP 路径");
            }
            let adapter_base: Option<IDXGIAdapter> = adapter.and_then(|a| a.cast().ok());
            let mut device_opt: Option<ID3D11Device> = None;
            let mut ctx_opt: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL(0);

            let flags_with_video =
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            let create_hr = D3D11CreateDevice(
                adapter_base.as_ref(),
                if adapter_base.is_some() {
                    D3D_DRIVER_TYPE_UNKNOWN
                } else {
                    D3D_DRIVER_TYPE_HARDWARE
                },
                Default::default(),
                flags_with_video,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device_opt),
                Some(&mut level),
                Some(&mut ctx_opt),
            );
            if create_hr.is_err() {
                device_opt = None;
                ctx_opt = None;
                D3D11CreateDevice(
                    adapter_base.as_ref(),
                    if adapter_base.is_some() {
                        D3D_DRIVER_TYPE_UNKNOWN
                    } else {
                        D3D_DRIVER_TYPE_HARDWARE
                    },
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&[D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut device_opt),
                    Some(&mut level),
                    Some(&mut ctx_opt),
                )
                .context("D3D11CreateDevice")?;
            }
            let device = device_opt.unwrap();
            let ctx = ctx_opt.unwrap();
            if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dxgi_manager = {
                let mut reset_token = 0u32;
                let mut mgr_opt = None;
                if MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt).is_ok() {
                    mgr_opt.filter(|mgr| mgr.ResetDevice(&device, reset_token).is_ok())
                } else {
                    None
                }
            };

            let pool =
                crate::wgc_pool::WgcPool::for_display(&device, fps, display, capture_cursor)?;
            let (src_w, src_h) = pool.dims();

            let vdevice: ID3D11VideoDevice = device.cast().context("cast ID3D11VideoDevice")?;
            let vctx: ID3D11VideoContext = ctx.cast().context("cast ID3D11VideoContext")?;
            let scale = (max_w.min(src_w) as f64 / src_w as f64)
                .min(max_h.min(src_h) as f64 / src_h as f64)
                .min(1.0);
            let dst_w = (((src_w as f64 * scale) as u32).max(2)) & !1;
            let dst_h = (((src_h as f64 * scale) as u32).max(2)) & !1;
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: fps,
                    Denominator: 1,
                },
                InputWidth: src_w,
                InputHeight: src_h,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: fps,
                    Denominator: 1,
                },
                OutputWidth: dst_w,
                OutputHeight: dst_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let venum = vdevice
                .CreateVideoProcessorEnumerator(&content)
                .context("CreateVideoProcessorEnumerator")?;
            let vp = vdevice
                .CreateVideoProcessor(&venum, 0)
                .context("CreateVideoProcessor")?;

            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            vctx.VideoProcessorSetStreamColorSpace(
                &vp,
                0,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: RGB_FULL_BT709_BITFIELD,
                },
            );
            vctx.VideoProcessorSetOutputColorSpace(
                &vp,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: RGB_FULL_BT709_BITFIELD,
                },
            );

            let src_rect = RECT {
                left: 0,
                top: 0,
                right: src_w as i32,
                bottom: src_h as i32,
            };
            let dst_rect = RECT {
                left: 0,
                top: 0,
                right: dst_w as i32,
                bottom: dst_h as i32,
            };
            vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&src_rect));
            vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&dst_rect));

            let mk_desc = |w, h, usage, bind: D3D11_BIND_FLAG, cpu: D3D11_CPU_ACCESS_FLAG| {
                D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: usage,
                    BindFlags: bind.0 as u32,
                    CPUAccessFlags: cpu.0 as u32,
                    MiscFlags: 0,
                }
            };
            let mut rt_opt: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(
                    &mk_desc(
                        dst_w,
                        dst_h,
                        D3D11_USAGE_DEFAULT,
                        D3D11_BIND_RENDER_TARGET,
                        Default::default(),
                    ),
                    None,
                    Some(&mut rt_opt),
                )
                .context("BGRA RT")?;
            let rt = rt_opt.ok_or_else(|| anyhow!("RT 为空"))?;
            let mut st_opt: Option<ID3D11Texture2D> = None;
            device
                .CreateTexture2D(
                    &mk_desc(
                        dst_w,
                        dst_h,
                        D3D11_USAGE_STAGING,
                        Default::default(),
                        D3D11_CPU_ACCESS_READ,
                    ),
                    None,
                    Some(&mut st_opt),
                )
                .context("BGRA staging")?;
            let staging = st_opt.ok_or_else(|| anyhow!("staging 为空"))?;
            let rt_res: ID3D11Resource = rt.cast().context("cast ID3D11Resource")?;
            let ov = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut ov_opt: Option<ID3D11VideoProcessorOutputView> = None;
            vdevice
                .CreateVideoProcessorOutputView(&rt_res, &venum, &ov, Some(&mut ov_opt))
                .context("CreateVideoProcessorOutputView")?;
            let out_view = ov_opt.ok_or_else(|| anyhow!("输出视图为空"))?;

            let nv12_len = dst_w as usize * dst_h as usize * 3 / 2;
            Ok(Self {
                pool,
                device,
                ctx,
                vdevice,
                vctx,
                vp,
                venum,
                dxgi_manager,
                rt,
                staging,
                snapshot_staging: None,
                out_view,
                nv12_pool: Vec::new(),
                gpu_output: false,
                cached_d3d11: None,
                src_w,
                src_h,
                dst_w,
                dst_h,
                clock,
                fps,
                frame_id: 0,
                nv12_ring: [
                    Arc::new(vec![0u8; nv12_len]),
                    Arc::new(vec![0u8; nv12_len]),
                ],
                nv12_active: 0,
                nv12_valid: false,
                last_capture_fresh: false,
                nudged_initial_frame: false,
                refine_remaining: 0,
                last_emit_at: None,
                last_fresh_at: None,
                last_secure_check: Instant::now(),
            })
        }
    }

    unsafe fn blit_gpu_nv12(&mut self, src: &ID3D11Texture2D) -> Result<()> {
        let slot_idx = self
            .nv12_pool
            .iter()
            .position(|s| !s.in_use.load(Ordering::Acquire))
            .ok_or_else(|| anyhow!("NV12 表面池已满"))?;
        let slot = &self.nv12_pool[slot_idx];
        self.blt_surface(src, &slot.out_view)
            .context("VideoProcessorBlt(NV12)")?;
        // Flush so WGC capture pool can immediately reclaim its texture when WgcLease drops.
        self.ctx.Flush();

        slot.in_use.store(true, Ordering::Release);
        let handle = Arc::new(D3d11Nv12Sample {
            sample: slot.sample.clone(),
            in_use: Arc::clone(&slot.in_use),
        });
        self.cached_d3d11 = Some(D3d11Frame {
            width: self.dst_w as u16,
            height: self.dst_h as u16,
            handle,
        });
        Ok(())
    }

    unsafe fn blt_surface(
        &self,
        src: &ID3D11Texture2D,
        out_view: &ID3D11VideoProcessorOutputView,
    ) -> Result<()> {
        let src_res: ID3D11Resource = src.cast().context("cast ID3D11Resource")?;
        let iv = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    ArraySlice: 0,
                    MipSlice: 0,
                },
            },
        };
        let mut iv_opt: Option<ID3D11VideoProcessorInputView> = None;
        self.vdevice
            .CreateVideoProcessorInputView(&src_res, &self.venum, &iv, Some(&mut iv_opt))
            .context("CreateVideoProcessorInputView")?;
        let input_view = iv_opt.ok_or_else(|| anyhow!("输入视图为空"))?;
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: windows::core::BOOL::from(true),
            pInputSurface: std::mem::ManuallyDrop::new(Some(input_view)),
            ..Default::default()
        }];
        let blt = self
            .vctx
            .VideoProcessorBlt(&self.vp, out_view, self.frame_id as u32, &streams);
        // Release the COM refcount wrapped in ManuallyDrop regardless of Blt status.
        std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
        blt.context("VideoProcessorBlt")
    }

    unsafe fn blit_cpu_nv12(&mut self, src: &ID3D11Texture2D) -> Result<()> {
        // Fast path: when no scaling is required and WGC delivered BGRA8 matching `staging`,
        // copy straight from the WGC texture into `staging`, completely skipping D3D11
        // VideoProcessorBlt (which runs slow CPU shaders under WARP on GPU-less VMs) and `rt`.
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        if desc.Width == self.dst_w
            && desc.Height == self.dst_h
            && desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM
            && desc.SampleDesc.Count == 1
        {
            self.ctx.CopyResource(&self.staging, src);
        } else {
            self.blt_surface(src, &self.out_view)?;
            self.ctx.CopyResource(&self.staging, &self.rt);
        }
        let w = self.dst_w as usize;
        let h = self.dst_h as usize;
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        self.ctx
            .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
            .context("Map BGRA")?;
        let pitch = map.RowPitch as usize;
        // Pick an unshared ring slot (zero heap alloc / zero 4MB memcpy in steady state).
        let next_slot = if Arc::strong_count(&self.nv12_ring[self.nv12_active]) == 1 {
            self.nv12_active
        } else {
            1 - self.nv12_active
        };
        let dst_buf = Arc::make_mut(&mut self.nv12_ring[next_slot]);
        {
            let bgra = std::slice::from_raw_parts(map.pData as *const u8, pitch * h);
            media::color::xrgb8_to_nv12_bt709(bgra, pitch, w, h, dst_buf);
        }
        self.ctx.Unmap(&self.staging, 0);
        self.nv12_active = next_slot;
        Ok(())
    }

    unsafe fn maybe_fulfill_frame_tap(&mut self, src: &ID3D11Texture2D) {
        let hub = session::desktop_bridge::SharedDesktopHub::global();
        if !hub.frame_tap().has_request() {
            return;
        }
        let active_name = self.display_name().map(str::to_string);
        let Some(tx) = hub.frame_tap().take_if_matching(active_name.as_deref()) else {
            return;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        let w = desc.Width;
        let h = desc.Height;
        if w == 0 || h == 0 || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            let _ = tx.try_send(Err("live WGC surface is not BGRA".into()));
            return;
        }
        let need_alloc = self
            .snapshot_staging
            .as_ref()
            .is_none_or(|(sw, sh, _)| *sw != w || *sh != h);
        if need_alloc {
            let st_desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st_opt: Option<ID3D11Texture2D> = None;
            if let Err(err) = self
                .device
                .CreateTexture2D(&st_desc, None, Some(&mut st_opt))
            {
                let _ = tx.try_send(Err(format!("CreateTexture2D(snapshot staging): {err}")));
                return;
            }
            let Some(tex) = st_opt else {
                let _ = tx.try_send(Err("snapshot staging texture missing".into()));
                return;
            };
            self.snapshot_staging = Some((w, h, tex));
        }
        let Some((_, _, ref staging)) = self.snapshot_staging else {
            return;
        };
        self.ctx.CopyResource(staging, src);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        if let Err(err) = self
            .ctx
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
        {
            let _ = tx.try_send(Err(format!("Map(snapshot staging): {err}")));
            return;
        }
        let pitch = map.RowPitch as usize;
        let row_bytes = (w as usize) * 4;
        let mut bgra = vec![0u8; row_bytes * (h as usize)];
        if pitch >= row_bytes {
            let src_slice = std::slice::from_raw_parts(map.pData as *const u8, pitch * (h as usize));
            for y in 0..(h as usize) {
                let s = y * pitch;
                let d = y * row_bytes;
                bgra[d..d + row_bytes].copy_from_slice(&src_slice[s..s + row_bytes]);
            }
        }
        self.ctx.Unmap(staging, 0);

        let virtuals = hub.virtual_displays();
        let display = if let Some(d) = self.capture_display() {
            session::desktop_bridge::DisplayGeometry {
                name: d.device_name.clone(),
                left: d.left,
                top: d.top,
                width: d.width,
                height: d.height,
                primary: d.primary,
                is_virtual: virtuals
                    .iter()
                    .any(|v| v.eq_ignore_ascii_case(&d.device_name)),
            }
        } else {
            session::desktop_bridge::DisplayGeometry {
                name: active_name.unwrap_or_else(|| "primary".into()),
                left: 0,
                top: 0,
                width: w,
                height: h,
                primary: true,
                is_virtual: false,
            }
        };
        let _ = tx.try_send(Ok(session::desktop_bridge::CapturedBgraFrame {
            width: w,
            height: h,
            bgra,
            display,
        }));
    }

    fn pull(&mut self, wait_ms: u32) -> Result<bool> {
        unsafe {
            self.last_capture_fresh = false;
            if let Some(frame) = self.pool.acquire(wait_ms)? {
                self.maybe_fulfill_frame_tap(&frame.texture);
                if self.gpu_output {
                    self.blit_gpu_nv12(&frame.texture)?;
                } else {
                    self.blit_cpu_nv12(&frame.texture)?;
                }
                self.nv12_valid = true;
                self.last_capture_fresh = true;
                self.last_fresh_at = Some(Instant::now());
                self.refine_remaining = 1;
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }

    pub fn next_frame_with_refresh(
        &mut self,
        deadline: Instant,
        refresh_pending: bool,
    ) -> Result<Option<(GpuFrame, FrameMeta)>> {
        if self.last_secure_check.elapsed() >= Duration::from_millis(300) {
            self.last_secure_check = Instant::now();
            if crate::is_input_desktop_secure() {
                return Err(anyhow!(
                    "WGC size changed (switched to Winlogon secure desktop)"
                ));
            }
        }
        let period = Duration::from_secs_f64(1.0 / f64::from(self.fps.max(1)));
        if !refresh_pending {
            // Leave generous headroom before DWM's 60Hz VSync so capture+encode never drifts past
            // a 16.67ms present tick and halves to 30fps.
            let min_gap = period.mul_f64(0.50);
            if let Some(prev) = self.last_emit_at {
                let earliest = prev + min_gap;
                if Instant::now() < earliest {
                    media::synthetic::wait_until(earliest);
                }
            }
        }
        let now = Instant::now();
        // WaitForSingleObject wakes immediately on FrameArrived; waiting at least 8ms prevents
        // premature timeout 1-2ms before the next DWM VSync tick (which used to add an idle stall).
        let wait_ms = deadline
            .checked_duration_since(now)
            .map_or(8, |d| ((d.as_micros() + 999) / 1000).clamp(8, 20) as u32);
        let mut capture_fresh = self.pull(wait_ms)?;
        if !self.nv12_valid && !capture_fresh && !self.nudged_initial_frame {
            self.nudged_initial_frame = true;
            unsafe {
                let _ = InvalidateRect(None, None, false);
            }
            capture_fresh = self.pull(60)?;
        }
        if capture_fresh {
            self.last_emit_at = Some(Instant::now());
        } else if !self.nv12_valid {
            return Ok(None);
        } else if refresh_pending {
            self.last_emit_at = Some(Instant::now());
        } else if self.refine_remaining > 0
            && self
                .last_fresh_at
                .is_some_and(|t| t.elapsed() >= period + Duration::from_millis(6))
        {
            self.refine_remaining -= 1;
            self.last_emit_at = Some(Instant::now());
        } else {
            return Ok(None);
        }

        let gpu_frame = if self.gpu_output {
            let d3d = self
                .cached_d3d11
                .clone()
                .ok_or_else(|| anyhow!("D3D11 缓存帧缺失"))?;
            GpuFrame::D3d11(d3d)
        } else {
            GpuFrame::CpuNv12(CpuNv12 {
                data: Arc::clone(&self.nv12_ring[self.nv12_active]),
                width: self.dst_w as u16,
                height: self.dst_h as u16,
            })
        };

        let id = self.frame_id;
        self.frame_id += 1;
        Ok(Some((
            gpu_frame,
            FrameMeta {
                frame_id: id,
                pts_us: self.clock.now_us(),
                idr: false,
            },
        )))
    }

    pub fn src_dims(&self) -> (u32, u32) {
        (self.src_w, self.src_h)
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) -> Result<()> {
        self.pool.set_cursor_capture(enabled)?;
        self.last_emit_at = None;
        // Nudge cursor/DWM composition so the cursor immediately appears (or disappears) even on a
        // completely static desktop without requiring the user to move the mouse first.
        unsafe {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            let _ = InvalidateRect(None, None, false);
        }
        Ok(())
    }

    pub fn last_capture_fresh(&self) -> bool {
        self.last_capture_fresh
    }
}

unsafe fn create_nv12_pool(
    device: &ID3D11Device,
    vdevice: &ID3D11VideoDevice,
    venum: &ID3D11VideoProcessorEnumerator,
    w: u32,
    h: u32,
) -> Result<Vec<Nv12PoolSlot>> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let ov = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
        },
    };
    let mut pool = Vec::with_capacity(NV12_POOL_LEN);
    for _ in 0..NV12_POOL_LEN {
        let mut tex_opt: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut tex_opt))
            .context("NV12 Texture2D")?;
        let tex = tex_opt.ok_or_else(|| anyhow!("NV12 Texture2D 为空"))?;
        let res: ID3D11Resource = tex.cast().context("NV12 ID3D11Resource")?;
        let mut ov_opt: Option<ID3D11VideoProcessorOutputView> = None;
        vdevice
            .CreateVideoProcessorOutputView(&res, venum, &ov, Some(&mut ov_opt))
            .context("NV12 OutputView")?;
        let out_view = ov_opt.ok_or_else(|| anyhow!("NV12 OutputView 为空"))?;
        let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &tex, 0, false)
            .context("MFCreateDXGISurfaceBuffer")?;
        let sample = MFCreateSample().context("MFCreateSample(NV12)")?;
        sample.AddBuffer(&buf).context("AddBuffer(NV12)")?;
        pool.push(Nv12PoolSlot {
            _tex: tex,
            out_view,
            sample,
            in_use: Arc::new(AtomicBool::new(false)),
        });
    }
    Ok(pool)
}

impl FrameSource for WgcCapture {
    fn next_frame(&mut self, deadline: Instant) -> Option<(GpuFrame, FrameMeta)> {
        match self.next_frame_with_refresh(deadline, false) {
            Ok(frame) => frame,
            Err(e) => {
                eprintln!("采集失败: {e:#}");
                None
            }
        }
    }

    fn dims(&self) -> (u16, u16) {
        match &self.backend {
            CaptureBackend::Wgc(w) => (w.dst_w as u16, w.dst_h as u16),
            CaptureBackend::Dxgi(d) => d.dims(),
            CaptureBackend::Gdi(g) => g.dims(),
        }
    }

    fn fps(&self) -> u32 {
        match &self.backend {
            CaptureBackend::Wgc(w) => w.fps,
            CaptureBackend::Dxgi(d) => d.fps(),
            CaptureBackend::Gdi(g) => g.fps(),
        }
    }
}

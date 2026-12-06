//! DXGI Desktop Duplication (`IDXGIOutput1::DuplicateOutput`) capture backend.
//!
//! Works reliably as `NT AUTHORITY\SYSTEM` in Session 1 (where WinRT `Windows.Graphics.Capture`
//! fails with `0x80070424` because `SYSTEM` has no per-user `CaptureService_<LUID>`) as well as
//! on GPU-less KVM virtual displays (`Red Hat VirtIO GPU DOD controller` / WARP) and physical GPUs.
//! Uses zero-copy `MapDesktopSurface` when `DesktopImageInSystemMemory` is true, otherwise copies
//! directly from the shared desktop texture to a reusable `D3D11_USAGE_STAGING` texture and runs
//! multi-threaded AVX2 BT.709 BGRA→NV12 conversion.

use anyhow::{anyhow, Context, Result};
use media::{CpuNv12, FrameMeta, GpuFrame};
use metrics::Clock;
use session::desktop_bridge::{CapturedBgraFrame, DisplayGeometry, SharedDesktopHub};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_9_1,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, DXGI_OUTPUT_DESC,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, InvalidateRect,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};

const ES_CONTINUOUS: u32 = 0x8000_0000;
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

/// Wakes a DPMS-sleeping Windows monitor and prevents display sleep while a capture session is live.
fn wake_display_and_keep_awake() {
    unsafe {
        SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED);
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
    }
}

struct DuplFrameGuard(IDXGIOutputDuplication);
impl Drop for DuplFrameGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.ReleaseFrame();
        }
    }
}

pub(crate) struct DxgiDuplCapture {
    _device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    in_system_memory: bool,
    display: Option<crate::CaptureDisplay>,
    display_name: String,
    left: i32,
    top: i32,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    scaled_bgra: Vec<u8>,
    dirty_rects: Vec<RECT>,
    move_rects: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    nv12_ring: [Arc<Vec<u8>>; 2],
    nv12_active: usize,
    nv12_valid: bool,
    clock: Arc<Clock>,
    fps: u32,
    frame_id: u64,
    last_capture_fresh: bool,
    nudged_initial_frame: bool,
    refine_remaining: u8,
    last_emit_at: Option<Instant>,
    last_fresh_at: Option<Instant>,
    opened_desktop: Option<String>,
    last_desktop_check: Instant,
    capture_cursor: bool,
    force_cursor_redraw: bool,
    clean_bgra: Vec<u8>,
    composited_bgra: Vec<u8>,
    pointer_pos: (i32, i32),
    pointer_visible: bool,
    pointer_shape: Vec<u8>,
    pointer_shape_info: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    prev_cursor_rows: Option<(usize, usize)>,
}

unsafe impl Send for DxgiDuplCapture {}

fn wide_name(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Fast nearest-neighbor BGRA downscale used only when `max_w`/`max_h` shrinks the desktop.
fn downscale_bgra_nearest(
    src: &[u8],
    src_pitch: usize,
    src_w: usize,
    src_h: usize,
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
) {
    let row_bytes = dst_w * 4;
    for y in 0..dst_h {
        let sy = (y * src_h) / dst_h;
        let srow = &src[sy * src_pitch..sy * src_pitch + src_w * 4];
        let drow = &mut dst[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..dst_w {
            let sx = ((x * src_w) / dst_w) * 4;
            let dx = x * 4;
            drow[dx..dx + 4].copy_from_slice(&srow[sx..sx + 4]);
        }
    }
}

impl DxgiDuplCapture {
    pub fn open(
        clock: Arc<Clock>,
        fps: u32,
        max_w: u32,
        max_h: u32,
        preferred_display: Option<&str>,
        capture_cursor: bool,
    ) -> Result<Self> {
        crate::desktop::ensure_dpi_awareness();
        let _ = crate::sync_thread_to_input_desktop();
        wake_display_and_keep_awake();
        let opened_desktop = crate::current_input_desktop_name();

        let known_displays = crate::capture_displays().unwrap_or_default();
        let primary_name = known_displays
            .iter()
            .find(|d| d.primary)
            .map(|d| d.device_name.clone());

        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
            let mut candidates: Vec<(IDXGIAdapter1, IDXGIOutput1, DXGI_OUTPUT_DESC, String)> =
                Vec::new();

            for a_idx in 0..16u32 {
                let Ok(adapter) = factory.EnumAdapters1(a_idx) else {
                    break;
                };
                for o_idx in 0..16u32 {
                    let Ok(output) = adapter.EnumOutputs(o_idx) else {
                        break;
                    };
                    let Ok(desc) = output.GetDesc() else {
                        continue;
                    };
                    if !desc.AttachedToDesktop.as_bool() {
                        continue;
                    }
                    let Ok(output1) = output.cast::<IDXGIOutput1>() else {
                        continue;
                    };
                    let name = wide_name(&desc.DeviceName);
                    candidates.push((adapter.clone(), output1, desc, name));
                }
            }

            if candidates.is_empty() {
                anyhow::bail!("DXGI 未枚举到已附加桌面的显示输出");
            }

            // Pick requested display -> primary display -> (0,0) origin -> first output.
            let chosen_idx = preferred_display
                .and_then(|req| {
                    candidates
                        .iter()
                        .position(|(_, _, _, n)| n.eq_ignore_ascii_case(req))
                })
                .or_else(|| {
                    primary_name.as_deref().and_then(|pri| {
                        candidates
                            .iter()
                            .position(|(_, _, _, n)| n.eq_ignore_ascii_case(pri))
                    })
                })
                .or_else(|| {
                    candidates.iter().position(|(_, _, d, _)| {
                        d.DesktopCoordinates.left == 0 && d.DesktopCoordinates.top == 0
                    })
                })
                .unwrap_or(0);

            let (adapter, output1, out_desc, display_name) = candidates.swap_remove(chosen_idx);
            let adapter_desc = adapter.GetDesc1().ok();
            let adapter_name = adapter_desc
                .as_ref()
                .map(|d| wide_name(&d.Description))
                .unwrap_or_else(|| "Unknown".into());

            let adapter_base: IDXGIAdapter = adapter.cast().context("cast IDXGIAdapter")?;
            let levels = [
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
                D3D_FEATURE_LEVEL_9_1,
            ];
            let mut device_opt: Option<ID3D11Device> = None;
            let mut ctx_opt: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL(0);
            D3D11CreateDevice(
                Some(&adapter_base),
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device_opt),
                Some(&mut level),
                Some(&mut ctx_opt),
            )
            .context("D3D11CreateDevice(DXGI Dupl)")?;
            let device = device_opt.ok_or_else(|| anyhow!("D3D11Device 为空"))?;
            let ctx = ctx_opt.ok_or_else(|| anyhow!("D3D11DeviceContext 为空"))?;
            if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }

            let dupl = output1
                .DuplicateOutput(&device)
                .with_context(|| format!("DuplicateOutput({display_name} on {adapter_name})"))?;

            let dupl_desc = dupl.GetDesc();
            if dupl_desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                && dupl_desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED
            {
                anyhow::bail!("DXGI 输出存在旋转 ({:?})，交由回退路径处理", dupl_desc.Rotation);
            }

            let rect = out_desc.DesktopCoordinates;
            let src_w = dupl_desc
                .ModeDesc
                .Width
                .max(rect.right.saturating_sub(rect.left).max(0) as u32);
            let src_h = dupl_desc
                .ModeDesc
                .Height
                .max(rect.bottom.saturating_sub(rect.top).max(0) as u32);
            if src_w < 64 || src_h < 64 {
                anyhow::bail!("DXGI 捕获尺寸异常 {src_w}x{src_h}");
            }

            let scale = (max_w.min(src_w) as f64 / src_w as f64)
                .min(max_h.min(src_h) as f64 / src_h as f64)
                .min(1.0);
            let dst_w = (((src_w as f64 * scale) as u32).max(2)) & !1;
            let dst_h = (((src_h as f64 * scale) as u32).max(2)) & !1;

            let st_desc = D3D11_TEXTURE2D_DESC {
                Width: src_w,
                Height: src_h,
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
            device
                .CreateTexture2D(&st_desc, None, Some(&mut st_opt))
                .context("CreateTexture2D(DXGI staging)")?;
            let staging = st_opt.ok_or_else(|| anyhow!("DXGI staging 纹理为空"))?;

            let in_system_memory = dupl_desc.DesktopImageInSystemMemory.as_bool();
            let nv12_len = dst_w as usize * dst_h as usize * 3 / 2;
            let scaled_bgra = if dst_w != src_w || dst_h != src_h {
                vec![0u8; dst_w as usize * dst_h as usize * 4]
            } else {
                Vec::new()
            };
            let matched = known_displays
                .into_iter()
                .find(|d| d.device_name.eq_ignore_ascii_case(&display_name));

            eprintln!(
                "[capture] DXGI 桌面复制就绪: adapter={adapter_name} display={display_name} src={src_w}x{src_h} dst={dst_w}x{dst_h} sysmem={in_system_memory} desktop={opened_desktop:?}"
            );

            Ok(Self {
                _device: device,
                ctx,
                dupl,
                staging,
                in_system_memory,
                display: matched,
                display_name,
                left: rect.left,
                top: rect.top,
                src_w,
                src_h,
                dst_w,
                dst_h,
                scaled_bgra,
                dirty_rects: Vec::with_capacity(32),
                move_rects: Vec::with_capacity(16),
                nv12_ring: [
                    Arc::new(vec![0u8; nv12_len]),
                    Arc::new(vec![0u8; nv12_len]),
                ],
                nv12_active: 0,
                nv12_valid: false,
                clock,
                fps: fps.max(1),
                frame_id: 0,
                last_capture_fresh: false,
                nudged_initial_frame: false,
                refine_remaining: 0,
                last_emit_at: None,
                last_fresh_at: None,
                opened_desktop,
                last_desktop_check: Instant::now(),
                capture_cursor,
                force_cursor_redraw: false,
                clean_bgra: Vec::new(),
                composited_bgra: Vec::new(),
                pointer_pos: (0, 0),
                pointer_visible: false,
                pointer_shape: Vec::new(),
                pointer_shape_info: DXGI_OUTDUPL_POINTER_SHAPE_INFO::default(),
                prev_cursor_rows: None,
            })
        }
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.fps = fps.max(1);
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) {
        if self.capture_cursor != enabled {
            self.capture_cursor = enabled;
            self.force_cursor_redraw = true;
            self.last_emit_at = None;
            if enabled {
                wake_display_and_keep_awake();
                unsafe {
                    let _ = InvalidateRect(None, None, false);
                }
            } else {
                // Free scratch buffers once cursor compositing is off (after next redraw).
                unsafe {
                    let _ = InvalidateRect(None, None, false);
                }
            }
        }
    }

    pub fn capture_display(&self) -> Option<&crate::CaptureDisplay> {
        self.display.as_ref()
    }

    pub fn display_name(&self) -> Option<&str> {
        Some(&self.display_name)
    }

    pub fn dims(&self) -> (u16, u16) {
        (self.dst_w as u16, self.dst_h as u16)
    }

    pub fn src_dims(&self) -> (u32, u32) {
        (self.src_w, self.src_h)
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    pub fn last_capture_fresh(&self) -> bool {
        self.last_capture_fresh
    }

    fn maybe_fulfill_frame_tap(&self, bgra: &[u8], pitch: usize) {
        let hub = SharedDesktopHub::global();
        if !hub.frame_tap().has_request() {
            return;
        }
        let Some(tx) = hub.frame_tap().take_if_matching(Some(&self.display_name)) else {
            return;
        };
        let row_bytes = self.src_w as usize * 4;
        let h = self.src_h as usize;
        let mut tight = vec![0u8; row_bytes * h];
        if pitch == row_bytes {
            tight.copy_from_slice(&bgra[..row_bytes * h]);
        } else {
            for y in 0..h {
                let s = y * pitch;
                let d = y * row_bytes;
                tight[d..d + row_bytes].copy_from_slice(&bgra[s..s + row_bytes]);
            }
        }
        let _ = tx.try_send(Ok(CapturedBgraFrame {
            width: self.src_w,
            height: self.src_h,
            bgra: tight,
            display: DisplayGeometry {
                name: self.display_name.clone(),
                left: self.left,
                top: self.top,
                width: self.src_w,
                height: self.src_h,
                primary: self.display.as_ref().is_none_or(|d| d.primary),
                is_virtual: false,
            },
        }));
    }

    /// Returns `Some((row_start, row_end))` if DXGI reported bounded dirty/move regions that can
    /// be converted partially in-place, or `None` when a full-frame conversion is safer.
    unsafe fn dirty_row_bounds(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) -> Option<(usize, usize)> {
        if !self.nv12_valid
            || self.dst_w != self.src_w
            || self.dst_h != self.src_h
            || Arc::strong_count(&self.nv12_ring[self.nv12_active]) != 1
            || info.TotalMetadataBufferSize == 0
        {
            return None;
        }
        let meta_bytes = info.TotalMetadataBufferSize as usize;
        let max_moves = meta_bytes / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>().max(1) + 1;
        if self.move_rects.len() < max_moves {
            self.move_rects
                .resize(max_moves, DXGI_OUTDUPL_MOVE_RECT::default());
        }
        let mut move_req = 0u32;
        if self
            .dupl
            .GetFrameMoveRects(
                (self.move_rects.len() * std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>()) as u32,
                self.move_rects.as_mut_ptr(),
                &mut move_req,
            )
            .is_err()
        {
            return None;
        }
        let move_cnt = move_req as usize / std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();

        let max_dirty = meta_bytes / std::mem::size_of::<RECT>().max(1) + 1;
        if self.dirty_rects.len() < max_dirty {
            self.dirty_rects.resize(max_dirty, RECT::default());
        }
        let mut dirty_req = 0u32;
        if self
            .dupl
            .GetFrameDirtyRects(
                (self.dirty_rects.len() * std::mem::size_of::<RECT>()) as u32,
                self.dirty_rects.as_mut_ptr(),
                &mut dirty_req,
            )
            .is_err()
        {
            return None;
        }
        let dirty_cnt = dirty_req as usize / std::mem::size_of::<RECT>();

        if move_cnt == 0 && dirty_cnt == 0 {
            return None;
        }
        let h = self.src_h as i32;
        let mut min_y = h;
        let mut max_y = 0i32;
        for m in &self.move_rects[..move_cnt] {
            min_y = min_y.min(m.DestinationRect.top.clamp(0, h));
            max_y = max_y.max(m.DestinationRect.bottom.clamp(0, h));
        }
        for r in &self.dirty_rects[..dirty_cnt] {
            min_y = min_y.min(r.top.clamp(0, h));
            max_y = max_y.max(r.bottom.clamp(0, h));
        }
        if min_y >= max_y {
            return None;
        }
        Some((min_y as usize, max_y as usize))
    }

    fn convert_bgra_to_nv12(
        &mut self,
        bgra: &[u8],
        pitch: usize,
        dirty_rows: Option<(usize, usize)>,
    ) {
        self.maybe_fulfill_frame_tap(bgra, pitch);
        let dst_w = self.dst_w as usize;
        let dst_h = self.dst_h as usize;
        if let Some((r0, r1)) = dirty_rows {
            if self.dst_w == self.src_w
                && self.dst_h == self.src_h
                && Arc::strong_count(&self.nv12_ring[self.nv12_active]) == 1
            {
                let dst_buf = Arc::make_mut(&mut self.nv12_ring[self.nv12_active]);
                media::color::xrgb8_to_nv12_bt709_rows(bgra, pitch, dst_w, dst_h, r0, r1, dst_buf);
                return;
            }
        }
        let next_slot = if Arc::strong_count(&self.nv12_ring[self.nv12_active]) == 1 {
            self.nv12_active
        } else {
            1 - self.nv12_active
        };
        let dst_buf = Arc::make_mut(&mut self.nv12_ring[next_slot]);
        if self.dst_w == self.src_w && self.dst_h == self.src_h {
            media::color::xrgb8_to_nv12_bt709(bgra, pitch, dst_w, dst_h, dst_buf);
        } else {
            downscale_bgra_nearest(
                bgra,
                pitch,
                self.src_w as usize,
                self.src_h as usize,
                &mut self.scaled_bgra,
                dst_w,
                dst_h,
            );
            media::color::xrgb8_to_nv12_bt709(&self.scaled_bgra, dst_w * 4, dst_w, dst_h, dst_buf);
        }
        self.nv12_active = next_slot;
    }

    fn save_clean_bgra(&mut self, bgra: &[u8], pitch: usize) {
        let row_bytes = self.src_w as usize * 4;
        let h = self.src_h as usize;
        let total = row_bytes * h;
        if self.clean_bgra.len() != total {
            self.clean_bgra.resize(total, 0);
        }
        if pitch == row_bytes {
            self.clean_bgra.copy_from_slice(&bgra[..total]);
        } else {
            for y in 0..h {
                let s = y * pitch;
                let d = y * row_bytes;
                self.clean_bgra[d..d + row_bytes].copy_from_slice(&bgra[s..s + row_bytes]);
            }
        }
    }

    fn current_cursor_row_bounds(&self) -> Option<(usize, usize)> {
        if !self.pointer_visible || self.pointer_shape.is_empty() {
            return None;
        }
        let shape_h = if self.pointer_shape_info.Type
            == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32
        {
            self.pointer_shape_info.Height / 2
        } else {
            self.pointer_shape_info.Height
        } as i32;
        if shape_h <= 0 {
            return None;
        }
        let h = self.src_h as i32;
        let r0 = self.pointer_pos.1.clamp(0, h) as usize;
        let r1 = (self.pointer_pos.1 + shape_h).clamp(0, h) as usize;
        (r0 < r1).then_some((r0, r1))
    }

    fn emit_from_clean_bgra(&mut self, dirty_rows: Option<(usize, usize)>) {
        let row_bytes = self.src_w as usize * 4;
        let cur_rows = if self.capture_cursor {
            self.current_cursor_row_bounds()
        } else {
            None
        };
        let combined_dirty = match (dirty_rows, self.prev_cursor_rows, cur_rows) {
            (None, _, _) => None,
            (Some(a), b, c) => {
                let mut r0 = a.0;
                let mut r1 = a.1;
                if let Some((b0, b1)) = b {
                    r0 = r0.min(b0);
                    r1 = r1.max(b1);
                }
                if let Some((c0, c1)) = c {
                    r0 = r0.min(c0);
                    r1 = r1.max(c1);
                }
                Some((r0, r1))
            }
        };
        if self.capture_cursor && cur_rows.is_some() {
            if self.composited_bgra.len() != self.clean_bgra.len() {
                self.composited_bgra.resize(self.clean_bgra.len(), 0);
            }
            self.composited_bgra.copy_from_slice(&self.clean_bgra);
            blend_dxgi_pointer_shape(
                &mut self.composited_bgra,
                self.src_w as usize,
                self.src_h as usize,
                self.pointer_pos,
                &self.pointer_shape_info,
                &self.pointer_shape,
            );
            let buf = std::mem::take(&mut self.composited_bgra);
            self.convert_bgra_to_nv12(&buf, row_bytes, combined_dirty);
            self.composited_bgra = buf;
            self.prev_cursor_rows = cur_rows;
        } else {
            let buf = std::mem::take(&mut self.clean_bgra);
            self.convert_bgra_to_nv12(&buf, row_bytes, combined_dirty);
            self.clean_bgra = buf;
            self.prev_cursor_rows = None;
        }
    }

    fn pull(&mut self, wait_ms: u32) -> Result<bool> {
        self.last_capture_fresh = false;
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            let hr = self.dupl.AcquireNextFrame(wait_ms, &mut info, &mut res);
            match hr {
                Ok(()) => {
                    let _release_guard = DuplFrameGuard(self.dupl.clone());
                    if info.LastMouseUpdateTime != 0 {
                        self.pointer_visible = info.PointerPosition.Visible.as_bool();
                        self.pointer_pos = (
                            info.PointerPosition.Position.x,
                            info.PointerPosition.Position.y,
                        );
                    }
                    if info.PointerShapeBufferSize > 0 {
                        let req = info.PointerShapeBufferSize as usize;
                        if self.pointer_shape.len() < req {
                            self.pointer_shape.resize(req, 0);
                        }
                        let mut required = 0u32;
                        let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                        if self
                            .dupl
                            .GetFramePointerShape(
                                self.pointer_shape.len() as u32,
                                self.pointer_shape.as_mut_ptr().cast(),
                                &mut required,
                                &mut shape_info,
                            )
                            .is_ok()
                        {
                            self.pointer_shape.truncate(required as usize);
                            self.pointer_shape_info = shape_info;
                        }
                    }

                    let desktop_updated = !self.nv12_valid
                        || info.LastPresentTime != 0
                        || info.AccumulatedFrames != 0;
                    let pointer_updated =
                        self.capture_cursor && info.LastMouseUpdateTime != 0 && self.nv12_valid;

                    // Ignore pure mouse-pointer updates unless cursor compositing is active.
                    if !desktop_updated && !pointer_updated && !self.force_cursor_redraw {
                        return Ok(false);
                    }

                    if !desktop_updated && !self.clean_bgra.is_empty() {
                        let cur_rows = self.current_cursor_row_bounds();
                        let dirty = match (self.prev_cursor_rows, cur_rows) {
                            (Some((a0, a1)), Some((b0, b1))) => Some((a0.min(b0), a1.max(b1))),
                            (Some(r), None) | (None, Some(r)) => Some(r),
                            (None, None) => None,
                        };
                        self.force_cursor_redraw = false;
                        self.emit_from_clean_bgra(dirty);
                        self.last_capture_fresh = true;
                        self.last_fresh_at = Some(Instant::now());
                        self.refine_remaining = 1;
                        return Ok(true);
                    }

                    let dirty_rows = self.dirty_row_bounds(&info);
                    let mut converted = false;
                    if self.in_system_memory {
                        if let Ok(mapped) = self.dupl.MapDesktopSurface() {
                            let pitch = mapped.Pitch as usize;
                            let bytes = pitch * self.src_h as usize;
                            if !mapped.pBits.is_null() && pitch >= self.src_w as usize * 4 {
                                let slice = std::slice::from_raw_parts(mapped.pBits, bytes);
                                if self.capture_cursor || self.prev_cursor_rows.is_some() {
                                    self.save_clean_bgra(slice, pitch);
                                    self.emit_from_clean_bgra(dirty_rows);
                                } else {
                                    self.convert_bgra_to_nv12(slice, pitch, dirty_rows);
                                }
                                converted = true;
                            }
                            let _ = self.dupl.UnMapDesktopSurface();
                        } else {
                            // Disable sysmem fast path after first unsupported error.
                            self.in_system_memory = false;
                        }
                    }

                    if !converted {
                        let desktop_res =
                            res.ok_or_else(|| anyhow!("DXGI AcquireNextFrame 返回空资源"))?;
                        let tex: ID3D11Texture2D =
                            desktop_res.cast().context("cast ID3D11Texture2D")?;
                        let mut desc = D3D11_TEXTURE2D_DESC::default();
                        tex.GetDesc(&mut desc);
                        if desc.Width != self.src_w || desc.Height != self.src_h {
                            return Err(anyhow!(
                                "WGC size changed (DXGI texture {}x{} != {}x{})",
                                desc.Width,
                                desc.Height,
                                self.src_w,
                                self.src_h
                            ));
                        }
                        self.ctx.CopyResource(&self.staging, &tex);
                        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                        self.ctx
                            .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
                            .context("Map(DXGI staging)")?;
                        let pitch = map.RowPitch as usize;
                        let bgra = std::slice::from_raw_parts(
                            map.pData as *const u8,
                            pitch * self.src_h as usize,
                        );
                        if self.capture_cursor || self.prev_cursor_rows.is_some() {
                            self.save_clean_bgra(bgra, pitch);
                            self.ctx.Unmap(&self.staging, 0);
                            self.emit_from_clean_bgra(dirty_rows);
                        } else {
                            self.convert_bgra_to_nv12(bgra, pitch, dirty_rows);
                            self.ctx.Unmap(&self.staging, 0);
                        }
                    }

                    self.force_cursor_redraw = false;
                    self.nv12_valid = true;
                    self.last_capture_fresh = true;
                    self.last_fresh_at = Some(Instant::now());
                    self.refine_remaining = 1;
                    Ok(true)
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    if self.force_cursor_redraw && self.nv12_valid && !self.clean_bgra.is_empty() {
                        self.force_cursor_redraw = false;
                        self.emit_from_clean_bgra(None);
                        self.last_capture_fresh = true;
                        self.last_fresh_at = Some(Instant::now());
                        self.refine_remaining = 1;
                        return Ok(true);
                    }
                    Ok(false)
                }
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => Err(anyhow!(
                    "WGC size changed (DXGI Desktop Duplication access lost)"
                )),
                Err(e) => Err(anyhow!("WGC size changed (DXGI AcquireNextFrame: {e})")),
            }
        }
    }

    pub fn next_frame_with_refresh(
        &mut self,
        deadline: Instant,
        refresh_pending: bool,
    ) -> Result<Option<(GpuFrame, FrameMeta)>> {
        if self.last_desktop_check.elapsed() >= Duration::from_millis(300) {
            self.last_desktop_check = Instant::now();
            let cur = crate::current_input_desktop_name();
            if cur != self.opened_desktop {
                return Err(anyhow!(
                    "WGC size changed (desktop switched {:?} -> {:?})",
                    self.opened_desktop,
                    cur
                ));
            }
        }

        let period = Duration::from_secs_f64(1.0 / f64::from(self.fps.max(1)));
        if !refresh_pending {
            // Leave comfortable headroom before DWM's 60Hz VSync so we never skip a present tick,
            // while still throttling 120/144/240Hz displays cleanly to the requested `self.fps`.
            let min_gap = period.mul_f64(0.65);
            if let Some(prev) = self.last_emit_at {
                let earliest = prev + min_gap;
                if Instant::now() < earliest {
                    media::synthetic::wait_until(earliest);
                }
            }
        }

        let now = Instant::now();
        let wait_ms = deadline
            .checked_duration_since(now)
            .map_or(1, |d| ((d.as_micros() + 999) / 1000).clamp(1, 16) as u32);
        let mut capture_fresh = self.pull(wait_ms)?;
        if !self.nv12_valid && !capture_fresh && !self.nudged_initial_frame {
            self.nudged_initial_frame = true;
            wake_display_and_keep_awake();
            unsafe {
                let _ = InvalidateRect(None, None, false);
            }
            capture_fresh = self.pull(80)?;
            // If the desktop is completely static (no DWM present since connect), grab a single
            // GDI bootstrap frame so the viewer immediately displays the desktop instead of black.
            if !capture_fresh && self.bootstrap_initial_frame_gdi() {
                capture_fresh = true;
            }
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

        let id = self.frame_id;
        self.frame_id += 1;
        Ok(Some((
            GpuFrame::CpuNv12(CpuNv12 {
                data: Arc::clone(&self.nv12_ring[self.nv12_active]),
                width: self.dst_w as u16,
                height: self.dst_h as u16,
            }),
            FrameMeta {
                frame_id: id,
                pts_us: self.clock.now_us(),
                idr: false,
            },
        )))
    }

    /// One-shot GDI snapshot used strictly to populate the first frame when connecting to an
    /// already-static desktop before any DWM Present fires on DXGI Desktop Duplication.
    fn bootstrap_initial_frame_gdi(&mut self) -> bool {
        let _ = crate::sync_thread_to_input_desktop();
        unsafe {
            let screen_dc = GetDC(Some(HWND::default()));
            if screen_dc.is_invalid() {
                return false;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(Some(HWND::default()), screen_dc);
                return false;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.src_w as i32,
                    biHeight: -(self.src_h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let ok = match CreateDIBSection(
                Some(screen_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(hbmp) if !hbmp.is_invalid() && !bits.is_null() => {
                    let prev = SelectObject(mem_dc, HGDIOBJ(hbmp.0));
                    let blt = !prev.is_invalid()
                        && BitBlt(
                            mem_dc,
                            0,
                            0,
                            self.src_w as i32,
                            self.src_h as i32,
                            Some(screen_dc),
                            self.left,
                            self.top,
                            SRCCOPY,
                        )
                        .is_ok();
                    if blt {
                        let pitch = self.src_w as usize * 4;
                        let bgra = std::slice::from_raw_parts(
                            bits.cast::<u8>(),
                            pitch * self.src_h as usize,
                        );
                        if self.capture_cursor {
                            self.save_clean_bgra(bgra, pitch);
                            self.emit_from_clean_bgra(None);
                        } else {
                            self.convert_bgra_to_nv12(bgra, pitch, None);
                        }
                        self.nv12_valid = true;
                        self.last_capture_fresh = true;
                        self.last_fresh_at = Some(Instant::now());
                        self.refine_remaining = 1;
                    }
                    if !prev.is_invalid() {
                        let _ = SelectObject(mem_dc, prev);
                    }
                    let _ = DeleteObject(HGDIOBJ(hbmp.0));
                    blt
                }
                _ => false,
            };
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(Some(HWND::default()), screen_dc);
            ok
        }
    }
}

impl Drop for DxgiDuplCapture {
    fn drop(&mut self) {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

fn blend_dxgi_pointer_shape(
    bgra: &mut [u8],
    frame_w: usize,
    frame_h: usize,
    pos: (i32, i32),
    info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    shape: &[u8],
) {
    let shape_w = info.Width as usize;
    let pitch = info.Pitch as usize;
    if shape_w == 0 || pitch == 0 || shape.is_empty() {
        return;
    }
    let row_bytes = frame_w * 4;
    if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        let shape_h = (info.Height / 2) as usize;
        if shape_h == 0 || shape.len() < pitch * shape_h * 2 {
            return;
        }
        for sy in 0..shape_h {
            let dy = pos.1 + sy as i32;
            if dy < 0 || dy >= frame_h as i32 {
                continue;
            }
            let and_row = sy * pitch;
            let xor_row = (sy + shape_h) * pitch;
            let dst_row = dy as usize * row_bytes;
            for sx in 0..shape_w {
                let dx = pos.0 + sx as i32;
                if dx < 0 || dx >= frame_w as i32 {
                    continue;
                }
                let byte_idx = sx >> 3;
                if byte_idx >= pitch {
                    break;
                }
                let bit = 0x80u8 >> (sx & 7);
                let and_bit = (shape[and_row + byte_idx] & bit) != 0;
                let xor_bit = (shape[xor_row + byte_idx] & bit) != 0;
                if and_bit && !xor_bit {
                    continue;
                }
                let off = dst_row + dx as usize * 4;
                let and_mask = if and_bit { 0xFF } else { 0x00 };
                let xor_mask = if xor_bit { 0xFF } else { 0x00 };
                bgra[off] = (bgra[off] & and_mask) ^ xor_mask;
                bgra[off + 1] = (bgra[off + 1] & and_mask) ^ xor_mask;
                bgra[off + 2] = (bgra[off + 2] & and_mask) ^ xor_mask;
            }
        }
    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
        let shape_h = info.Height as usize;
        if shape_h == 0 || shape.len() < pitch * shape_h {
            return;
        }
        for sy in 0..shape_h {
            let dy = pos.1 + sy as i32;
            if dy < 0 || dy >= frame_h as i32 {
                continue;
            }
            let src_row = sy * pitch;
            let dst_row = dy as usize * row_bytes;
            for sx in 0..shape_w {
                let dx = pos.0 + sx as i32;
                if dx < 0 || dx >= frame_w as i32 {
                    continue;
                }
                let s = src_row + sx * 4;
                if s + 4 > shape.len() {
                    break;
                }
                let a = shape[s + 3] as u32;
                if a == 0 {
                    continue;
                }
                let d = dst_row + dx as usize * 4;
                if a == 255 {
                    bgra[d] = shape[s];
                    bgra[d + 1] = shape[s + 1];
                    bgra[d + 2] = shape[s + 2];
                } else {
                    let inv = 255 - a;
                    bgra[d] = ((shape[s] as u32 * a + bgra[d] as u32 * inv) / 255) as u8;
                    bgra[d + 1] = ((shape[s + 1] as u32 * a + bgra[d + 1] as u32 * inv) / 255) as u8;
                    bgra[d + 2] = ((shape[s + 2] as u32 * a + bgra[d + 2] as u32 * inv) / 255) as u8;
                }
            }
        }
    } else if info.Type == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
        let shape_h = info.Height as usize;
        if shape_h == 0 || shape.len() < pitch * shape_h {
            return;
        }
        for sy in 0..shape_h {
            let dy = pos.1 + sy as i32;
            if dy < 0 || dy >= frame_h as i32 {
                continue;
            }
            let src_row = sy * pitch;
            let dst_row = dy as usize * row_bytes;
            for sx in 0..shape_w {
                let dx = pos.0 + sx as i32;
                if dx < 0 || dx >= frame_w as i32 {
                    continue;
                }
                let s = src_row + sx * 4;
                if s + 4 > shape.len() {
                    break;
                }
                let mask = shape[s + 3];
                let d = dst_row + dx as usize * 4;
                if mask != 0 {
                    bgra[d] ^= shape[s];
                    bgra[d + 1] ^= shape[s + 1];
                    bgra[d + 2] ^= shape[s + 2];
                } else {
                    bgra[d] = shape[s];
                    bgra[d + 1] = shape[s + 1];
                    bgra[d + 2] = shape[s + 2];
                }
            }
        }
    }
}

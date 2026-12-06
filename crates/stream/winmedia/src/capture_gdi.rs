//! GDI `BitBlt` fallback capture for Windows secure desktops (`Winlogon` lock screen / UAC prompts)
//! and GPU-less KVM virtual displays (e.g. `Red Hat VirtIO GPU DOD controller`) where WinRT WGC
//! cannot attach. Automatically triggers a seamless reopen back to WGC as soon as Windows returns
//! from `Winlogon` to the unlocked `Default` desktop.

use anyhow::{anyhow, Result};
use media::{CpuNv12, FrameMeta, GpuFrame};
use metrics::Clock;
use session::desktop_bridge::{CapturedBgraFrame, DisplayGeometry, SharedDesktopHub};
use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, CURSORINFO, CURSOR_SHOWING,
    DI_NORMAL, HICON, ICONINFO, SM_CXSCREEN, SM_CYSCREEN,
};

struct ScreenDcGuard(HDC);
impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = ReleaseDC(Some(HWND::default()), self.0);
            }
        }
    }
}

struct PersistentDib {
    mem_dc: HDC,
    hbmp: HBITMAP,
    prev: HGDIOBJ,
    bits: *mut u8,
    byte_len: usize,
}

impl PersistentDib {
    fn new(width: u32, height: u32) -> Result<Self> {
        unsafe {
            let screen_dc = GetDC(Some(HWND::default()));
            if screen_dc.is_invalid() {
                anyhow::bail!("GetDC(screen) failed");
            }
            let _screen_guard = ScreenDcGuard(screen_dc);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                anyhow::bail!("CreateCompatibleDC failed");
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbmp = match CreateDIBSection(
                Some(screen_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            ) {
                Ok(h) if !h.is_invalid() && !bits.is_null() => h,
                Ok(_) => {
                    let _ = DeleteDC(mem_dc);
                    anyhow::bail!("CreateDIBSection returned null");
                }
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    anyhow::bail!("CreateDIBSection failed: {e}");
                }
            };
            let prev = SelectObject(mem_dc, HGDIOBJ(hbmp.0));
            if prev.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
                let _ = DeleteDC(mem_dc);
                anyhow::bail!("SelectObject(DIB) failed");
            }
            Ok(Self {
                mem_dc,
                hbmp,
                prev,
                bits: bits.cast::<u8>(),
                byte_len: width as usize * height as usize * 4,
            })
        }
    }

    fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.byte_len) }
    }
}

impl Drop for PersistentDib {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.prev.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.prev);
                }
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.hbmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            }
        }
    }
}

pub(crate) struct GdiFallbackCapture {
    display: Option<crate::CaptureDisplay>,
    display_name: String,
    left: i32,
    top: i32,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    clock: Arc<Clock>,
    fps: u32,
    frame_id: u64,
    dib: PersistentDib,
    nv12_ring: [Arc<Vec<u8>>; 2],
    nv12_active: usize,
    started_on_secure: bool,
    capture_cursor: bool,
    last_emit_at: Option<Instant>,
    last_desktop_check: Instant,
    last_capture_fresh: bool,
}

impl GdiFallbackCapture {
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
        let started_on_secure = crate::is_input_desktop_secure();

        let matched = crate::capture_displays().ok().and_then(|list| {
            if let Some(req) = preferred_display {
                if let Some(found) = list
                    .iter()
                    .find(|d| d.device_name.eq_ignore_ascii_case(req))
                    .cloned()
                {
                    return Some(found);
                }
            }
            list.iter()
                .find(|d| d.primary)
                .cloned()
                .or_else(|| list.into_iter().next())
        });

        let (display_name, left, top, src_w, src_h) = if let Some(ref d) = matched {
            (d.device_name.clone(), d.left, d.top, d.width, d.height)
        } else {
            let (w, h) = unsafe {
                (
                    GetSystemMetrics(SM_CXSCREEN).max(0) as u32,
                    GetSystemMetrics(SM_CYSCREEN).max(0) as u32,
                )
            };
            if w < 64 || h < 64 {
                anyhow::bail!("GDI 安全桌面采集未能获取有效屏幕分辨率 ({w}x{h})");
            }
            let name = crate::current_input_desktop_name().unwrap_or_else(|| "Primary".into());
            (name, 0, 0, w, h)
        };

        let scale = (max_w.min(src_w) as f64 / src_w as f64)
            .min(max_h.min(src_h) as f64 / src_h as f64)
            .min(1.0);
        let dst_w = (((src_w as f64 * scale) as u32).max(2)) & !1;
        let dst_h = (((src_h as f64 * scale) as u32).max(2)) & !1;

        let dib = PersistentDib::new(dst_w, dst_h)?;
        let nv12_len = dst_w as usize * dst_h as usize * 3 / 2;

        eprintln!(
            "[capture] GDI 采集就绪: display={display_name} src={src_w}x{src_h} dst={dst_w}x{dst_h} secure_desktop={started_on_secure}"
        );

        Ok(Self {
            display: matched,
            display_name,
            left,
            top,
            src_w,
            src_h,
            dst_w,
            dst_h,
            clock,
            fps: fps.clamp(1, 60),
            frame_id: 0,
            dib,
            nv12_ring: [
                Arc::new(vec![0u8; nv12_len]),
                Arc::new(vec![0u8; nv12_len]),
            ],
            nv12_active: 0,
            started_on_secure,
            capture_cursor,
            last_emit_at: None,
            last_desktop_check: Instant::now(),
            last_capture_fresh: false,
        })
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.fps = fps.clamp(1, 60);
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) {
        self.capture_cursor = enabled;
        self.last_emit_at = None;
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

    fn capture_into_bgra(&mut self) -> Result<()> {
        let _ = crate::sync_thread_to_input_desktop();
        unsafe {
            let screen_dc = GetDC(Some(HWND::default()));
            if screen_dc.is_invalid() {
                anyhow::bail!("GetDC(screen) failed");
            }
            let _screen_guard = ScreenDcGuard(screen_dc);

            let blit_ok = if self.dst_w == self.src_w && self.dst_h == self.src_h {
                BitBlt(
                    self.dib.mem_dc,
                    0,
                    0,
                    self.dst_w as i32,
                    self.dst_h as i32,
                    Some(screen_dc),
                    self.left,
                    self.top,
                    SRCCOPY,
                )
                .is_ok()
            } else {
                let _ = SetStretchBltMode(self.dib.mem_dc, HALFTONE);
                StretchBlt(
                    self.dib.mem_dc,
                    0,
                    0,
                    self.dst_w as i32,
                    self.dst_h as i32,
                    Some(screen_dc),
                    self.left,
                    self.top,
                    self.src_w as i32,
                    self.src_h as i32,
                    SRCCOPY,
                )
                .as_bool()
            };
            if !blit_ok {
                anyhow::bail!("GDI BitBlt/StretchBlt failed");
            }
            if self.capture_cursor {
                draw_gdi_cursor(
                    self.dib.mem_dc,
                    self.left,
                    self.top,
                    self.src_w,
                    self.src_h,
                    self.dst_w,
                    self.dst_h,
                );
            }
        }
        Ok(())
    }

    fn maybe_fulfill_frame_tap(&self) {
        let hub = SharedDesktopHub::global();
        if !hub.frame_tap().has_request() {
            return;
        }
        let Some(tx) = hub.frame_tap().take_if_matching(Some(&self.display_name)) else {
            return;
        };
        let _ = tx.try_send(Ok(CapturedBgraFrame {
            width: self.dst_w,
            height: self.dst_h,
            bgra: self.dib.as_slice().to_vec(),
            display: DisplayGeometry {
                name: self.display_name.clone(),
                left: self.left,
                top: self.top,
                width: self.src_w,
                height: self.src_h,
                primary: true,
                is_virtual: false,
            },
        }));
    }

    pub fn next_frame_with_refresh(
        &mut self,
        deadline: Instant,
        refresh_pending: bool,
    ) -> Result<Option<(GpuFrame, FrameMeta)>> {
        let period = Duration::from_secs_f64(1.0 / f64::from(self.fps.max(1)));
        if !refresh_pending {
            if let Some(prev) = self.last_emit_at {
                let earliest = prev + period;
                if Instant::now() < earliest {
                    media::synthetic::wait_until(earliest.min(deadline));
                }
            }
        }
        // If we opened on Winlogon lock screen and user just unlocked into Default desktop,
        // signal SizeChanged so stream-host seamlessly upgrades to GPU WGC 60fps!
        if self.last_desktop_check.elapsed() >= Duration::from_millis(300) {
            self.last_desktop_check = Instant::now();
            if self.started_on_secure && !crate::is_input_desktop_secure() {
                return Err(anyhow!(
                    "WGC size changed (desktop unlocked Winlogon -> Default)"
                ));
            }
        }

        if let Err(err) = self.capture_into_bgra() {
            // Transient error during desktop switch: avoid crashing the session immediately.
            self.last_capture_fresh = false;
            if self.frame_id == 0 {
                return Err(err);
            }
            return Ok(None);
        }

        self.maybe_fulfill_frame_tap();
        let w = self.dst_w as usize;
        let h = self.dst_h as usize;
        let next_slot = if Arc::strong_count(&self.nv12_ring[self.nv12_active]) == 1 {
            self.nv12_active
        } else {
            1 - self.nv12_active
        };
        let dst_buf = Arc::make_mut(&mut self.nv12_ring[next_slot]);
        media::color::xrgb8_to_nv12_bt709(self.dib.as_slice(), w * 4, w, h, dst_buf);
        self.nv12_active = next_slot;

        self.last_capture_fresh = true;
        self.last_emit_at = Some(Instant::now());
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
}

unsafe fn draw_gdi_cursor(
    mem_dc: HDC,
    left: i32,
    top: i32,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) {
    let mut ci = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if GetCursorInfo(&mut ci).is_err()
        || (ci.flags.0 & CURSOR_SHOWING.0) == 0
        || ci.hCursor.is_invalid()
    {
        return;
    }
    let mut hot_x = 0i32;
    let mut hot_y = 0i32;
    let mut ii = ICONINFO::default();
    if GetIconInfo(HICON(ci.hCursor.0), &mut ii).is_ok() {
        hot_x = ii.xHotspot as i32;
        hot_y = ii.yHotspot as i32;
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
    }
    let rel_x = ci.ptScreenPos.x - left - hot_x;
    let rel_y = ci.ptScreenPos.y - top - hot_y;
    if rel_x < -128 || rel_y < -128 || rel_x >= src_w as i32 || rel_y >= src_h as i32 {
        return;
    }
    let draw_x = ((rel_x as i64 * dst_w as i64) / src_w.max(1) as i64) as i32;
    let draw_y = ((rel_y as i64 * dst_h as i64) / src_h.max(1) as i64) as i32;
    let _ = DrawIconEx(
        mem_dc,
        draw_x,
        draw_y,
        HICON(ci.hCursor.0),
        0,
        0,
        0,
        None,
        DI_NORMAL,
    );
}

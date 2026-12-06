//! Native Windows screen snapshot engine:
//! - When `stream-host` is actively streaming on the requested display, taps a single BGRA
//!   frame from the live WGC pipeline (zero duplicate capture session).
//! - Otherwise (or if the desktop is static), captures a single frame on demand via Win32 GDI
//!   `BitBlt` (`SRCCOPY | CAPTUREBLT`) and encodes directly to JPEG via Windows Imaging Component (WIC).

use anyhow::{anyhow, Context, Result};
use session::desktop_bridge::{CapturedBgraFrame, DisplayGeometry, SharedDesktopHub};
use std::borrow::Cow;
use std::time::Duration;
use windows::core::PWSTR;
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream, IPropertyBag2, PROPBAG2,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STATFLAG_NONAME,
    STATSTG,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::Variant::VARIANT;

/// Result of a single-frame Windows screenshot ready for base64 RPC transport.
#[derive(Clone, Debug)]
pub struct ScreenSnapshot {
    pub jpeg_bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
    pub screen_width: u32,
    pub screen_height: u32,
    pub display: DisplayGeometry,
    pub source: &'static str,
}

/// Captures a single screenshot of the resolved target display and encodes it as JPEG.
pub fn capture_display_jpeg(
    hub: &SharedDesktopHub,
    display_name: Option<&str>,
    max_long_edge: u32,
    quality: u8,
) -> Result<ScreenSnapshot> {
    crate::desktop::ensure_dpi_awareness();
    let max_edge = max_long_edge.clamp(320, 3840);
    let quality = quality.clamp(30, 95);
    let preferred = hub.resolve_target_display(display_name);

    // Path 1: If 60fps streaming is active on the matching display, tap one live WGC frame.
    let (frame, source) = if hub.is_stream_active() {
        let active = hub.active_display();
        let can_tap = match (preferred.as_deref(), active.as_deref()) {
            (None, _) => true,
            (Some(req), Some(act)) => req.eq_ignore_ascii_case(act),
            (Some(_), None) => false,
        };
        if can_tap {
            let rx = hub
                .frame_tap()
                .request(preferred.clone(), Duration::from_millis(85));
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(live)) if !live.bgra.is_empty() && live.width > 0 && live.height > 0 => {
                    (live, "stream_wgc")
                }
                _ => {
                    hub.frame_tap().cancel_if_expired();
                    (capture_display_bgra_gdi(hub, preferred.as_deref())?, "win32_gdi")
                }
            }
        } else {
            (capture_display_bgra_gdi(hub, preferred.as_deref())?, "win32_gdi")
        }
    } else {
        (capture_display_bgra_gdi(hub, preferred.as_deref())?, "win32_gdi")
    };

    let screen_width = frame.display.width.max(frame.width);
    let screen_height = frame.display.height.max(frame.height);
    let (mut out_w, mut out_h, bgra) =
        downscale_bgra_if_needed(&frame.bgra, frame.width, frame.height, max_edge);
    let mut jpeg_bytes = encode_bgra_to_jpeg_wic(bgra.as_ref(), out_w, out_h, quality)?;

    // Ensure complex 4K wallpapers stay safely under the 2.5 MB RPC payload ceiling.
    if jpeg_bytes.len() > 2_200_000 && quality > 55 {
        jpeg_bytes = encode_bgra_to_jpeg_wic(bgra.as_ref(), out_w, out_h, 55)?;
    }
    if jpeg_bytes.len() > 2_350_000 && out_w.max(out_h) > 1600 {
        let (sw, sh, smaller) = downscale_bgra_if_needed(&frame.bgra, frame.width, frame.height, 1600);
        out_w = sw;
        out_h = sh;
        jpeg_bytes = encode_bgra_to_jpeg_wic(smaller.as_ref(), out_w, out_h, 55)?;
    }

    Ok(ScreenSnapshot {
        jpeg_bytes,
        mime: "image/jpeg",
        width: out_w,
        height: out_h,
        screen_width,
        screen_height,
        display: frame.display,
        source,
    })
}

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

struct MemDcGuard(HDC);
impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct SelectedObjGuard {
    dc: HDC,
    prev: HGDIOBJ,
}
impl Drop for SelectedObjGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() && !self.prev.is_invalid() {
            unsafe {
                let _ = SelectObject(self.dc, self.prev);
            }
        }
    }
}

fn capture_display_bgra_gdi(
    hub: &SharedDesktopHub,
    preferred_display: Option<&str>,
) -> Result<CapturedBgraFrame> {
    if crate::is_session_off_console() {
        let _ = crate::ensure_console_session();
    }
    let _ = crate::sync_thread_to_input_desktop();
    let display = match crate::desktop::resolve_display(hub, preferred_display) {
        Ok(d) => d,
        Err(_) => {
            // On Winlogon secure desktop, EnumDisplayMonitors may return empty; fall back to primary screen metrics.
            let (w, h) = unsafe {
                (
                    windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                        windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
                    )
                    .max(0) as u32,
                    windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                        windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
                    )
                    .max(0) as u32,
                )
            };
            if w == 0 || h == 0 {
                anyhow::bail!("未检测到可用的 Windows 活动显示器");
            }
            DisplayGeometry {
                name: "Winlogon".into(),
                left: 0,
                top: 0,
                width: w,
                height: h,
                primary: true,
                is_virtual: false,
            }
        }
    };
    let w = display.width;
    let h = display.height;
    if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
        anyhow::bail!("显示器尺寸无效: {w}x{h}");
    }

    unsafe {
        let screen_dc = GetDC(Some(HWND::default()));
        if screen_dc.is_invalid() {
            anyhow::bail!("GetDC(screen) 失败（可能运行在无交互桌面的 Session 0）");
        }
        let _screen_guard = ScreenDcGuard(screen_dc);

        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            anyhow::bail!("CreateCompatibleDC 失败");
        }
        let _mem_guard = MemDcGuard(mem_dc);

        let hbmp = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
        if hbmp.is_invalid() {
            anyhow::bail!("CreateCompatibleBitmap 失败");
        }
        let _bmp_guard = BitmapGuard(hbmp);

        let prev = SelectObject(mem_dc, HGDIOBJ(hbmp.0));
        if prev.is_invalid() {
            anyhow::bail!("SelectObject 失败");
        }
        let _sel_guard = SelectedObjGuard { dc: mem_dc, prev };

        BitBlt(
            mem_dc,
            0,
            0,
            w as i32,
            h as i32,
            Some(screen_dc),
            display.left,
            display.top,
            SRCCOPY | CAPTUREBLT,
        )
        .context("BitBlt 截屏失败（可能处于锁屏/安全桌面/UAC 界面）")?;

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down BGRA
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let lines = GetDIBits(
            mem_dc,
            hbmp,
            0,
            h,
            Some(bgra.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        if lines == 0 {
            anyhow::bail!("GetDIBits 读取像素失败");
        }
        Ok(CapturedBgraFrame {
            width: w,
            height: h,
            bgra,
            display,
        })
    }
}

fn downscale_bgra_if_needed<'a>(
    src: &'a [u8],
    w: u32,
    h: u32,
    max_long_edge: u32,
) -> (u32, u32, Cow<'a, [u8]>) {
    let long_edge = w.max(h);
    if long_edge <= max_long_edge || w == 0 || h == 0 {
        return (w, h, Cow::Borrowed(src));
    }
    let scale = f64::from(max_long_edge) / f64::from(long_edge);
    let dst_w = ((f64::from(w) * scale).round() as u32).max(1);
    let dst_h = ((f64::from(h) * scale).round() as u32).max(1);

    let sw = w as usize;
    let sh = h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;

    // Precompute horizontal bilinear LUT with 8-bit fixed-point weights (0..=256).
    let mut x_lut: Vec<(usize, usize, u32)> = Vec::with_capacity(dw);
    for dx in 0..dw {
        let fx = (dx as f64 + 0.5) * (sw as f64) / (dw as f64) - 0.5;
        let x0 = fx.floor().clamp(0.0, (sw - 1) as f64) as usize;
        let x1 = (x0 + 1).min(sw - 1);
        let wx = ((fx - x0 as f64).clamp(0.0, 1.0) * 256.0).round() as u32;
        x_lut.push((x0 * 4, x1 * 4, wx));
    }

    let mut dst = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let fy = (dy as f64 + 0.5) * (sh as f64) / (dh as f64) - 0.5;
        let y0 = fy.floor().clamp(0.0, (sh - 1) as f64) as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = ((fy - y0 as f64).clamp(0.0, 1.0) * 256.0).round() as u32;
        let wy0 = 256 - wy;

        let row0 = &src[y0 * sw * 4..(y0 + 1) * sw * 4];
        let row1 = &src[y1 * sw * 4..(y1 + 1) * sw * 4];
        let out_row = &mut dst[dy * dw * 4..(dy + 1) * dw * 4];

        for (dx, &(o0, o1, wx)) in x_lut.iter().enumerate() {
            let wx0 = 256 - wx;
            let out = dx * 4;
            for c in 0..3 {
                let top = u32::from(row0[o0 + c]) * wx0 + u32::from(row0[o1 + c]) * wx;
                let bot = u32::from(row1[o0 + c]) * wx0 + u32::from(row1[o1 + c]) * wx;
                out_row[out + c] = ((top * wy0 + bot * wy + 32_768) >> 16).min(255) as u8;
            }
            out_row[out + 3] = 255;
        }
    }
    (dst_w, dst_h, Cow::Owned(dst))
}

fn encode_bgra_to_jpeg_wic(bgra: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>> {
    let pixel_count = (w as usize).saturating_mul(h as usize);
    if pixel_count == 0 || bgra.len() < pixel_count * 4 {
        anyhow::bail!("BGRA 像素缓冲长度不足");
    }

    // Convert 32bpp BGRA -> 24bpp BGR (4-byte aligned stride) accepted natively by WIC JPEG encoder.
    let stride = ((w as usize) * 3 + 3) & !3;
    let mut bgr = vec![0u8; stride * (h as usize)];
    for y in 0..(h as usize) {
        let src_row = &bgra[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
        let dst_row = &mut bgr[y * stride..y * stride + (w as usize) * 3];
        for x in 0..(w as usize) {
            let s = x * 4;
            let d = x * 3;
            dst_row[d] = src_row[s];
            dst_row[d + 1] = src_row[s + 1];
            dst_row[d + 2] = src_row[s + 2];
        }
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .context("创建 IWICImagingFactory 失败")?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .context("CreateStreamOnHGlobal 失败")?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
            .context("创建 WIC JPEG 编码器失败")?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .context("初始化 WIC JPEG 编码器失败")?;

        let mut frame_opt: Option<IWICBitmapFrameEncode> = None;
        let mut props_opt: Option<IPropertyBag2> = None;
        encoder
            .CreateNewFrame(&mut frame_opt, &mut props_opt)
            .context("CreateNewFrame 失败")?;
        let frame = frame_opt.ok_or_else(|| anyhow!("WIC frame 为空"))?;

        if let Some(ref props) = props_opt {
            let mut prop_name: Vec<u16> = "ImageQuality\0".encode_utf16().collect();
            let bag = PROPBAG2 {
                pstrName: PWSTR(prop_name.as_mut_ptr()),
                ..Default::default()
            };
            let q_val = VARIANT::from(f32::from(quality) / 100.0f32);
            let _ = props.Write(1, &bag, &q_val);
        }

        if let Some(ref props) = props_opt {
            frame.Initialize(props).context("WIC frame.Initialize")?;
        } else {
            frame.Initialize(None).context("WIC frame.Initialize")?;
        }
        frame.SetSize(w, h).context("WIC frame.SetSize")?;
        let mut pixel_format = GUID_WICPixelFormat24bppBGR;
        frame
            .SetPixelFormat(&mut pixel_format)
            .context("WIC frame.SetPixelFormat")?;
        frame
            .WritePixels(h, stride as u32, &bgr)
            .context("WIC frame.WritePixels")?;
        frame.Commit().context("WIC frame.Commit")?;
        encoder.Commit().context("WIC encoder.Commit")?;

        let mut stat = STATSTG::default();
        stream
            .Stat(&mut stat, STATFLAG_NONAME)
            .context("IStream.Stat")?;
        let size = usize::try_from(stat.cbSize).context("JPEG 大小溢出")?;
        if size == 0 {
            anyhow::bail!("WIC JPEG 编码结果为空");
        }
        let hglobal = GetHGlobalFromStream(&stream).context("GetHGlobalFromStream")?;
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            anyhow::bail!("GlobalLock 失败");
        }
        let out = std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(hglobal);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_borrows_when_within_limit_and_scales_cleanly_above() {
        let mut solid = vec![0u8; 4 * 4 * 4];
        for px in solid.chunks_exact_mut(4) {
            px.copy_from_slice(&[30, 120, 210, 255]);
        }
        let (w, h, borrowed) = downscale_bgra_if_needed(&solid, 4, 4, 1600);
        assert_eq!((w, h), (4, 4));
        assert!(matches!(borrowed, Cow::Borrowed(_)));

        let mut big = vec![0u8; 16 * 8 * 4];
        for px in big.chunks_exact_mut(4) {
            px.copy_from_slice(&[40, 100, 200, 255]);
        }
        let (dw, dh, scaled) = downscale_bgra_if_needed(&big, 16, 8, 8);
        assert_eq!((dw, dh), (8, 4));
        assert!(matches!(scaled, Cow::Owned(_)));
        assert_eq!(scaled.len(), 8 * 4 * 4);
        for px in scaled.chunks_exact(4) {
            assert_eq!(px, &[40, 100, 200, 255]);
        }
    }

    #[test]
    fn wic_jpeg_encoder_produces_valid_jpeg_header() {
        let mut bgra = vec![0u8; 32 * 24 * 4];
        for y in 0..24usize {
            for x in 0..32usize {
                let off = (y * 32 + x) * 4;
                bgra[off] = (x * 8) as u8;
                bgra[off + 1] = (y * 10) as u8;
                bgra[off + 2] = 180;
                bgra[off + 3] = 255;
            }
        }
        let jpeg = encode_bgra_to_jpeg_wic(&bgra, 32, 24, 78).expect("WIC JPEG encode");
        assert!(jpeg.len() > 100, "unexpected tiny jpeg {}", jpeg.len());
        assert_eq!(&jpeg[..3], &[0xFF, 0xD8, 0xFF]);
    }
}

//! Linux DRM/KMS + VAAPI VPP 桌面采集（不依赖 Compositor 的 zwlr_screencopy，可工作于 KDE KWin / GNOME Mutter / X11 / 锁屏）。

use anyhow::{anyhow, Context, Result};
use media::{CpuNv12, FrameMeta, FrameSource, GpuFrame};
use metrics::Clock;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::display::CaptureDisplay;

#[repr(C)]
struct MlcDrmCtx {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MlcDrmOutput {
    name: [c_char; 64],
    card_path: [c_char; 64],
    conn_id: u32,
    crtc_id: u32,
    width: u32,
    height: u32,
    hz: u32,
    connected: c_int,
    enabled: c_int,
}

impl Default for MlcDrmOutput {
    fn default() -> Self {
        Self {
            name: [0; 64],
            card_path: [0; 64],
            conn_id: 0,
            crtc_id: 0,
            width: 0,
            height: 0,
            hz: 0,
            connected: 0,
            enabled: 0,
        }
    }
}

#[link(name = "mlc_drm_kms")]
extern "C" {
    fn mlc_drm_list_outputs(out: *mut MlcDrmOutput, max_out: c_int) -> c_int;
    fn mlc_drm_open(
        display_name: *const c_char,
        chosen_name: *mut c_char,
        chosen_cap: usize,
        out_width: *mut c_int,
        out_height: *mut c_int,
        out_errno: *mut c_int,
    ) -> *mut MlcDrmCtx;
    fn mlc_drm_capture_nv12(
        ctx: *mut MlcDrmCtx,
        nv12_out: *mut u8,
        cap: usize,
        out_w: *mut c_int,
        out_h: *mut c_int,
        capture_cursor: c_int,
        out_errno: *mut c_int,
    ) -> c_int;
    fn mlc_drm_close(ctx: *mut MlcDrmCtx);
}

fn cchar_array_to_string(arr: &[c_char]) -> String {
    let bytes: Vec<u8> = arr
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn list_drm_displays() -> Vec<CaptureDisplay> {
    let mut raw = [MlcDrmOutput::default(); 16];
    let n = unsafe { mlc_drm_list_outputs(raw.as_mut_ptr(), raw.len() as c_int) };
    if n <= 0 {
        return Vec::new();
    }
    let count = (n as usize).min(raw.len());
    let mut out = Vec::new();
    for item in &raw[..count] {
        if item.connected == 0 || item.width < 2 || item.height < 2 {
            continue;
        }
        let name = cchar_array_to_string(&item.name);
        if name.is_empty() {
            continue;
        }
        let card = cchar_array_to_string(&item.card_path);
        out.push(CaptureDisplay {
            name,
            description: format!("DRM/KMS ({card})"),
            x: 0,
            y: 0,
            width: item.width,
            height: item.height,
            hz: (item.hz > 0).then_some(item.hz),
            primary: false,
        });
    }
    out
}

fn has_sleeping_connected_connector() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("card") || !name_str.contains('-') {
            continue;
        }
        if name_str.contains("Writeback") {
            continue;
        }
        let path = entry.path();
        let connected = std::fs::read_to_string(path.join("status"))
            .is_ok_and(|s| s.trim().eq_ignore_ascii_case("connected"));
        if !connected {
            continue;
        }
        let dpms_off = std::fs::read_to_string(path.join("dpms"))
            .is_ok_and(|s| !s.trim().eq_ignore_ascii_case("On"));
        let disabled = std::fs::read_to_string(path.join("enabled"))
            .is_ok_and(|s| s.trim().eq_ignore_ascii_case("disabled"));
        if dpms_off || disabled {
            return true;
        }
    }
    false
}

fn run_command_brief(program: &str, args: &[&str]) {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub(crate) fn wake_display_if_sleeping() {
    if !has_sleeping_connected_connector() {
        return;
    }
    eprintln!("[capture/drm] 检测到显示器处于休眠（DPMS Off），尝试唤醒桌面输出...");
    crate::remote_input::wake_display_via_uinput();
    run_command_brief("kscreen-doctor", &["--dpms", "on"]);
    run_command_brief(
        "dbus-send",
        &[
            "--session",
            "--dest=org.freedesktop.ScreenSaver",
            "/ScreenSaver",
            "org.freedesktop.ScreenSaver.SimulateUserActivity",
        ],
    );
}

pub struct DrmKmsCapture {
    ctx: *mut MlcDrmCtx,
    clock: Arc<Clock>,
    fps: u32,
    frame_id: u64,
    nv12: Vec<u8>,
    width: usize,
    height: usize,
    display_name: String,
    capture_cursor: bool,
    has_frame: bool,
    dpms_recover_since: Option<Instant>,
    last_wake_at: Option<Instant>,
}

unsafe impl Send for DrmKmsCapture {}

impl Drop for DrmKmsCapture {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            unsafe { mlc_drm_close(self.ctx) };
            self.ctx = ptr::null_mut();
        }
    }
}

impl DrmKmsCapture {
    pub fn connect(clock: Arc<Clock>, fps: u32) -> Result<Self> {
        Self::for_display(clock, fps, None, false)
    }

    pub fn for_display(
        clock: Arc<Clock>,
        fps: u32,
        display_name: Option<&str>,
        capture_cursor: bool,
    ) -> Result<Self> {
        let c_target = display_name
            .map(CString::new)
            .transpose()
            .context("显示名称含内部 NUL")?;
        let target_ptr = c_target.as_deref().map_or(ptr::null(), CStr::as_ptr);

        let mut woke = false;
        let deadline = Instant::now() + Duration::from_secs(3);

        let (ctx, chosen_name, width, height) = loop {
            let mut name_buf = [0 as c_char; 64];
            let mut w: c_int = 0;
            let mut h: c_int = 0;
            let mut err: c_int = 0;
            let ctx = unsafe {
                mlc_drm_open(
                    target_ptr,
                    name_buf.as_mut_ptr(),
                    name_buf.len(),
                    &mut w,
                    &mut h,
                    &mut err,
                )
            };
            if !ctx.is_null() {
                let chosen = cchar_array_to_string(&name_buf);
                break (ctx, chosen, w as usize, h as usize);
            }

            if err == libc::EACCES || err == libc::EPERM {
                return Err(anyhow!(
                    "DRM/KMS 帧缓冲导出权限不足（需 CAP_SYS_ADMIN；errno={err}）"
                ));
            }

            let can_retry = (err == libc::ENOENT || err == libc::ENODEV)
                && Path::new("/dev/dri").exists();
            if !can_retry {
                let os_err = std::io::Error::from_raw_os_error(err);
                return Err(anyhow!("打开 DRM/KMS 采集失败: {os_err}"));
            }

            if !woke {
                woke = true;
                wake_display_if_sleeping();
            }
            if Instant::now() >= deadline {
                return Err(anyhow!(
                    "DRM/KMS 未检测到活动显示平面（显示器可能仍处于 DPMS 休眠或无活跃 CRTC；errno={err}）"
                ));
            }
            std::thread::sleep(Duration::from_millis(150));
        };

        let mut cap = Self {
            ctx,
            clock,
            fps: fps.max(1),
            frame_id: 0,
            nv12: vec![0u8; width * height * 3 / 2],
            width,
            height,
            display_name: if chosen_name.is_empty() {
                display_name.unwrap_or("drm-0").to_string()
            } else {
                chosen_name
            },
            capture_cursor,
            has_frame: false,
            dpms_recover_since: None,
            last_wake_at: None,
        };
        cap.capture_once().context("DRM/KMS 首帧验证采集")?;
        Ok(cap)
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) {
        self.capture_cursor = enabled;
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.fps = fps.max(1);
    }

    fn capture_once(&mut self) -> Result<()> {
        self.capture_once_with_errno().map_err(|(_, e)| e)
    }

    fn capture_once_with_errno(&mut self) -> std::result::Result<(), (i32, anyhow::Error)> {
        let need = self.width * self.height * 3 / 2;
        if self.nv12.len() < need {
            self.nv12.resize(need, 0);
        }
        let mut out_w: c_int = 0;
        let mut out_h: c_int = 0;
        let mut err: c_int = 0;
        let rc = unsafe {
            mlc_drm_capture_nv12(
                self.ctx,
                self.nv12.as_mut_ptr(),
                self.nv12.len(),
                &mut out_w,
                &mut out_h,
                c_int::from(self.capture_cursor),
                &mut err,
            )
        };
        if rc != 0 {
            if err == libc::ENOBUFS && out_w >= 2 && out_h >= 2 {
                let next_w = out_w as usize;
                let next_h = out_h as usize;
                self.nv12.resize(next_w * next_h * 3 / 2, 0);
                let rc2 = unsafe {
                    mlc_drm_capture_nv12(
                        self.ctx,
                        self.nv12.as_mut_ptr(),
                        self.nv12.len(),
                        &mut out_w,
                        &mut out_h,
                        c_int::from(self.capture_cursor),
                        &mut err,
                    )
                };
                if rc2 == 0 {
                    self.width = out_w as usize;
                    self.height = out_h as usize;
                    self.nv12.truncate(self.width * self.height * 3 / 2);
                    self.has_frame = true;
                    self.dpms_recover_since = None;
                    return Ok(());
                }
            }
            let os_err = std::io::Error::from_raw_os_error(err);
            return Err((err, anyhow!("DRM/KMS 抓取帧失败: {os_err} (errno={err})")));
        }
        if out_w >= 2 && out_h >= 2 {
            self.width = out_w as usize;
            self.height = out_h as usize;
            let exact = self.width * self.height * 3 / 2;
            if self.nv12.len() != exact {
                self.nv12.truncate(exact);
            }
        }
        self.has_frame = true;
        self.dpms_recover_since = None;
        Ok(())
    }
}

impl FrameSource for DrmKmsCapture {
    fn next_frame(&mut self, deadline: Instant) -> Option<(GpuFrame, FrameMeta)> {
        media::synthetic::wait_until(deadline);
        match self.capture_once_with_errno() {
            Ok(()) => {}
            Err((libc::ENOENT, e)) if self.has_frame => {
                let since = *self.dpms_recover_since.get_or_insert_with(Instant::now);
                if since.elapsed() < Duration::from_secs(8) {
                    if self
                        .last_wake_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
                    {
                        self.last_wake_at = Some(Instant::now());
                        std::thread::spawn(wake_display_if_sleeping);
                    }
                } else {
                    eprintln!("DRM/KMS 采集失败（持续无活动帧缓冲）: {e:#}");
                    return None;
                }
            }
            Err((_, e)) => {
                eprintln!("DRM/KMS 采集失败: {e:#}");
                return None;
            }
        }
        let id = self.frame_id;
        self.frame_id += 1;
        Some((
            GpuFrame::CpuNv12(CpuNv12 {
                data: Arc::new(self.nv12.clone()),
                width: self.width as u16,
                height: self.height as u16,
            }),
            FrameMeta {
                frame_id: id,
                pts_us: self.clock.now_us(),
                idr: false,
            },
        ))
    }

    fn dims(&self) -> (u16, u16) {
        (self.width as u16, self.height as u16)
    }

    fn fps(&self) -> u32 {
        self.fps
    }
}

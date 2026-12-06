#![allow(clippy::all, unsafe_op_in_unsafe_fn)]
//! MoraDesk Android 原生双角色桥接库（C ABI + 纯 Rust 音视频/输入/剪贴板会话）。

pub mod coords;
pub mod discovery;
pub mod h264;
pub mod host_input;
pub mod host_session;
pub mod viewer_session;

use host_input::AndroidHostAction;
use host_session::MobileHost;
use session::control::{AudioMode, VirtualDisplayMode};
use std::collections::HashMap;
use std::ffi::{c_char, CStr};
use std::mem::{offset_of, size_of};
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use viewer_session::{MobileViewer, ViewerConnectPrefs};
use wire::input::MouseButton;

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);
static VIEWERS: OnceLock<Mutex<HashMap<u64, Arc<MobileViewer>>>> = OnceLock::new();
static HOSTS: OnceLock<Mutex<HashMap<u64, Arc<MobileHost>>>> = OnceLock::new();

fn viewers_map() -> &'static Mutex<HashMap<u64, Arc<MobileViewer>>> {
    VIEWERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn hosts_map() -> &'static Mutex<HashMap<u64, Arc<MobileHost>>> {
    HOSTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn insert_viewer(viewer: MobileViewer) -> u64 {
    let mut map = viewers_map().lock().unwrap_or_else(|e| e.into_inner());
    let id = loop {
        let cand = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        if cand != 0 && !map.contains_key(&cand) {
            break cand;
        }
    };
    map.insert(id, Arc::new(viewer));
    id
}

fn get_viewer(h: u64) -> Option<Arc<MobileViewer>> {
    if h == 0 {
        return None;
    }
    viewers_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&h)
        .cloned()
}

fn insert_host(host: MobileHost) -> u64 {
    let mut map = hosts_map().lock().unwrap_or_else(|e| e.into_inner());
    let id = loop {
        let cand = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        if cand != 0 && !map.contains_key(&cand) {
            break cand;
        }
    };
    map.insert(id, Arc::new(host));
    id
}

fn get_host(h: u64) -> Option<Arc<MobileHost>> {
    if h == 0 {
        return None;
    }
    hosts_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&h)
        .cloned()
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MdViewerStats {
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
    pub ended: u32,
    pub cursor_shape: u32,
    pub has_remote_clipboard: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MdHostStats {
    pub connected: u32,
    pub enc_width: u32,
    pub enc_height: u32,
    pub fps: u32,
    pub sent_frames: u64,
    pub sent_audio_packets: u64,
    pub rtt_ms: i32,
    pub control_enabled: u32,
    pub actions_dispatched: u64,
    pub session_epoch: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MdHostAction {
    pub kind: u32,
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub duration_ms: u32,
    pub global_action: u32,
}

const _: () = {
    assert!(size_of::<MdViewerStats>() == 72);
    assert!(offset_of!(MdViewerStats, ended) == 60);
    assert!(offset_of!(MdViewerStats, cursor_shape) == 64);
    assert!(offset_of!(MdViewerStats, has_remote_clipboard) == 68);
    assert!(size_of::<MdHostStats>() == 56);
    assert!(offset_of!(MdHostStats, actions_dispatched) == 40);
    assert!(offset_of!(MdHostStats, session_epoch) == 48);
    assert!(size_of::<MdHostAction>() == 28);
    assert!(offset_of!(MdHostAction, global_action) == 24);
};

unsafe fn cstr_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

unsafe fn write_err(err_buf: *mut u8, err_cap: usize, msg: &str) {
    if err_buf.is_null() || err_cap == 0 {
        return;
    }
    let bytes = msg.as_bytes();
    let n = bytes.len().min(err_cap - 1);
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), err_buf, n);
        *err_buf.add(n) = 0;
    }
}

unsafe fn write_utf8_out(out_buf: *mut u8, out_cap: usize, s: &str) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let bytes = s.as_bytes();
    let mut n = bytes.len().min(out_cap);
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, n);
    }
    i32::try_from(n).unwrap_or(-1)
}

/// # Safety
/// 字符串指针必须为有效 NUL 结尾 UTF-8。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_set_identity_hint(
    seed: *const c_char,
    hostname: *const c_char,
) {
    let s = unsafe { cstr_to_str(seed) }.unwrap_or("");
    let h = unsafe { cstr_to_str(hostname) }.unwrap_or("");
    session::identity::set_identity_hint(s, h);
    #[cfg(target_env = "ohos")]
    session::identity::set_platform_hint("harmonyos");
    #[cfg(not(target_env = "ohos"))]
    session::identity::set_platform_hint("android");
}

/// # Safety
/// 字符串指针必须为有效 NUL 结尾 UTF-8（如 `"android"` 或 `"harmonyos"`）。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_set_platform_hint(platform: *const c_char) {
    if let Some(p) = unsafe { cstr_to_str(platform) } {
        session::identity::set_platform_hint(p);
    }
}

/// # Safety
/// 字符串指针必须为有效 NUL 结尾 UTF-8；`out_buf` 必须至少可写 `out_cap` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_probe_lan(
    local_ipv4_csv: *const c_char,
    extra_targets_csv: *const c_char,
    port: u16,
    timeout_ms: u32,
    out_buf: *mut u8,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let local_csv = unsafe { cstr_to_str(local_ipv4_csv) }.unwrap_or("");
    let extra_csv = unsafe { cstr_to_str(extra_targets_csv) }.unwrap_or("");
    let json = discovery::probe_lan(local_csv, extra_csv, port, timeout_ms);
    unsafe { write_utf8_out(out_buf, out_cap, &json) }
}

/// # Safety
/// `out_w` 与 `out_h` 必须非空可写。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_compute_encode_dims(
    phys_w: u32,
    phys_h: u32,
    max_long_edge: u32,
    out_w: *mut u16,
    out_h: *mut u16,
) -> bool {
    if out_w.is_null() || out_h.is_null() {
        return false;
    }
    let (w, h) = coords::compute_encode_dims(phys_w, phys_h, max_long_edge);
    unsafe {
        out_w.write(w);
        out_h.write(h);
    }
    true
}

/// # Safety
/// 所有输入/输出指针在有效长度范围内必须可读写。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_extract_sps_pps(
    au: *const u8,
    au_len: usize,
    sps_out: *mut u8,
    sps_cap: usize,
    sps_len_out: *mut usize,
    pps_out: *mut u8,
    pps_cap: usize,
    pps_len_out: *mut usize,
) -> bool {
    if au.is_null()
        || au_len == 0
        || sps_out.is_null()
        || pps_out.is_null()
        || sps_len_out.is_null()
        || pps_len_out.is_null()
    {
        return false;
    }
    let data = unsafe { slice::from_raw_parts(au, au_len) };
    let Some((sps, pps)) = h264::extract_sps_pps(data) else {
        return false;
    };
    if sps.len() > sps_cap || pps.len() > pps_cap {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(sps.as_ptr(), sps_out, sps.len());
        std::ptr::copy_nonoverlapping(pps.as_ptr(), pps_out, pps.len());
        sps_len_out.write(sps.len());
        pps_len_out.write(pps.len());
    }
    true
}

/// # Safety
/// `addr` 必须为有效 NUL 结尾 UTF-8；失败时若 `err_buf` 非空则写入错误消息。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_connect(
    addr: *const c_char,
    fps: u32,
    bitrate: u32,
    parity: u8,
    audio_enabled: bool,
    err_buf: *mut u8,
    err_cap: usize,
) -> u64 {
    unsafe {
        md_viewer_connect_prefs(
            addr,
            fps,
            bitrate,
            parity,
            audio_enabled,
            0,
            0,
            0,
            err_buf,
            err_cap,
        )
    }
}

/// # Safety
/// `addr` 必须为有效 NUL 结尾 UTF-8；`virtual_display_mode`: `0=off, 1=extend, 2=exclusive`。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_connect_prefs(
    addr: *const c_char,
    fps: u32,
    bitrate: u32,
    parity: u8,
    audio_enabled: bool,
    virtual_display_mode: u32,
    req_w: u16,
    req_h: u16,
    err_buf: *mut u8,
    err_cap: usize,
) -> u64 {
    let Some(addr_str) = (unsafe { cstr_to_str(addr) }) else {
        unsafe { write_err(err_buf, err_cap, "无效连接地址") };
        return 0;
    };
    let audio_mode = if audio_enabled {
        AudioMode::Viewer
    } else {
        AudioMode::Host
    };
    let vmode = match virtual_display_mode {
        1 => VirtualDisplayMode::Extend,
        2 => VirtualDisplayMode::Exclusive,
        _ => VirtualDisplayMode::Off,
    };
    let prefs = ViewerConnectPrefs {
        fps,
        bitrate,
        parity,
        audio_mode,
        virtual_display_mode: vmode,
        virtual_displays: vmode.is_enabled().then_some(1),
        width: (req_w >= 320 && req_h >= 240).then_some(req_w),
        height: (req_w >= 320 && req_h >= 240).then_some(req_h),
        display: None,
        input_only: false,
    };
    match MobileViewer::connect_with_prefs(addr_str, prefs) {
        Ok(v) => insert_viewer(v),
        Err(err) => {
            unsafe { write_err(err_buf, err_cap, &err) };
            0
        }
    }
}

/// # Safety
/// `addr` 必须为有效 NUL 结尾 UTF-8；纯键鼠模式（不串流音视频，仅建立低延迟输入与剪贴板通道）。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_connect_input_only(
    addr: *const c_char,
    err_buf: *mut u8,
    err_cap: usize,
) -> u64 {
    let Some(addr_str) = (unsafe { cstr_to_str(addr) }) else {
        unsafe { write_err(err_buf, err_cap, "无效连接地址") };
        return 0;
    };
    let prefs = ViewerConnectPrefs {
        fps: 60,
        bitrate: 500_000,
        parity: 0,
        audio_mode: AudioMode::Host,
        virtual_display_mode: VirtualDisplayMode::Off,
        virtual_displays: None,
        width: None,
        height: None,
        display: None,
        input_only: true,
    };
    match MobileViewer::connect_with_prefs(addr_str, prefs) {
        Ok(v) => insert_viewer(v),
        Err(err) => {
            unsafe { write_err(err_buf, err_cap, &err) };
            0
        }
    }
}

/// # Safety
/// 所有输出指针非空且 `out_buf` 至少 `out_cap` 字节；句柄失效返回 `-1`。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_pop_video(
    h: u64,
    out_buf: *mut u8,
    out_cap: usize,
    out_frame_id: *mut u32,
    out_pts_us: *mut u64,
    out_w: *mut u16,
    out_h: *mut u16,
    out_config_gen: *mut u32,
    out_idr: *mut u8,
    timeout_ms: u32,
) -> i32 {
    if out_buf.is_null()
        || out_frame_id.is_null()
        || out_pts_us.is_null()
        || out_w.is_null()
        || out_h.is_null()
        || out_config_gen.is_null()
        || out_idr.is_null()
    {
        return -1;
    }
    let Some(viewer) = get_viewer(h) else {
        return -1;
    };
    if let Some(frame) = viewer.pop_video(timeout_ms) {
        if frame.data.len() > out_cap {
            return -2;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(frame.data.as_ptr(), out_buf, frame.data.len());
            out_frame_id.write(frame.frame_id);
            out_pts_us.write(frame.pts_us);
            out_w.write(frame.width);
            out_h.write(frame.height);
            out_config_gen.write(frame.config_gen);
            out_idr.write(u8::from(frame.idr));
        }
        return i32::try_from(frame.data.len()).unwrap_or(-2);
    }
    if viewer.stats().ended {
        -1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_mark_decoded(h: u64, frame_id: u32, decode_us: u64) {
    if let Some(viewer) = get_viewer(h) {
        viewer.mark_frame_decoded(frame_id, decode_us);
    }
}

/// # Safety
/// `out_buf` 至少 `out_cap` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_pop_audio(
    h: u64,
    out_buf: *mut u8,
    out_cap: usize,
    timeout_ms: u32,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let Some(viewer) = get_viewer(h) else {
        return -1;
    };
    let buf = unsafe { slice::from_raw_parts_mut(out_buf, out_cap) };
    let n = viewer.pop_audio(buf, timeout_ms);
    if n > 0 {
        i32::try_from(n).unwrap_or(-1)
    } else if viewer.stats().ended {
        -1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_request_idr(h: u64) {
    if let Some(viewer) = get_viewer(h) {
        viewer.request_idr();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_send_pointer(h: u64, x: u16, y: u16) -> bool {
    get_viewer(h).is_some_and(|v| v.send_pointer(x, y))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_send_relative_pointer(h: u64, dx: i32, dy: i32) -> bool {
    get_viewer(h).is_some_and(|v| v.send_relative_pointer(dx, dy))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_send_button(h: u64, button: u8, pressed: bool) -> bool {
    let Ok(btn) = MouseButton::try_from(button) else {
        return false;
    };
    get_viewer(h).is_some_and(|v| v.send_button(btn, pressed))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_send_wheel(h: u64, delta: i16) -> bool {
    get_viewer(h).is_some_and(|v| v.send_wheel(delta))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_send_key(h: u64, scan_code: u16, pressed: bool) -> bool {
    get_viewer(h).is_some_and(|v| v.send_key(scan_code, pressed))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_send_reset(h: u64) -> bool {
    get_viewer(h).is_some_and(|v| v.send_reset())
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_select_next_display(h: u64) -> bool {
    get_viewer(h).is_some_and(|v| v.select_next_display())
}

/// # Safety
/// `name` 必须为有效 NUL 结尾 UTF-8。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_select_display(h: u64, name: *const c_char) -> bool {
    let Some(name_str) = (unsafe { cstr_to_str(name) }) else {
        return false;
    };
    get_viewer(h).is_some_and(|v| v.select_display(name_str))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_request_resolution(h: u64, w: u16, h_px: u16, scale: u16) -> bool {
    get_viewer(h).is_some_and(|v| v.request_resolution(w, h_px, (scale > 0).then_some(scale)))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_set_audio_enabled(h: u64, enabled: bool) -> bool {
    get_viewer(h).is_some_and(|v| v.set_audio_enabled(enabled))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_set_stream_params(
    h: u64,
    fps: u32,
    bitrate: u32,
    parity: i32,
) -> bool {
    get_viewer(h).is_some_and(|v| {
        v.set_stream_params(
            (fps > 0).then_some(fps),
            (bitrate > 0).then_some(bitrate),
            (parity >= 0 && parity <= 32).then_some(parity as u8),
        )
    })
}

/// # Safety
/// `text` 必须为有效 NUL 结尾 UTF-8。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_offer_clipboard(h: u64, text: *const c_char) -> bool {
    let Some(text_str) = (unsafe { cstr_to_str(text) }) else {
        return false;
    };
    get_viewer(h).is_some_and(|v| v.offer_clipboard(text_str))
}

/// # Safety
/// `text` 必须为有效 NUL 结尾 UTF-8。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_paste_text(h: u64, text: *const c_char) -> bool {
    let Some(text_str) = (unsafe { cstr_to_str(text) }) else {
        return false;
    };
    get_viewer(h).is_some_and(|v| v.paste_text(text_str))
}

/// # Safety
/// `out_buf` 至少可写 `out_cap` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_take_clipboard(
    h: u64,
    out_buf: *mut u8,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let Some(viewer) = get_viewer(h) else {
        return -1;
    };
    let Some(text) = viewer.take_remote_clipboard() else {
        return 0;
    };
    unsafe { write_utf8_out(out_buf, out_cap, &text) }
}

/// # Safety
/// `out_buf` 至少可写 `out_cap` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_displays_json(
    h: u64,
    out_buf: *mut u8,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let Some(viewer) = get_viewer(h) else {
        return -1;
    };
    let json = viewer.displays_json();
    if json.is_empty() {
        return 0;
    }
    unsafe { write_utf8_out(out_buf, out_cap, &json) }
}

/// # Safety
/// `out` 非空可写；句柄已销毁时安全返回 `false`。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_viewer_stats(h: u64, out: *mut MdViewerStats) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(viewer) = get_viewer(h) else {
        return false;
    };
    let s = viewer.stats();
    unsafe {
        out.write(MdViewerStats {
            width: s.width,
            height: s.height,
            fps: s.fps,
            config_gen: s.config_gen,
            received_frames: s.received_frames,
            decoded_frames: s.decoded_frames,
            fec_recovered_frames: s.fec_recovered_frames,
            video_packets: s.video_packets,
            audio_packets: s.audio_packets,
            rtt_ms: s.rtt_ms,
            ended: u32::from(s.ended),
            cursor_shape: s.cursor_shape,
            has_remote_clipboard: u32::from(s.has_remote_clipboard),
        });
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn md_viewer_stop_and_destroy(h: u64) {
    if h == 0 {
        return;
    }
    let removed = viewers_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&h);
    if let Some(viewer) = removed {
        viewer.stop();
    }
}

/// # Safety
/// `bind_addr` 为有效 NUL 结尾 UTF-8。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_start(
    bind_addr: *const c_char,
    enc_w: u16,
    enc_h: u16,
    phys_w: u32,
    phys_h: u32,
    fps: u32,
    bitrate: u32,
    parity: u8,
    err_buf: *mut u8,
    err_cap: usize,
) -> u64 {
    let bind =
        unsafe { cstr_to_str(bind_addr) }.unwrap_or(astmora_control_proto::DEFAULT_STREAM_UDP_BIND);
    match MobileHost::start(bind, enc_w, enc_h, phys_w, phys_h, fps, bitrate, parity) {
        Ok(h) => insert_host(h),
        Err(err) => {
            unsafe { write_err(err_buf, err_cap, &err) };
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_update_geometry(
    h: u64,
    enc_w: u16,
    enc_h: u16,
    phys_w: u32,
    phys_h: u32,
) -> bool {
    get_host(h).is_some_and(|host| host.update_geometry(enc_w, enc_h, phys_w, phys_h))
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_reset_encoder(h: u64) {
    if let Some(host) = get_host(h) {
        host.reset_encoder();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_disconnect_peer(h: u64) {
    if let Some(host) = get_host(h) {
        host.disconnect_peer();
    }
}

/// # Safety
/// `text` 必须为有效 NUL 结尾 UTF-8。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_offer_clipboard(h: u64, text: *const c_char) -> bool {
    let Some(text_str) = (unsafe { cstr_to_str(text) }) else {
        return false;
    };
    get_host(h).is_some_and(|host| host.offer_clipboard(text_str))
}

/// # Safety
/// `out_buf` 至少可写 `out_cap` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_take_clipboard(
    h: u64,
    out_buf: *mut u8,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let Some(host) = get_host(h) else {
        return -1;
    };
    let Some(text) = host.take_remote_clipboard() else {
        return 0;
    };
    unsafe { write_utf8_out(out_buf, out_cap, &text) }
}

/// # Safety
/// `data` 有效可读 `len` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_submit_video(
    h: u64,
    data: *const u8,
    len: usize,
    pts_us: u64,
    is_idr: bool,
    is_codec_config: bool,
) -> bool {
    if data.is_null() || len == 0 {
        return false;
    }
    let Some(host) = get_host(h) else {
        return false;
    };
    let bytes = unsafe { slice::from_raw_parts(data, len) };
    host.submit_video(bytes, pts_us, is_idr, is_codec_config)
}

/// # Safety
/// `pcm` 有效可读 `len` 字节。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_submit_audio(
    h: u64,
    pcm: *const u8,
    len: usize,
    rate: u32,
    channels: u8,
) -> bool {
    if pcm.is_null() || len == 0 {
        return false;
    }
    let Some(host) = get_host(h) else {
        return false;
    };
    let bytes = unsafe { slice::from_raw_parts(pcm, len) };
    host.submit_audio(bytes, rate, channels)
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_take_idr_request(h: u64) -> bool {
    get_host(h).is_some_and(|host| host.take_idr_request())
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_set_control_enabled(h: u64, enabled: bool) {
    if let Some(host) = get_host(h) {
        host.set_control_enabled(enabled);
    }
}

/// # Safety
/// `out` 非空可写。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_pop_action(
    h: u64,
    out: *mut MdHostAction,
    timeout_ms: u32,
) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(host) = get_host(h) else {
        return false;
    };
    let Some(act) = host.pop_action(timeout_ms) else {
        return false;
    };
    let wire_act = match act {
        AndroidHostAction::Tap { x, y, duration_ms } => MdHostAction {
            kind: 1,
            x0: x,
            y0: y,
            x1: x,
            y1: y,
            duration_ms,
            global_action: 0,
        },
        AndroidHostAction::Swipe {
            x0,
            y0,
            x1,
            y1,
            duration_ms,
        } => MdHostAction {
            kind: 2,
            x0,
            y0,
            x1,
            y1,
            duration_ms,
            global_action: 0,
        },
        AndroidHostAction::Global { action } => MdHostAction {
            kind: 3,
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
            duration_ms: 0,
            global_action: action,
        },
        AndroidHostAction::TouchDown { x, y } => MdHostAction {
            kind: 4,
            x0: x,
            y0: y,
            x1: x,
            y1: y,
            duration_ms: 0,
            global_action: 0,
        },
        AndroidHostAction::TouchMove { x, y } => MdHostAction {
            kind: 5,
            x0: x,
            y0: y,
            x1: x,
            y1: y,
            duration_ms: 0,
            global_action: 0,
        },
        AndroidHostAction::TouchUp { x, y } => MdHostAction {
            kind: 6,
            x0: x,
            y0: y,
            x1: x,
            y1: y,
            duration_ms: 0,
            global_action: 0,
        },
        AndroidHostAction::TouchCancel => MdHostAction {
            kind: 7,
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
            duration_ms: 0,
            global_action: 0,
        },
        AndroidHostAction::Wheel { x, y, dy } => MdHostAction {
            kind: 8,
            x0: x,
            y0: y,
            x1: dy as u32,
            y1: 0,
            duration_ms: 0,
            global_action: 0,
        },
        AndroidHostAction::Edit { op, codepoint } => MdHostAction {
            kind: 9,
            x0: codepoint,
            y0: 0,
            x1: 0,
            y1: 0,
            duration_ms: 0,
            global_action: op,
        },
        AndroidHostAction::Pinch { x, y, delta } => MdHostAction {
            kind: 10,
            x0: x,
            y0: y,
            x1: delta as u32,
            y1: 0,
            duration_ms: 0,
            global_action: 0,
        },
    };
    unsafe {
        out.write(wire_act);
    }
    true
}

/// # Safety
/// `out` 非空可写；句柄已销毁时安全返回 `false`。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_stats(h: u64, out: *mut MdHostStats) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(host) = get_host(h) else {
        return false;
    };
    let s = host.stats();
    unsafe {
        out.write(MdHostStats {
            connected: u32::from(s.connected),
            enc_width: s.enc_width,
            enc_height: s.enc_height,
            fps: s.fps,
            sent_frames: s.sent_frames,
            sent_audio_packets: s.sent_audio_packets,
            rtt_ms: s.rtt_ms,
            control_enabled: u32::from(s.control_enabled),
            actions_dispatched: s.actions_dispatched,
            session_epoch: s.session_epoch,
        });
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_wants_audio(h: u64) -> bool {
    get_host(h).is_some_and(|host| host.wants_audio())
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_take_bitrate_update(h: u64) -> u32 {
    get_host(h).map_or(0, |host| host.take_bitrate_update())
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_take_fps_update(h: u64) -> u32 {
    get_host(h).map_or(0, |host| host.take_fps_update())
}

/// # Safety
/// `dir` 必须为有效 NUL 结尾 UTF-8 目录路径。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_enable_file_drop(h: u64, dir: *const c_char) -> bool {
    let Some(host) = get_host(h) else {
        return false;
    };
    let Some(dir_str) = (unsafe { cstr_to_str(dir) }) else {
        return false;
    };
    let trimmed = dir_str.trim();
    if trimmed.is_empty() {
        return false;
    }
    host.enable_file_drop(std::path::PathBuf::from(trimmed))
        .is_ok()
}

/// # Safety
/// `out_buf` 可写 `out_cap` 字节；无待处理接收文件返回 `0`，句柄失效返回 `-1`。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn md_host_take_received_file(
    h: u64,
    out_buf: *mut u8,
    out_cap: usize,
) -> i32 {
    if out_buf.is_null() || out_cap == 0 {
        return -1;
    }
    let Some(host) = get_host(h) else {
        return -1;
    };
    let Some(path) = host.take_received_file() else {
        return 0;
    };
    unsafe { write_utf8_out(out_buf, out_cap, &path) }
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_local_port(h: u64) -> u16 {
    get_host(h).map_or(0, |host| host.local_port())
}

#[unsafe(no_mangle)]
pub extern "C" fn md_host_stop_and_destroy(h: u64) {
    if h == 0 {
        return;
    }
    let removed = hosts_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&h);
    if let Some(host) = removed {
        host.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::time::{Duration, Instant};

    #[test]
    fn loopback_e2e_discovery_video_audio_and_reliable_input() {
        let host = MobileHost::start("127.0.0.1:0", 720, 1600, 1080, 2400, 60, 16_000_000, 8)
            .expect("host start");
        let port = host.local_port();
        assert_ne!(port, 0);

        let target: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let peers = discovery::probe_targets(&[target], &HashSet::new(), Duration::from_millis(500));
        assert_eq!(peers.len(), 1);
        assert_eq!((peers[0].w, peers[0].h, peers[0].fps), (720, 1600, 60));

        let addr_str = format!("127.0.0.1:{port}");
        let viewer = MobileViewer::connect(&addr_str, 60, 16_000_000, 8, AudioMode::Viewer)
            .expect("viewer connect");
        assert_eq!((viewer.stats().width, viewer.stats().height), (720, 1600));

        let deadline = Instant::now() + Duration::from_secs(2);
        while !host.stats().connected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(host.stats().connected);
        assert!(host.take_idr_request());

        let csd = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];
        assert!(host.submit_video(&csd, 0, false, true));

        let mut idr_payload = vec![0x65u8; 2400];
        idr_payload[0] = 0x65;
        assert!(host.submit_video(&idr_payload, 16_666, true, false));

        let v0 = viewer.pop_video(1500).expect("must receive assembled IDR");
        assert!(v0.idr);
        let (sps, pps) = h264::extract_sps_pps(&v0.data).expect("IDR must carry SPS+PPS");
        assert_eq!(sps, vec![0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f]);
        assert_eq!(pps, vec![0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        viewer.mark_frame_decoded(v0.frame_id, 900);

        let p_payload = [0u8, 0, 0, 1, 0x41, 0x9a, 0x22, 0x33];
        assert!(host.submit_video(&p_payload, 33_333, false, false));
        let v1 = viewer.pop_video(1500).expect("must receive assembled P frame");
        assert!(!v1.idr);
        assert_eq!(v1.data, p_payload);
        viewer.mark_frame_decoded(v1.frame_id, 500);

        let pcm: Vec<u8> = (0..wire::audio::PCM_BYTES).map(|i| (i % 199) as u8).collect();
        assert!(host.submit_audio(&pcm, 48_000, 2));
        let mut audio_out = vec![0u8; wire::audio::PCM_BYTES];
        let got_audio = viewer.pop_audio(&mut audio_out, 1500);
        assert_eq!(got_audio, wire::audio::PCM_BYTES);
        assert_eq!(audio_out, pcm);

        host.set_control_enabled(true);
        assert!(viewer.send_pointer(32768, 32768));
        assert!(viewer.send_button(MouseButton::Left, true));
        std::thread::sleep(Duration::from_millis(20));
        assert!(viewer.send_button(MouseButton::Left, false));

        match host.pop_action(1500) {
            Some(AndroidHostAction::TouchDown { x, y }) => {
                assert!((x as i32 - 540).abs() <= 4);
                assert!((y as i32 - 1200).abs() <= 4);
            }
            other => panic!("expected TouchDown action, got {other:?}"),
        }
        match host.pop_action(1500) {
            Some(AndroidHostAction::TouchUp { x, y }) => {
                assert!((x as i32 - 540).abs() <= 4);
                assert!((y as i32 - 1200).abs() <= 4);
            }
            other => panic!("expected TouchUp action, got {other:?}"),
        }

        assert!(viewer.send_key(0x0001, true));
        assert_eq!(
            host.pop_action(1500),
            Some(AndroidHostAction::Global { action: 1 })
        );

        viewer.stop();
        host.stop();
        let _ = IpAddr::V4(Ipv4Addr::LOCALHOST);
    }

    #[test]
    fn loopback_clipboard_paste_relative_pointer_and_rotation_geometry() {
        let host = MobileHost::start("127.0.0.1:0", 720, 1600, 1080, 2400, 60, 16_000_000, 8)
            .expect("host start");
        let addr_str = format!("127.0.0.1:{}", host.local_port());
        let viewer = MobileViewer::connect(&addr_str, 60, 16_000_000, 8, AudioMode::Viewer)
            .expect("viewer connect");

        let deadline = Instant::now() + Duration::from_secs(2);
        while !host.stats().connected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(host.stats().connected);
        host.set_control_enabled(true);

        // 等待 Displays 同步到达 Viewer
        let disp_deadline = Instant::now() + Duration::from_secs(2);
        while viewer.displays_json().is_empty() && Instant::now() < disp_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(viewer.displays_json().contains("\"Android\""));

        // 中文剪贴板同步 + ACK 触发粘贴
        assert!(viewer.paste_text("你好世界"));
        let clip_deadline = Instant::now() + Duration::from_secs(2);
        let mut received_clip = None;
        while Instant::now() < clip_deadline {
            if let Some(txt) = host.take_remote_clipboard() {
                received_clip = Some(txt);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(received_clip.as_deref(), Some("你好世界"));

        // 反向（被控端 -> 主控端）剪贴板同步
        assert!(host.offer_clipboard("来自手机的文本"));
        let vclip_deadline = Instant::now() + Duration::from_secs(2);
        let mut v_received = None;
        while Instant::now() < vclip_deadline {
            if let Some(txt) = viewer.take_remote_clipboard() {
                v_received = Some(txt);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(v_received.as_deref(), Some("来自手机的文本"));

        // 相对鼠标位移
        assert!(viewer.send_relative_pointer(100, 200));

        // 动态旋转几何（720x1600 -> 1600x720）
        assert!(host.update_geometry(1600, 720, 2400, 1080));
        let rot_deadline = Instant::now() + Duration::from_secs(2);
        while (viewer.stats().width, viewer.stats().height) != (1600, 720)
            && Instant::now() < rot_deadline
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!((viewer.stats().width, viewer.stats().height), (1600, 720));
        assert!(host.take_idr_request());

        // 发送新 CSD+IDR 验证旋转后帧恢复正常
        let csd = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];
        assert!(host.submit_video(&csd, 0, false, true));
        assert!(host.submit_video(&[0x65, 0x88, 0x84], 50_000, true, false));
        let rotated_idr = viewer.pop_video(1500).expect("must receive rotated IDR");
        assert!(rotated_idr.idr);
        assert_eq!((rotated_idr.width, rotated_idr.height), (1600, 720));

        viewer.stop();
        host.stop();
    }

    #[test]
    fn standby_discovery_prompt_upgrade_and_disconnect_keeps_port_alive() {
        let bind = std::ffi::CString::new("127.0.0.1:0").unwrap();
        let host_h = unsafe {
            md_host_start(
                bind.as_ptr(),
                1088,
                2400,
                1440,
                3200,
                60,
                20_000_000,
                8,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_ne!(host_h, 0);
        let port = md_host_local_port(host_h);
        assert_ne!(port, 0);
        let target: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

        // 1. 未开启屏幕共享前即响应局域网单播 Ping -> Pong
        let peers = discovery::probe_targets(&[target], &HashSet::new(), Duration::from_millis(500));
        assert_eq!(peers.len(), 1);
        assert_eq!((peers[0].w, peers[0].h, peers[0].fps), (1088, 2400, 60));
        assert_eq!(peers[0].platform.as_deref(), Some("android"));

        // 2. 首个远端连接进来：session_epoch == 1
        let addr_str = format!("127.0.0.1:{port}");
        let v1 = MobileViewer::connect(&addr_str, 60, 20_000_000, 8, AudioMode::Viewer)
            .expect("viewer 1 connect");
        let mut hstats = MdHostStats::default();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            assert!(unsafe { md_host_stats(host_h, &mut hstats) });
            if hstats.connected != 0 && hstats.session_epoch == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(hstats.connected, 1);
        assert_eq!(hstats.session_epoch, 1);

        // 3. 模拟待机提示帧 -> 调用 md_host_reset_encoder 切换为实时流 IDR
        let standby_csd = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e, 0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80];
        let idr_dummy = [0x65u8, 0x11, 0x22];
        assert!(unsafe { md_host_submit_video(host_h, standby_csd.as_ptr(), standby_csd.len(), 0, false, true) });
        assert!(unsafe { md_host_submit_video(host_h, idr_dummy.as_ptr(), idr_dummy.len(), 10_000, true, false) });
        let f_standby = v1.pop_video(1500).expect("viewer 1 gets standby frame");
        assert!(f_standby.idr);

        md_host_reset_encoder(host_h);
        assert!(md_host_take_idr_request(host_h));
        let live_csd = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];
        let live_idr = [0x65u8, 0x88, 0x99];
        assert!(unsafe { md_host_submit_video(host_h, live_csd.as_ptr(), live_csd.len(), 0, false, true) });
        assert!(unsafe { md_host_submit_video(host_h, live_idr.as_ptr(), live_idr.len(), 33_333, true, false) });
        let f_live = v1.pop_video(1500).expect("viewer 1 gets live frame after reset");
        assert!(f_live.idr);
        let (sps, _) = h264::extract_sps_pps(&f_live.data).expect("live IDR carries fresh SPS/PPS");
        assert_eq!(sps, vec![0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f]);

        // 4. 调用 md_host_disconnect_peer 仅断开当前对端，保留端口继续待机在线
        md_host_disconnect_peer(host_h);
        let disc_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < disc_deadline {
            assert!(unsafe { md_host_stats(host_h, &mut hstats) });
            if v1.stats().ended && hstats.connected == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(v1.stats().ended, "viewer 1 should receive Close");
        assert_eq!(hstats.connected, 0, "host should return to standby listening");
        v1.stop();

        let peers_after =
            discovery::probe_targets(&[target], &HashSet::new(), Duration::from_millis(500));
        assert_eq!(peers_after.len(), 1, "host port must stay discoverable in standby");

        // 5. 第二个连接进入：session_epoch == 2
        let v2 = MobileViewer::connect(&addr_str, 60, 20_000_000, 8, AudioMode::Viewer)
            .expect("viewer 2 connect");
        let d2 = Instant::now() + Duration::from_secs(2);
        while Instant::now() < d2 {
            assert!(unsafe { md_host_stats(host_h, &mut hstats) });
            if hstats.connected != 0 && hstats.session_epoch == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(hstats.connected, 1);
        assert_eq!(hstats.session_epoch, 2);
        let live_idr2 = [0x65u8, 0x44, 0x55];
        assert!(unsafe { md_host_submit_video(host_h, live_csd.as_ptr(), live_csd.len(), 0, false, true) });
        assert!(unsafe { md_host_submit_video(host_h, live_idr2.as_ptr(), live_idr2.len(), 50_000, true, false) });
        let f_v2 = v2.pop_video(1500).expect("viewer 2 receives video");
        assert!(f_v2.idr);

        v2.stop();
        md_host_stop_and_destroy(host_h);
        assert!(!unsafe { md_host_stats(host_h, &mut hstats) });
    }

    #[test]
    fn jni_handle_table_concurrent_stats_and_destroy_is_safe() {
        let bind = std::ffi::CString::new("127.0.0.1:0").unwrap();
        let host_h = unsafe {
            md_host_start(
                bind.as_ptr(),
                1088,
                2400,
                1440,
                3200,
                60,
                20_000_000,
                8,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_ne!(host_h, 0);
        let addr_c = std::ffi::CString::new(format!("127.0.0.1:{}", md_host_local_port(host_h))).unwrap();
        let viewer_h = unsafe {
            md_viewer_connect(addr_c.as_ptr(), 60, 20_000_000, 8, true, std::ptr::null_mut(), 0)
        };
        assert_ne!(viewer_h, 0);

        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let done = Arc::clone(&done);
            readers.push(std::thread::spawn(move || {
                let mut vs = MdViewerStats::default();
                let mut hs = MdHostStats::default();
                let mut act = MdHostAction::default();
                while !done.load(Ordering::Relaxed) {
                    let _ = unsafe { md_viewer_stats(viewer_h, &mut vs) };
                    let _ = unsafe { md_host_stats(host_h, &mut hs) };
                    let _ = unsafe { md_host_pop_action(host_h, &mut act, 2) };
                    md_viewer_request_idr(viewer_h);
                }
            }));
        }

        std::thread::sleep(Duration::from_millis(60));
        md_viewer_stop_and_destroy(viewer_h);
        md_host_stop_and_destroy(host_h);
        std::thread::sleep(Duration::from_millis(40));
        done.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }

        // 已销毁句柄继续访问必须安全返回 false/-1，不得崩溃
        let mut vs = MdViewerStats::default();
        let mut hs = MdHostStats::default();
        assert!(!unsafe { md_viewer_stats(viewer_h, &mut vs) });
        assert!(!unsafe { md_host_stats(host_h, &mut hs) });
        assert!(!md_viewer_send_reset(viewer_h));
        assert_eq!(md_host_local_port(host_h), 0);
    }

    #[test]
    fn host_file_drop_and_phone_control_end_to_end() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("moradesk-ab-fd-{}-{nanos}", std::process::id()));
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let host = MobileHost::start("127.0.0.1:0", 1088, 2400, 1440, 3200, 60, 20_000_000, 8)
            .expect("host start");
        host.enable_file_drop(dst_dir.clone()).unwrap();
        let port = host.local_port();

        let src_file = src_dir.join("hello.txt");
        std::fs::write(&src_file, b"moradesk-v0.5").unwrap();
        let peer: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let saved = session::file_transfer::send_file_blocking(peer, &src_file, |_, _| {}).unwrap();
        assert_eq!(saved, "hello.txt");
        let got_path = host.take_received_file().expect("received file queued");
        assert!(got_path.ends_with("hello.txt"));
        assert_eq!(std::fs::read(&got_path).unwrap(), b"moradesk-v0.5");

        let viewer = MobileViewer::connect(&peer.to_string(), 60, 20_000_000, 8, AudioMode::Viewer)
            .expect("viewer connect");
        let deadline = Instant::now() + Duration::from_secs(2);
        while !host.stats().connected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(host.wants_audio());
        assert!(viewer.set_audio_enabled(false));
        let audio_deadline = Instant::now() + Duration::from_secs(2);
        while host.wants_audio() && Instant::now() < audio_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!host.wants_audio());

        viewer.stop();
        host.stop();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_input_only_session_skips_media_and_delivers_relative_input() {
        use session::{control, host_ingress::HostIngress, input_dispatch::PacketSender, UdpTransport};
        use wire::input::InputEvent;
        use wire::{Kind, Opener, Sealer};

        let mut host_tp = UdpTransport::bind_local("127.0.0.1:0", 1).expect("bind host");
        let port = host_tp.local_addr().unwrap().port();
        let (ev_tx, ev_rx) = std::sync::mpsc::channel::<InputEvent>();
        let (prefs_tx, prefs_rx) = std::sync::mpsc::channel::<control::HelloPrefs>();
        let stop_host = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = std::sync::Arc::clone(&stop_host);

        let host_thread = std::thread::spawn(move || {
            let mut opener = Opener::plain();
            let mut sealer = Sealer::plain();
            let (from, prefs) = session::wait_host_hello(
                &mut host_tp,
                &mut opener,
                &mut sealer,
                60,
                (0, 0),
                Duration::from_secs(3),
            )
            .expect("receive hello");
            let _ = prefs_tx.send(prefs);

            let cfg = control::Msg::config_with_codec(0, 0, 0, 0, 0, None);
            let mut pkt = Vec::with_capacity(256);
            sealer.seal(Kind::Control, &control::encode(&cfg), &mut pkt);
            host_tp.send_packet_to(&pkt, from).expect("send config");

            let outgoing = PacketSender::new(host_tp.sender(), sealer);
            let idr = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let ingress = HostIngress::spawn(
                host_tp,
                opener,
                outgoing,
                cfg,
                idr,
                || 0,
                move |event| {
                    let _ = ev_tx.send(event);
                    Ok(session::host_ingress::InputDisposition::Applied)
                },
            )
            .expect("spawn host ingress");

            let mut reports = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(4);
            while !stop_bg.load(std::sync::atomic::Ordering::Relaxed) && Instant::now() < deadline {
                if ingress.poll(&mut reports).is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = ingress.shutdown();
        });

        let addr_c = std::ffi::CString::new(format!("127.0.0.1:{port}")).unwrap();
        let mut err = [0u8; 256];
        let vh = unsafe { md_viewer_connect_input_only(addr_c.as_ptr(), err.as_mut_ptr(), err.len()) };
        assert_ne!(vh, 0, "input_only connect failed: {:?}", std::str::from_utf8(&err));

        let prefs = prefs_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("host must receive HelloPrefs");
        assert!(prefs.input_only, "Hello must carry input_only=true");
        assert_eq!(prefs.audio_mode, Some(AudioMode::Host));

        assert!(md_viewer_send_relative_pointer(vh, 18, -9));
        assert!(md_viewer_send_button(vh, 1, true));
        assert!(md_viewer_send_button(vh, 1, false));
        assert!(md_viewer_send_wheel(vh, -120));
        assert!(md_viewer_send_key(vh, 0x001e, true));
        assert!(md_viewer_send_key(vh, 0x001e, false));

        let mut received = Vec::new();
        let recv_deadline = Instant::now() + Duration::from_secs(2);
        while received.len() < 6 && Instant::now() < recv_deadline {
            if let Ok(ev) = ev_rx.recv_timeout(Duration::from_millis(100)) {
                received.push(ev);
            }
        }
        assert!(received.contains(&InputEvent::RelativePointer { dx: 18, dy: -9 }));
        assert!(received.contains(&InputEvent::Button {
            button: MouseButton::Left,
            pressed: true,
        }));
        assert!(received.contains(&InputEvent::Button {
            button: MouseButton::Left,
            pressed: false,
        }));
        assert!(received.contains(&InputEvent::Wheel { delta: -120 }));
        assert!(received.contains(&InputEvent::Key {
            scan_code: 0x001e,
            pressed: true,
        }));
        assert!(received.contains(&InputEvent::Key {
            scan_code: 0x001e,
            pressed: false,
        }));

        // Confirm Ping/Pong heartbeat updates RTT even with zero video frames
        let mut vs = MdViewerStats::default();
        let rtt_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < rtt_deadline {
            assert!(unsafe { md_viewer_stats(vh, &mut vs) });
            if vs.rtt_ms >= 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(vs.rtt_ms >= 0, "input_only session must measure RTT via Ping/Pong");
        assert_eq!(vs.width, 0);
        assert_eq!(vs.height, 0);
        assert_eq!(vs.video_packets, 0);
        assert_eq!(vs.audio_packets, 0);

        md_viewer_stop_and_destroy(vh);
        stop_host.store(true, std::sync::atomic::Ordering::Relaxed);
        host_thread.join().unwrap();
    }
}

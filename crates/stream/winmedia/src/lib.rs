#![allow(clippy::all)]
//! MoraDesk Windows 媒体与输入栈：
//! - WGC 屏幕采集（`WgcCapture`）
//! - Media Foundation H.264 编解码（`MftEncoder` / `MftDecoder`）
//! - WASAPI 系统音频环回采集（`capture_render_loopback`）与共享模式播放（`audio_playback`）
//! - 键鼠远程注入（`RemoteInput`）
//! - 统一桌面控制层（`desktop`）、原生单帧截图（`snapshot`）、原生 UI Automation 引擎（`uia`）

#![cfg(windows)]

mod audio_loopback;
#[cfg(windows)]
pub mod audio_playback;
mod capture_dxgi;
mod capture_gdi;
mod capture_queue;
mod capture_wgc;
mod clipboard;
mod cursor;
mod decoder_mft;
pub mod desktop;
mod display;
mod display_selection;
mod encoder_mft;
mod remote_input;
pub mod session_broker;
pub mod snapshot;
pub mod uia;
mod virtual_display;
mod wgc_pool;

pub use audio_loopback::{capture_render_loopback, probe_render_loopback, AudioRouteGuard};
pub use capture_wgc::{ensure_console_session, is_session_off_console, WgcCapture};
pub use clipboard::{get_clipboard_text, set_clipboard_text, ClipboardWatcher};
pub use cursor::CursorSensor;
pub use decoder_mft::{has_hw_hevc_decoder, MftDecoder};
pub use desktop::ensure_dpi_awareness;
pub use display::{
    capture_displays, ensure_second_display, restore_display_resolution, set_display_resolution,
    set_display_resolution_and_scale, OriginalDisplayMode, SecondDisplayGuard,
};
pub use display_selection::CaptureDisplay;
pub use encoder_mft::{has_hw_hevc_encoder, MftEncoder};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
}

impl VideoCodec {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}
pub use remote_input::RemoteInput;
pub use session_broker::{
    current_input_desktop_name, is_input_desktop_secure, maybe_run_session0_broker,
    sync_thread_to_input_desktop,
};
pub use virtual_display::{
    default_bundled_driver_dir, install_bundled_virtual_display_driver, launch_elevated_vdd_action,
    prepare_virtual_display_driver, recover_stale_display_watchdogs, run_display_watchdog,
    setup_virtual_display_session, uninstall_virtual_display_driver, virtual_display_driver_status,
    VirtualDisplayDriverStatus, VirtualDisplaySession, VirtualTopologyGuard,
};

/// 初始化 COM（MTA）。调用线程生命周期内有效。
pub fn com_init() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }
}

/// RAII guard enabling 1 ms Windows multimedia timer resolution (`timeBeginPeriod(1)`).
/// Prevents default 15.625 ms sleep quantum overshoots from dropping 60 FPS down to 30/33 FPS.
pub struct HighResTimerGuard {
    active: bool,
}

impl HighResTimerGuard {
    pub fn acquire() -> Self {
        #[link(name = "winmm")]
        extern "system" {
            fn timeBeginPeriod(u_period: u32) -> u32;
        }
        let active = unsafe { timeBeginPeriod(1) == 0 };
        Self { active }
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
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

/// Raises the current capture/encode media thread priority so background services do not jitter
/// 60 FPS frame delivery.
pub fn boost_media_thread_priority() {
    unsafe {
        let h = windows::Win32::System::Threading::GetCurrentThread();
        let _ = windows::Win32::System::Threading::SetThreadPriority(
            h,
            windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST,
        );
    }
}

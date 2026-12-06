#![allow(clippy::all)]
//! MoraDesk 主控端：Linux/Windows 解码 + wgpu 呈现。

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod audio_out;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod imp;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod keyboard_capture;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod keyboard_grab;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod mouse_capture;

#[cfg(target_os = "linux")]
mod niri;

#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use imp::{run_viewer, ViewerOpts};

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
#[derive(Clone, Debug)]
pub struct ViewerOpts {
    pub fps: u32,
    pub bitrate: u32,
    pub parity: u8,
    pub va_device: Option<String>,
    pub display: Option<String>,
    pub auto_resolution: bool,
    pub scale_policy: session::control::ScalePolicy,
    pub virtual_display_mode: session::control::VirtualDisplayMode,
    pub virtual_displays: Option<u8>,
    pub audio_mode: session::control::AudioMode,
    pub window_title: Option<String>,
    pub no_clipboard: bool,
    pub sw: bool,
    pub gpu_decode: bool,
    pub fullscreen: bool,
    pub headless: bool,
    pub duration_sec: u64,
    pub json: String,
    pub warmup_frames: usize,
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
impl Default for ViewerOpts {
    fn default() -> Self {
        Self {
            fps: 60,
            bitrate: 32_000_000,
            parity: 8,
            va_device: None,
            display: None,
            auto_resolution: false,
            scale_policy: session::control::ScalePolicy::Auto,
            virtual_display_mode: session::control::VirtualDisplayMode::default(),
            virtual_displays: None,
            audio_mode: session::control::AudioMode::default(),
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

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn run_viewer(_addr: &str, _opts: ViewerOpts) -> anyhow::Result<()> {
    anyhow::bail!("当前平台尚未接入 Viewer 呈现后端")
}

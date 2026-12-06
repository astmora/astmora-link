#![allow(clippy::all)]
//! Linux 桌面采集：wlr-screencopy（niri/wlroots 合成器验证路线）。
//!
//! 支持多显示输出枚举与切换（`zwlr_output_management_v1` / `wl_output`）以及 Wayland 剪贴板同步。

pub mod clipboard;
pub mod display;
pub mod drm_kms;
pub mod portal_pipewire;
pub mod remote_input;

pub use clipboard::ClipboardWatcher;
pub use display::{
    capture_displays, recover_stale_display_watchdogs, restore_display_resolution,
    run_display_watchdog, runtime_dir, set_display_resolution, set_display_resolution_and_scale,
    setup_virtual_display_session, CaptureDisplay, OriginalOutputMode, VirtualDisplaySession,
    VirtualTopologyGuard,
};
pub use drm_kms::{list_drm_displays, DrmKmsCapture};
pub use portal_pipewire::PortalPipeWireCapture;
pub use remote_input::RemoteInput;

use anyhow::{anyhow, Context, Result};
use media::color::packed32_to_nv12_bt709;
use media::{CpuNv12, FrameMeta, FrameSource, GpuFrame};
use metrics::Clock;
use std::os::fd::AsFd as _;
use std::sync::Arc;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{self, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_frame_v1::{
    self, ZwlrScreencopyFrameV1,
};
use wayland_protocols_wlr::screencopy::v1::client::zwlr_screencopy_manager_v1::{
    self, ZwlrScreencopyManagerV1,
};

pub struct WlrScreencopy {
    /// 持有连接（事件队列生命周期）
    _conn: Connection,
    event_queue: EventQueue<CapState>,
    qh: QueueHandle<CapState>,
    state: CapState,
    clock: Arc<Clock>,
    fps: u32,
    frame_id: u64,
    nv12: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    display_name: String,
    overlay_cursor: i32,
}

struct OutputEntry {
    proxy: WlOutput,
    name: Option<String>,
    width: i32,
    height: i32,
}

struct CapState {
    shm: Option<WlShm>,
    manager: Option<ZwlrScreencopyManagerV1>,
    manager_version: u32,
    outputs: Vec<OutputEntry>,
    selected_output: Option<WlOutput>,
    pool: Option<ShmPool>,
    frame_done: bool,
    frame_failed: bool,
    buffer_done: bool,
    y_invert: bool,
    offered: Option<(wl_shm::Format, usize, usize, usize, u8)>,
}

struct ShmPool {
    map: memmap2::MmapMut,
    pool: WlShmPool,
    buffer: WlBuffer,
    format: wl_shm::Format,
    size: usize,
}

impl Drop for ShmPool {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}

fn shm_format_info(format: wl_shm::Format) -> Option<(u8, bool)> {
    match format {
        wl_shm::Format::Xrgb8888 => Some((0, true)),
        wl_shm::Format::Argb8888 => Some((1, true)),
        wl_shm::Format::Xbgr8888 => Some((2, false)),
        wl_shm::Format::Abgr8888 => Some((3, false)),
        _ => None,
    }
}

impl Dispatch<WlRegistry, ()> for CapState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_shm" => state.shm = Some(registry.bind(name, version.min(1), qh, ())),
                "zwlr_screencopy_manager_v1" => {
                    let bound_ver = version.min(3);
                    state.manager_version = bound_ver;
                    state.manager = Some(registry.bind(name, bound_ver, qh, ()));
                }
                "wl_output" => {
                    let proxy = registry.bind(name, version.min(4), qh, ());
                    state.outputs.push(OutputEntry {
                        proxy,
                        name: None,
                        width: 0,
                        height: 0,
                    });
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlShm, ()> for CapState {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlOutput, ()> for CapState {
    fn event(
        state: &mut Self,
        proxy: &WlOutput,
        event: wayland_client::protocol::wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_client::Proxy;
        let Some(entry) = state
            .outputs
            .iter_mut()
            .find(|o| o.proxy.id() == proxy.id())
        else {
            return;
        };
        match event {
            wayland_client::protocol::wl_output::Event::Name { name } => {
                entry.name = Some(name);
            }
            wayland_client::protocol::wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                let is_current = match flags {
                    wayland_client::WEnum::Value(m) => {
                        m.contains(wayland_client::protocol::wl_output::Mode::Current)
                    }
                    wayland_client::WEnum::Unknown(v) => v & 1 != 0,
                };
                if is_current || entry.width == 0 {
                    entry.width = width;
                    entry.height = height;
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<WlShmPool, ()> for CapState {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wayland_client::protocol::wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlBuffer, ()> for CapState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wayland_client::protocol::wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwlrScreencopyManagerV1, ()> for CapState {
    fn event(
        _: &mut Self,
        _: &ZwlrScreencopyManagerV1,
        _: zwlr_screencopy_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwlrScreencopyFrameV1, ()> for CapState {
    fn event(
        state: &mut Self,
        frame: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format: WEnum::Value(fmt),
                width,
                height,
                stride,
            } => {
                if let Some((rank, _)) = shm_format_info(fmt) {
                    let replace = state
                        .offered
                        .is_none_or(|(_, _, _, _, cur_rank)| rank < cur_rank);
                    if replace {
                        state.offered = Some((
                            fmt,
                            width as usize,
                            height as usize,
                            stride as usize,
                            rank,
                        ));
                    }
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => state.buffer_done = true,
            zwlr_screencopy_frame_v1::Event::Flags {
                flags: WEnum::Value(flags),
            } => state.y_invert = flags.contains(zwlr_screencopy_frame_v1::Flags::YInvert),
            zwlr_screencopy_frame_v1::Event::Ready { .. } => state.frame_done = true,
            zwlr_screencopy_frame_v1::Event::Failed => state.frame_failed = true,
            _ => {}
        }
        let _ = frame;
    }
}

impl WlrScreencopy {
    pub fn connect(clock: Arc<Clock>, fps: u32) -> Result<Self> {
        Self::for_display(clock, fps, None, false)
    }

    pub fn for_display(
        clock: Arc<Clock>,
        fps: u32,
        display_name: Option<&str>,
        capture_cursor: bool,
    ) -> Result<Self> {
        let conn = crate::display::connect_wayland()?;
        let display = conn.display();
        let mut event_queue = conn.new_event_queue();
        let qh = event_queue.handle();
        let _registry = display.get_registry(&qh, ());
        let mut state = CapState {
            shm: None,
            manager: None,
            manager_version: 0,
            outputs: Vec::new(),
            selected_output: None,
            pool: None,
            frame_done: false,
            frame_failed: false,
            buffer_done: false,
            y_invert: false,
            offered: None,
        };
        event_queue
            .roundtrip(&mut state)
            .context("Wayland 首轮往返")?;
        event_queue
            .roundtrip(&mut state)
            .context("Wayland 输出信息往返")?;
        if state.manager.is_none() {
            return Err(anyhow!(
                "合成器未提供 zwlr_screencopy_manager_v1（不支持 wlr-screencopy）"
            ));
        }
        if state.shm.is_none() {
            return Err(anyhow!("合成器未提供 wl_shm"));
        }
        if state.outputs.is_empty() {
            return Err(anyhow!("没有可用输出"));
        }

        let selected_idx = if let Some(target) = display_name {
            state
                .outputs
                .iter()
                .position(|o| {
                    o.name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(target))
                })
                .ok_or_else(|| {
                    let available: Vec<&str> = state
                        .outputs
                        .iter()
                        .filter_map(|o| o.name.as_deref())
                        .collect();
                    anyhow!("未找到 Wayland 显示输出 {target:?}（可用: {available:?}）")
                })?
        } else {
            state
                .outputs
                .iter()
                .enumerate()
                .max_by_key(|(_, o)| i64::from(o.width) * i64::from(o.height))
                .map(|(i, _)| i)
                .unwrap_or(0)
        };
        let chosen_name = state.outputs[selected_idx]
            .name
            .clone()
            .unwrap_or_else(|| format!("output-{selected_idx}"));
        state.selected_output = Some(state.outputs[selected_idx].proxy.clone());

        let mut cap = Self {
            _conn: conn,
            event_queue,
            qh,
            state,
            clock,
            fps,
            frame_id: 0,
            nv12: Vec::new(),
            width: 0,
            height: 0,
            stride: 0,
            display_name: chosen_name,
            overlay_cursor: i32::from(capture_cursor),
        };
        cap.capture_once()?;
        Ok(cap)
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) {
        self.overlay_cursor = i32::from(enabled);
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.fps = fps.max(1);
    }

    fn capture_once(&mut self) -> Result<()> {
        let manager = self.state.manager.clone().expect("connect 已检查");
        let output = self
            .state
            .selected_output
            .clone()
            .ok_or_else(|| anyhow!("没有可用输出"))?;
        self.state.frame_done = false;
        self.state.frame_failed = false;
        self.state.buffer_done = false;
        self.state.y_invert = false;
        self.state.offered = None;
        let frame = manager.capture_output(self.overlay_cursor, &output, &self.qh, ());
        while !self.state.frame_failed
            && !if self.state.manager_version >= 3 {
                self.state.buffer_done
            } else {
                self.state.offered.is_some()
            }
        {
            self.event_queue
                .blocking_dispatch(&mut self.state)
                .context("screencopy 派发")?;
        }
        let offered = if self.state.frame_failed {
            None
        } else {
            self.state.offered
        };
        let Some((fmt, w, h, stride, _)) = offered else {
            frame.destroy();
            return Err(anyhow!("screencopy 失败（buffer 协商阶段）"));
        };
        let size = stride * h;
        if self.state.pool.as_ref().map(|p| (p.size, p.format)) != Some((size, fmt))
            || self.width != w
            || self.height != h
            || self.stride != stride
        {
            self.state.pool = None;
            let fd = rustix::fs::memfd_create(c"moradesk-capture", rustix::fs::MemfdFlags::CLOEXEC)
                .context("memfd 创建")?;
            rustix::fs::ftruncate(&fd, size as u64).context("ftruncate")?;
            let map = unsafe { memmap2::MmapOptions::new().len(size).map_mut(&fd) }
                .context("mmap SHM")?;
            let shm = self.state.shm.clone().expect("connect 已检查");
            let pool = shm.create_pool(fd.as_fd(), size as i32, &self.qh, ());
            let buffer = pool.create_buffer(0, w as i32, h as i32, stride as i32, fmt, &self.qh, ());
            self.state.pool = Some(ShmPool {
                map,
                pool,
                buffer,
                format: fmt,
                size,
            });
            self.width = w;
            self.height = h;
            self.stride = stride;
        }
        let buffer = self.state.pool.as_ref().expect("刚建或复用").buffer.clone();
        frame.copy(&buffer);
        while !self.state.frame_done && !self.state.frame_failed {
            self.event_queue
                .blocking_dispatch(&mut self.state)
                .context("screencopy copy 派发")?;
        }
        frame.destroy();
        if self.state.frame_failed {
            return Err(anyhow!("screencopy copy 失败"));
        }
        Ok(())
    }

    pub fn dims_px(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

impl FrameSource for WlrScreencopy {
    fn next_frame(&mut self, deadline: std::time::Instant) -> Option<(GpuFrame, FrameMeta)> {
        media::synthetic::wait_until(deadline);
        if let Err(e) = self.capture_once() {
            eprintln!("采集失败: {e:#}");
            return None;
        }
        let pool = self.state.pool.as_ref()?;
        let (_, bgr_order) = shm_format_info(pool.format)?;
        let pixels: &[u8] = &pool.map[..pool.size];
        packed32_to_nv12_bt709(
            pixels,
            self.stride,
            self.width,
            self.height,
            bgr_order,
            self.state.y_invert,
            &mut self.nv12,
        );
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

pub enum LinuxCapture {
    Wlr(WlrScreencopy),
    DrmKms(DrmKmsCapture),
    PortalPipeWire(PortalPipeWireCapture),
}

impl LinuxCapture {
    pub fn connect(clock: Arc<Clock>, fps: u32) -> Result<Self> {
        Self::for_display(clock, fps, None, false)
    }

    pub fn for_display(
        clock: Arc<Clock>,
        fps: u32,
        display_name: Option<&str>,
        capture_cursor: bool,
    ) -> Result<Self> {
        let wlr_err = match WlrScreencopy::for_display(
            Arc::clone(&clock),
            fps,
            display_name,
            capture_cursor,
        ) {
            Ok(cap) => return Ok(Self::Wlr(cap)),
            Err(e) => {
                eprintln!("[capture] wlr-screencopy 不可用（{e:#}），尝试 DRM/KMS 采集...");
                e
            }
        };

        let drm_err = match DrmKmsCapture::for_display(
            Arc::clone(&clock),
            fps,
            display_name,
            capture_cursor,
        ) {
            Ok(cap) => return Ok(Self::DrmKms(cap)),
            Err(e) => {
                eprintln!("[capture] drm-kms 不可用（{e:#}），尝试 XDG Portal + PipeWire...");
                e
            }
        };

        match PortalPipeWireCapture::for_display(clock, fps, display_name, capture_cursor) {
            Ok(cap) => Ok(Self::PortalPipeWire(cap)),
            Err(pw_err) => Err(anyhow!(
                "所有 Linux 桌面采集路线均不可用：\n  - wlr-screencopy: {wlr_err:#}\n  - drm-kms: {drm_err:#}\n  - portal-pipewire: {pw_err:#}"
            )),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Wlr(c) => c.display_name(),
            Self::DrmKms(c) => c.display_name(),
            Self::PortalPipeWire(c) => c.display_name(),
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Wlr(_) => "wlr-screencopy",
            Self::DrmKms(_) => "drm-kms",
            Self::PortalPipeWire(_) => "portal-pipewire",
        }
    }

    pub fn set_cursor_capture(&mut self, enabled: bool) {
        match self {
            Self::Wlr(c) => c.set_cursor_capture(enabled),
            Self::DrmKms(c) => c.set_cursor_capture(enabled),
            Self::PortalPipeWire(c) => c.set_cursor_capture(enabled),
        }
    }

    pub fn set_fps(&mut self, fps: u32) {
        match self {
            Self::Wlr(c) => c.set_fps(fps),
            Self::DrmKms(c) => c.set_fps(fps),
            Self::PortalPipeWire(c) => c.set_fps(fps),
        }
    }
}

impl FrameSource for LinuxCapture {
    fn next_frame(&mut self, deadline: std::time::Instant) -> Option<(GpuFrame, FrameMeta)> {
        match self {
            Self::Wlr(c) => c.next_frame(deadline),
            Self::DrmKms(c) => c.next_frame(deadline),
            Self::PortalPipeWire(c) => c.next_frame(deadline),
        }
    }

    fn dims(&self) -> (u16, u16) {
        match self {
            Self::Wlr(c) => c.dims(),
            Self::DrmKms(c) => c.dims(),
            Self::PortalPipeWire(c) => c.dims(),
        }
    }

    fn fps(&self) -> u32 {
        match self {
            Self::Wlr(c) => c.fps(),
            Self::DrmKms(c) => c.fps(),
            Self::PortalPipeWire(c) => c.fps(),
        }
    }
}

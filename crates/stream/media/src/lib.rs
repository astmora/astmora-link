#![allow(clippy::all)]
//! GPU 管线核心类型与契约。
//!
//! - 帧以 GPU 句柄（Dmabuf/D3D11）为一等形态流转；`CpuNv12` 是显式声明的
//!   过渡/回退路径，任何实现不得静默选择 CPU 路径。
//! - 编码契约：一帧进、一接入单元出（one-in/one-out 低延迟契约）。

pub mod bitrate;
pub mod color;
pub mod pacing;
pub mod presentation_mailbox;
pub mod synthetic;

pub use bitrate::BitrateUpdate;
pub use presentation_mailbox::PresentationMailbox;
pub use synthetic::SyntheticSource;

use std::sync::Arc;
use std::time::Instant;

/// 帧级元数据。时间戳为会话 Clock 域微秒（i128 运算防止溢出）。
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameMeta {
    pub frame_id: u64,
    pub pts_us: u64,
    pub idr: bool,
}

/// 紧凑 NV12（BT.709 limited）：stride == width，长度 = w*h*3/2。
#[derive(Clone)]
pub struct CpuNv12 {
    pub data: Arc<Vec<u8>>,
    pub width: u16,
    pub height: u16,
}

impl CpuNv12 {
    pub fn len(&self) -> usize {
        self.width as usize * self.height as usize * 3 / 2
    }
}

/// One owned DMA-BUF object. Plane offsets refer to this allocation, not CPU bytes.
pub struct DmabufObject {
    #[cfg(unix)]
    pub fd: std::os::fd::OwnedFd,
    pub size: u64,
    pub modifier: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct DmabufPlane {
    pub object_index: u32,
    pub offset: u32,
    pub stride: u32,
    /// Separate-layer DRM format (R8 / GR88 for NV12).
    pub fourcc: u32,
}

/// Immutable, producer-synchronized NV12 allocation. Keep the surface lease
/// alive until ALL GPU consumers finish, including consumers on other threads.
pub struct DmabufImage {
    pub objects: Vec<DmabufObject>,
    pub planes: [DmabufPlane; 2],
    pub allocation_width: u32,
    pub allocation_height: u32,
    pub fourcc: u32,
    pub lease: Arc<dyn std::any::Any + Send + Sync>,
}

/// Clones share owned FDs AND the decoder surface lease; dropping the decoder
/// never invalidates an outstanding frame. Width/height are the visible crop.
#[derive(Clone)]
pub struct DmabufFrame {
    pub image: Arc<DmabufImage>,
    pub width: u16,
    pub height: u16,
}

/// GPU-resident D3D11 NV12 surface + pool lease used by Windows zero-copy capture→MFT encode.
#[derive(Clone)]
pub struct D3d11Frame {
    pub width: u16,
    pub height: u16,
    pub handle: Arc<dyn std::any::Any + Send + Sync>,
}

#[derive(Clone)]
pub enum GpuFrame {
    Dmabuf(DmabufFrame),
    D3d11(D3d11Frame),
    /// 显式过渡/回退路径；禁止静默选择。
    CpuNv12(CpuNv12),
}

impl GpuFrame {
    pub fn dims(&self) -> (u16, u16) {
        match self {
            GpuFrame::Dmabuf(f) => (f.width, f.height),
            GpuFrame::D3d11(f) => (f.width, f.height),
            GpuFrame::CpuNv12(f) => (f.width, f.height),
        }
    }
}

/// 编码输出：完整 H.264 接入单元（Annex-B）。
#[derive(Clone, Debug)]
pub struct EncodedAu {
    pub data: Vec<u8>,
    pub meta: FrameMeta,
}

/// 帧源（采集/合成）。`deadline` 为本帧目标产出时刻，实现应等待到点再产出，
/// 超限后不得补睡整拍（v1 教训：overrun 后多睡一拍会把 60 FPS 压到 ~40）。
pub trait FrameSource: Send {
    fn next_frame(&mut self, deadline: Instant) -> Option<(GpuFrame, FrameMeta)>;
    fn dims(&self) -> (u16, u16);
    fn fps(&self) -> u32;
}

pub trait VideoEncoder: Send {
    /// 一帧进、一 AU 出（one-in/one-out；内部驱动到 codec 为阻塞语义）。
    fn encode(
        &mut self,
        frame: GpuFrame,
        meta: FrameMeta,
        force_idr: bool,
    ) -> anyhow::Result<EncodedAu>;
    /// Checked runtime request, not proof of achieved output bitrate.
    /// Error/RestartRequired leaves the acknowledged target unchanged.
    fn set_bitrate(&mut self, bps: u32) -> anyhow::Result<BitrateUpdate>;
    /// Last backend-acknowledged target, not measured output throughput.
    fn bitrate(&self) -> u32;
}

pub trait VideoDecoder: Send {
    fn push(&mut self, au: &EncodedAu) -> anyhow::Result<()>;
    fn take_frame(&mut self) -> anyhow::Result<Option<(GpuFrame, FrameMeta)>>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PresentStats {
    pub submitted: bool,
}

pub trait Presenter: Send {
    fn present(&mut self, frame: &GpuFrame) -> anyhow::Result<PresentStats>;
    fn alive(&self) -> bool;
}

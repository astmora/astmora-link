#![allow(clippy::all)]
//! VAAPI/libx264 编解码安全封装，实现 `media` 的编解码契约。
//! C shim 见 `src/shim.c`（移植自 v1，色彩修正 BT.709 limited）。

use anyhow::{anyhow, Context};
use media::{BitrateUpdate, CpuNv12, EncodedAu, FrameMeta, GpuFrame, VideoDecoder, VideoEncoder};
use std::os::raw::{c_char, c_int};
use std::ptr;

#[cfg(test)]
mod decoder_output_tests;
mod output_buffers;

#[link(name = "mlv_shim")]
extern "C" {
    fn mlv_encoder_new(
        name: *const c_char,
        device: *const c_char,
        width: c_int,
        height: c_int,
        fps: c_int,
        bitrate: c_int,
        max_qp: c_int,
        error: *mut c_int,
    ) -> *mut MlvEncoder;
    fn mlv_encoder_free(e: *mut MlvEncoder);
    fn mlv_encoder_send(
        e: *mut MlvEncoder,
        nv12: *const u8,
        len: usize,
        pts: i64,
        idr: c_int,
    ) -> c_int;
    fn mlv_encoder_receive(
        e: *mut MlvEncoder,
        data: *mut *const u8,
        len: *mut usize,
        pts: *mut i64,
        key: *mut c_int,
    ) -> c_int;

    fn mlv_decoder_new_codec(
        codec_name: *const c_char,
        width: c_int,
        height: c_int,
        device: *const c_char,
        hardware: c_int,
        error: *mut c_int,
    ) -> *mut MlvDecoder;
    fn mlv_decoder_free(d: *mut MlvDecoder);
    fn mlv_decoder_send(d: *mut MlvDecoder, data: *const u8, len: usize, pts: i64) -> c_int;
    fn mlv_decoder_receive(d: *mut MlvDecoder, pts: *mut i64, key: *mut c_int) -> c_int;
    fn mlv_decoder_copy_nv12(d: *mut MlvDecoder, bytes: *mut u8, len: usize) -> c_int;
    fn mlv_decoder_gpu_output(d: *mut MlvDecoder) -> c_int;
    fn mlv_decoder_export(d: *mut MlvDecoder, out: *mut MlvDmabuf) -> c_int;
    fn mlv_dmabuf_release(lease: *mut std::ffi::c_void);
}

#[repr(C)]
#[derive(Default)]
struct MlvDmabuf {
    fds: [c_int; 4],
    sizes: [u32; 4],
    modifiers: [u64; 4],
    num_objects: u32,
    width: u32,
    height: u32,
    fourcc: u32,
    object_index: [u32; 2],
    offsets: [u32; 2],
    pitches: [u32; 2],
    formats: [u32; 2],
    lease: *mut std::ffi::c_void,
}

struct SurfaceLease(*mut std::ffi::c_void);
// Only owns an immutable AVFrame reference; no codec calls cross this seam.
// FFmpeg buffer refcounts and the retained hw_frames_ctx are thread safe.
unsafe impl Send for SurfaceLease {}
unsafe impl Sync for SurfaceLease {}
impl Drop for SurfaceLease {
    fn drop(&mut self) {
        unsafe { mlv_dmabuf_release(self.0) };
    }
}

#[repr(C)]
struct MlvEncoder {
    _private: [u8; 0],
}
#[repr(C)]
struct MlvDecoder {
    _private: [u8; 0],
}

fn av_err(neg: c_int) -> String {
    let mut buf = [0 as std::os::raw::c_char; 128];
    if unsafe { av_strerror(neg, buf.as_mut_ptr(), buf.len()) } == 0 {
        unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    } else {
        format!("av error {neg}")
    }
}

// libavutil 的错误串接口，避免整体绑定
extern "C" {
    fn av_strerror(errnum: c_int, errbuf: *mut std::os::raw::c_char, errbuf_size: usize) -> c_int;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    VAAPI,
    VaapiHevc,
    /// 显式软件回退（CLI `--sw-fallback`），禁止静默选择。
    LibX264,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
}

impl Codec {
    fn c_name(self) -> &'static [u8] {
        match self {
            Self::H264 => b"h264\0",
            Self::Hevc => b"hevc\0",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum RateControl {
    /// Preserve the existing QP ceiling (28), even when the bitrate overshoots.
    #[default]
    QualityBounded,
    /// Allow QP up to 51 to prioritize the requested bitrate; quality can decrease.
    /// Driver output may still overshoot, so measure rather than assume a cap.
    BitratePriority,
}

impl RateControl {
    fn max_qp(self) -> c_int {
        match self {
            Self::QualityBounded => 28,
            Self::BitratePriority => 51,
        }
    }
}

impl Backend {
    fn name(&self) -> &'static [u8] {
        match self {
            Backend::VAAPI => b"h264_vaapi\0",
            Backend::VaapiHevc => b"hevc_vaapi\0",
            Backend::LibX264 => b"libx264\0",
        }
    }
    fn display(&self) -> &'static str {
        match self {
            Backend::VAAPI => "h264_vaapi",
            Backend::VaapiHevc => "hevc_vaapi",
            Backend::LibX264 => "libx264",
        }
    }
}

pub struct Encoder {
    raw: *mut MlvEncoder,
    bitrate: u32,
    backend: &'static str,
}

unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(
        backend: Backend,
        width: u16,
        height: u16,
        fps: u32,
        bitrate: u32,
    ) -> anyhow::Result<Self> {
        Self::with_device(backend, width, height, fps, bitrate, None)
    }

    /// device: VAAPI DRM 渲染节点（如 /dev/dri/renderD129）；None 用驱动默认。
    /// 多卡机器默认节点可能没有媒体驱动——建议按 `probe_devices` 顺序尝试。
    pub fn with_device(
        backend: Backend,
        width: u16,
        height: u16,
        fps: u32,
        bitrate: u32,
        device: Option<&str>,
    ) -> anyhow::Result<Self> {
        Self::with_rate_control(
            backend,
            width,
            height,
            fps,
            bitrate,
            device,
            RateControl::default(),
        )
    }

    pub fn with_rate_control(
        backend: Backend,
        width: u16,
        height: u16,
        fps: u32,
        bitrate: u32,
        device: Option<&str>,
        rate_control: RateControl,
    ) -> anyhow::Result<Self> {
        media::bitrate::validate_bitrate(bitrate)?;
        let cdev = device
            .map(std::ffi::CString::new)
            .transpose()
            .context("设备路径含内部 NUL")?;
        let mut err: c_int = 0;
        let raw = unsafe {
            mlv_encoder_new(
                backend.name().as_ptr().cast(),
                cdev.as_deref().map_or(ptr::null(), |c| c.as_ptr()),
                width as c_int,
                height as c_int,
                fps as c_int,
                bitrate as c_int,
                rate_control.max_qp(),
                &mut err,
            )
        };
        if raw.is_null() {
            return Err(anyhow!(
                "编码器 {} 创建失败(device={:?}): {}",
                backend.display(),
                device,
                av_err(err)
            ));
        }
        Ok(Self {
            raw,
            bitrate,
            backend: backend.display(),
        })
    }

    pub fn backend(&self) -> &'static str {
        self.backend
    }
}

fn render_node_rank(n: u32) -> (bool, bool, std::cmp::Reverse<u32>) {
    let drm_dir = format!("/sys/class/drm/renderD{n}/device/drm");
    let has_physical_output = std::fs::read_dir(&drm_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|s| s.starts_with("card"))
        })
        .any(|card| {
            std::fs::read_dir(card.path())
                .ok()
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .any(|conn| {
                    let name = conn.file_name();
                    let Some(s) = name.to_str() else { return false };
                    if !s.starts_with("card") || s.contains("Virtual") || s.contains("Writeback") {
                        return false;
                    }
                    std::fs::read_to_string(conn.path().join("status"))
                        .is_ok_and(|st| st.trim() == "connected")
                })
        });
    let vendor_path = format!("/sys/class/drm/renderD{n}/device/vendor");
    let is_discrete = std::fs::read_to_string(&vendor_path).is_ok_and(|v| {
        let trimmed = v.trim();
        trimmed.eq_ignore_ascii_case("0x1002") || trimmed.eq_ignore_ascii_case("0x10de")
    });
    (has_physical_output, is_discrete, std::cmp::Reverse(n))
}

/// 多卡探测顺序：优先有物理连接的独立渲染节点，其次其他节点，最后 `None` 兜底。
pub fn probe_devices() -> Vec<Option<String>> {
    let mut ranked = Vec::new();
    for n in 128..140u32 {
        let p = format!("/dev/dri/renderD{n}");
        if std::path::Path::new(&p).exists() {
            ranked.push((render_node_rank(n), p));
        }
    }
    ranked.sort_by(|a, b| {
        b.0 .0
            .cmp(&a.0 .0)
            .then_with(|| b.0 .1.cmp(&a.0 .1))
            .then_with(|| a.0 .2 .0.cmp(&b.0 .2 .0))
    });
    let mut out: Vec<Option<String>> = ranked.into_iter().map(|(_, p)| Some(p)).collect();
    out.push(None);
    out
}

/// 探测本机是否存在可用的 VAAPI HEVC 硬件解码器。
pub fn probe_hevc_decode(va_device: Option<&str>) -> bool {
    let devices: Vec<Option<String>> = match va_device {
        Some(d) => vec![Some(d.to_string())],
        None => probe_devices(),
    };
    devices
        .iter()
        .any(|d| Decoder::with_device_codec(DecodeBackend::VAAPI, Codec::Hevc, 1280, 720, d.as_deref()).is_ok())
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { mlv_encoder_free(self.raw) };
    }
}

impl VideoEncoder for Encoder {
    fn encode(
        &mut self,
        frame: GpuFrame,
        meta: FrameMeta,
        force_idr: bool,
    ) -> anyhow::Result<EncodedAu> {
        let nv = match frame {
            GpuFrame::CpuNv12(nv) => nv,
            GpuFrame::Dmabuf(_) => {
                return Err(anyhow!(
                    "M0 编码器仅接受 CpuNv12（dmabuf 直通为 M1 项，见 ADR-001）"
                ));
            }
            GpuFrame::D3d11(_) => {
                return Err(anyhow!("VAAPI 编码器不支持 Windows D3D11 帧"));
            }
        };
        if nv.width as usize * nv.height as usize * 3 / 2 != nv.data.len() {
            return Err(anyhow!("NV12 长度与尺寸不符"));
        }
        let r = unsafe {
            mlv_encoder_send(
                self.raw,
                nv.data.as_ptr(),
                nv.data.len(),
                meta.frame_id as i64,
                force_idr as c_int,
            )
        };
        if r != 0 {
            return Err(anyhow!("编码送帧失败({r}): {}", av_err(r)));
        }
        let (mut data, mut len, mut pts, mut key) = (ptr::null::<u8>(), 0usize, 0i64, 0);
        let r = unsafe { mlv_encoder_receive(self.raw, &mut data, &mut len, &mut pts, &mut key) };
        if r != 1 {
            return Err(anyhow!(
                "违反 one-in/one-out 契约：送帧后无输出 (status={r})"
            ));
        }
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        let mut out_meta = meta;
        out_meta.idr = key != 0;
        Ok(EncodedAu {
            data: bytes,
            meta: out_meta,
        })
    }

    fn set_bitrate(&mut self, bps: u32) -> anyhow::Result<BitrateUpdate> {
        media::bitrate::validate_bitrate(bps)?;
        // Neither adapter has a verified FFmpeg runtime reconfiguration path.
        // Do not mutate AVCodecContext and pretend the driver was reconfigured.
        Ok(if bps == self.bitrate {
            BitrateUpdate::Unchanged
        } else {
            BitrateUpdate::RestartRequired
        })
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }
}

#[derive(Clone, Copy)]
pub enum DecodeBackend {
    VAAPI,
    Software,
}

/// Match a decoded output to its submitted packet metadata.
fn take_output_meta(
    pending: &mut std::collections::VecDeque<FrameMeta>,
    pts: i64,
) -> anyhow::Result<FrameMeta> {
    anyhow::ensure!(pts >= 0, "decode output has invalid pts={pts}");
    let index = pending
        .iter()
        .position(|m| m.frame_id == pts as u64)
        .with_context(|| format!("decode output pts={pts} has no submitted metadata"))?;
    // No B frames: an output with a later PTS retires earlier discarded inputs.
    let meta = pending[index];
    pending.drain(..=index);
    Ok(meta)
}

#[cfg(test)]
mod decode_metadata_tests {
    use super::*;
    #[test]
    fn skipped_decoder_output_matches_pts_not_fifo_position() {
        let mut q = [466, 467, 475]
            .map(|frame_id| FrameMeta {
                frame_id,
                pts_us: frame_id * 100,
                idr: frame_id == 475,
            })
            .into_iter()
            .collect();
        let meta = take_output_meta(&mut q, 475).unwrap();
        assert_eq!((meta.frame_id, meta.pts_us, meta.idr), (475, 47500, true));
        assert!(q.is_empty());
    }
    #[test]
    fn unknown_or_negative_pts_is_rejected_without_consuming_metadata() {
        for pts in [-1, 469] {
            let mut q = [FrameMeta {
                frame_id: 466,
                ..Default::default()
            }]
            .into_iter()
            .collect();
            assert!(take_output_meta(&mut q, pts).is_err());
            assert_eq!(q.len(), 1);
        }
    }

    #[test]
    fn hevc_vaapi_encode_decode_roundtrip_if_hardware_present() {
        let mut enc_opt = None;
        let mut dev_used = None;
        for dev in probe_devices() {
            if let Ok(e) = Encoder::with_device(Backend::VaapiHevc, 1280, 720, 60, 8_000_000, dev.as_deref()) {
                enc_opt = Some(e);
                dev_used = dev;
                break;
            }
        }
        let Some(mut enc) = enc_opt else {
            return;
        };
        let mut dec = Decoder::with_device_codec(DecodeBackend::VAAPI, Codec::Hevc, 1280, 720, dev_used.as_deref())
            .expect("VAAPI HEVC decoder opens on device supporting hevc_vaapi");
        let nv12 = std::sync::Arc::new(vec![128u8; 1280 * 720 * 3 / 2]);
        for i in 0..3u64 {
            let au = enc
                .encode(
                    GpuFrame::CpuNv12(CpuNv12 {
                        data: std::sync::Arc::clone(&nv12),
                        width: 1280,
                        height: 720,
                    }),
                    FrameMeta {
                        frame_id: i,
                        pts_us: i * 16_666,
                        idr: i == 0,
                    },
                    i == 0,
                )
                .expect("hevc_vaapi encode");
            assert!(!au.data.is_empty());
            dec.push(&au).expect("VAAPI HEVC push");
            let out = dec.take_frame().expect("VAAPI HEVC take_frame");
            let (GpuFrame::CpuNv12(frame), meta) = out.expect("one-in one-out HEVC decode") else {
                panic!("expected CpuNv12");
            };
            assert_eq!((frame.width, frame.height, meta.frame_id), (1280, 720, i));
        }
    }
}

pub struct Decoder {
    raw: *mut MlvDecoder,
    width: u16,
    height: u16,
    /// Submitted metadata, retired by actual output PTS (decoder can drop inputs).
    pending_meta: std::collections::VecDeque<FrameMeta>,
    output: output_buffers::OutputBuffers,
    gpu_output: bool,
}

unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new(backend: DecodeBackend, width: u16, height: u16) -> anyhow::Result<Self> {
        Self::with_device(backend, width, height, None)
    }

    pub fn with_device(
        backend: DecodeBackend,
        width: u16,
        height: u16,
        device: Option<&str>,
    ) -> anyhow::Result<Self> {
        Self::with_device_codec(backend, Codec::H264, width, height, device)
    }

    pub fn with_device_codec(
        backend: DecodeBackend,
        codec: Codec,
        width: u16,
        height: u16,
        device: Option<&str>,
    ) -> anyhow::Result<Self> {
        let mut err: c_int = 0;
        let hw = matches!(backend, DecodeBackend::VAAPI) as c_int;
        let cdev = if hw != 0 {
            device
                .map(std::ffi::CString::new)
                .transpose()
                .context("设备路径含内部 NUL")?
        } else {
            None
        };
        let raw = unsafe {
            mlv_decoder_new_codec(
                codec.c_name().as_ptr().cast(),
                width as c_int,
                height as c_int,
                cdev.as_deref().map_or(ptr::null(), |c| c.as_ptr()),
                hw,
                &mut err,
            )
        };
        if raw.is_null() {
            let name = if hw != 0 {
                "VAAPI 硬解"
            } else {
                "软件解码"
            };
            return Err(anyhow!(
                "解码器({name}/{})创建失败(device={device:?}): {}",
                codec.display(),
                av_err(err)
            ));
        }
        Ok(Self {
            raw,
            width,
            height,
            pending_meta: Default::default(),
            output: output_buffers::OutputBuffers::new(width as usize * height as usize * 3 / 2),
            gpu_output: false,
        })
    }

    /// Explicit VAAPI surface output. No download or CPU fallback on failure.
    pub fn with_dmabuf(width: u16, height: u16, device: Option<&str>) -> anyhow::Result<Self> {
        Self::with_dmabuf_codec(Codec::H264, width, height, device)
    }

    /// Explicit VAAPI surface output for the selected codec (`H264` or `Hevc`).
    pub fn with_dmabuf_codec(
        codec: Codec,
        width: u16,
        height: u16,
        device: Option<&str>,
    ) -> anyhow::Result<Self> {
        let mut decoder = Self::with_device_codec(DecodeBackend::VAAPI, codec, width, height, device)?;
        let r = unsafe { mlv_decoder_gpu_output(decoder.raw) };
        anyhow::ensure!(r == 0, "开启 DMA-BUF 解码输出失败: {}", av_err(r));
        decoder.gpu_output = true;
        Ok(decoder)
    }

    fn export_frame(&mut self) -> anyhow::Result<GpuFrame> {
        use std::os::fd::FromRawFd;
        use std::sync::Arc;
        let mut out = MlvDmabuf::default();
        let r = unsafe { mlv_decoder_export(self.raw, &mut out) };
        anyhow::ensure!(r == 0, "导出 VAAPI DMA-BUF 失败: {}", av_err(r));
        // The shim validates all indices and transfers every FD exactly once.
        let objects = (0..out.num_objects as usize)
            .map(|i| media::DmabufObject {
                fd: unsafe { std::os::fd::OwnedFd::from_raw_fd(out.fds[i]) },
                size: u64::from(out.sizes[i]),
                modifier: out.modifiers[i],
            })
            .collect();
        Ok(GpuFrame::Dmabuf(media::DmabufFrame {
            width: self.width,
            height: self.height,
            image: Arc::new(media::DmabufImage {
                objects,
                planes: std::array::from_fn(|p| media::DmabufPlane {
                    object_index: out.object_index[p],
                    offset: out.offsets[p],
                    stride: out.pitches[p],
                    fourcc: out.formats[p],
                }),
                allocation_width: out.width,
                allocation_height: out.height,
                fourcc: out.fourcc,
                lease: Arc::new(SurfaceLease(out.lease)),
            }),
        }))
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { mlv_decoder_free(self.raw) };
    }
}

impl VideoDecoder for Decoder {
    fn push(&mut self, au: &EncodedAu) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.pending_meta.len() < 240,
            "decoder stalled: 240 pending inputs"
        );
        anyhow::ensure!(
            au.meta.frame_id <= i64::MAX as u64,
            "decoder frame id exceeds PTS domain"
        );
        self.pending_meta.push_back(au.meta);
        let r = unsafe {
            mlv_decoder_send(
                self.raw,
                au.data.as_ptr(),
                au.data.len(),
                au.meta.frame_id as i64,
            )
        };
        if r != 0 {
            self.pending_meta.pop_back();
            return Err(anyhow!("解码送包失败({r}): {}", av_err(r)));
        }
        Ok(())
    }

    fn take_frame(&mut self) -> anyhow::Result<Option<(GpuFrame, FrameMeta)>> {
        let (mut pts, mut key) = (0i64, 0);
        let r = unsafe { mlv_decoder_receive(self.raw, &mut pts, &mut key) };
        match r {
            0 => Ok(None),
            1 => {
                let mut m = take_output_meta(&mut self.pending_meta, pts)?;
                m.idr = key != 0;
                if self.gpu_output {
                    return Ok(Some((self.export_frame()?, m)));
                }
                let raw = self.raw;
                let data = self.output.write(|bytes| {
                    // The slice has the exact validated dimensions and is exclusively
                    // owned until the complete output is published below.
                    let r = unsafe { mlv_decoder_copy_nv12(raw, bytes.as_mut_ptr(), bytes.len()) };
                    anyhow::ensure!(r == 0, "解码输出失败({r}): {}", av_err(r));
                    Ok(())
                })?;
                Ok(Some((
                    GpuFrame::CpuNv12(CpuNv12 {
                        data,
                        width: self.width,
                        height: self.height,
                    }),
                    m,
                )))
            }
            other => Err(anyhow!("解码失败({other}): {}", av_err(other)).context("解码器")),
        }
    }
}

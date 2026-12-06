//! Windows Media Foundation H.264 解码器（优先 D3D11 DXVA 硬件解码，不支持时明确回退 CPU 解码）。
//!
//! 外部维持统一的 `CpuNv12` 输出契约以兼容当前 `wgpu` 呈现器；当本机 GPU 支持 DXVA2/D3D11
//! 视频解码时，由 `MSH264DecoderMFT` + `IMFDXGIDeviceManager` 在硬件解码器上完成 H.264 解码，
//! 再经复用 D3D11 NV12 staging 纹理快速读回可见区域。

use crate::VideoCodec;
use anyhow::{anyhow, Context, Result};
use media::{CpuNv12, EncodedAu, FrameMeta, GpuFrame, VideoDecoder};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::{Arc, OnceLock};
use windows::core::{Interface, Result as WinResult, GUID, PWSTR};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Variant::VARIANT;

/// Reuse compact NV12 output buffers once consumers release their `Arc` references.
/// Eliminates 60fps 3–12 MiB `VirtualAlloc`/`VirtualFree` page-fault churn on Windows.
const OUTPUT_CACHE_SLOTS: usize = 4;

struct OutputBuffers {
    len: usize,
    slots: Vec<Arc<Vec<u8>>>,
    replace: usize,
}

impl OutputBuffers {
    fn new(len: usize) -> Self {
        Self {
            len,
            slots: Vec::with_capacity(OUTPUT_CACHE_SLOTS),
            replace: 0,
        }
    }

    fn write(&mut self, fill: impl FnOnce(&mut [u8]) -> Result<()>) -> Result<Arc<Vec<u8>>> {
        let index = if let Some(index) = self
            .slots
            .iter_mut()
            .position(|slot| Arc::get_mut(slot).is_some())
        {
            index
        } else {
            let buffer = Arc::new(vec![0u8; self.len]);
            if self.slots.len() < OUTPUT_CACHE_SLOTS {
                self.slots.push(buffer);
                self.slots.len() - 1
            } else {
                let index = self.replace;
                self.replace = (index + 1) % OUTPUT_CACHE_SLOTS;
                self.slots[index] = buffer;
                index
            }
        };
        let slot = &mut self.slots[index];
        fill(Arc::get_mut(slot).expect("output buffer is exclusively owned"))?;
        Ok(Arc::clone(slot))
    }
}

struct DxvaContext {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    _manager: IMFDXGIDeviceManager,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
}

pub struct MftDecoder {
    transform: IMFTransform,
    activate: Option<IMFActivate>,
    dxva: Option<DxvaContext>,
    codec: VideoCodec,
    width: u16,
    height: u16,
    /// Coded size: H.264 rounds up to 16-pixel macroblocks, HEVC up to 64-pixel CTUs.
    coded_width: u16,
    coded_height: u16,
    fps: u32,
    pending_meta: VecDeque<FrameMeta>,
    output: OutputBuffers,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

unsafe impl Send for MftDecoder {}

/// H.264 coded size is the session size, or up to 15 pixels larger on a side.
#[cfg(test)]
fn macroblock_padded(session: u16, coded: u16) -> bool {
    coded >= session && coded - session < 16
}

fn coded_size_valid(codec: VideoCodec, session: u16, coded: u16) -> bool {
    let max_pad = match codec {
        VideoCodec::H264 => 16,
        VideoCodec::Hevc => 64,
    };
    coded >= session && coded - session < max_pad
}

unsafe fn select_hw_dxgi_adapter() -> Option<(IDXGIAdapter, String)> {
    let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
    let mut idx = 0u32;
    while let Ok(adapter1) = factory.EnumAdapters1(idx) {
        idx += 1;
        let Ok(desc) = adapter1.GetDesc1() else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..end]);
        if let Ok(base) = adapter1.cast::<IDXGIAdapter>() {
            return Some((base, name));
        }
    }
    None
}

unsafe fn try_enable_dxva(transform: &IMFTransform) -> Result<Option<(DxvaContext, String)>> {
    if std::env::var("MORADESK_WIN_DECODER_SW")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
    {
        return Ok(None);
    }
    let aware = transform
        .GetAttributes()
        .ok()
        .and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok())
        .unwrap_or(0);
    if aware == 0 {
        return Ok(None);
    }
    let hw = select_hw_dxgi_adapter();
    let (adapter_base, adapter_name) = match hw {
        Some((a, name)) => (Some(a), name),
        None => (None, "default".to_string()),
    };
    let mut device_opt: Option<ID3D11Device> = None;
    let mut ctx_opt: Option<ID3D11DeviceContext> = None;
    let mut level = D3D_FEATURE_LEVEL(0);
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    D3D11CreateDevice(
        adapter_base.as_ref(),
        if adapter_base.is_some() {
            D3D_DRIVER_TYPE_UNKNOWN
        } else {
            D3D_DRIVER_TYPE_HARDWARE
        },
        Default::default(),
        flags,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut device_opt),
        Some(&mut level),
        Some(&mut ctx_opt),
    )
    .map_err(|e| anyhow!("D3D11CreateDevice(VIDEO_SUPPORT): {e}"))?;
    let device = device_opt.ok_or_else(|| anyhow!("D3D11Device 为空"))?;
    let ctx = ctx_opt.ok_or_else(|| anyhow!("D3D11DeviceContext 为空"))?;
    if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    let mut reset_token = 0u32;
    let mut mgr_opt: Option<IMFDXGIDeviceManager> = None;
    MFCreateDXGIDeviceManager(&mut reset_token, &mut mgr_opt)
        .map_err(|e| anyhow!("MFCreateDXGIDeviceManager: {e}"))?;
    let manager = mgr_opt.ok_or_else(|| anyhow!("IMFDXGIDeviceManager 为空"))?;
    manager
        .ResetDevice(&device, reset_token)
        .map_err(|e| anyhow!("IMFDXGIDeviceManager.ResetDevice: {e}"))?;
    transform
        .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
        .map_err(|e| anyhow!("MFT_MESSAGE_SET_D3D_MANAGER: {e}"))?;
    Ok(Some((
        DxvaContext {
            device,
            ctx,
            _manager: manager,
            staging: None,
        },
        adapter_name,
    )))
}

unsafe fn find_nv12_output_type(transform: &IMFTransform) -> Option<IMFMediaType> {
    for idx in 0..16u32 {
        let Ok(media) = transform.GetOutputAvailableType(0, idx) else {
            break;
        };
        if media
            .GetGUID(&MF_MT_SUBTYPE)
            .is_ok_and(|g| g == MFVideoFormat_NV12)
        {
            return Some(media);
        }
    }
    None
}

fn set_common_video_type(
    subtype: &windows::core::GUID,
    width: u16,
    height: u16,
    fps: u32,
) -> WinResult<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(width) << 32) | u64::from(height),
        )?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(t)
    }
}

fn input_type(width: u16, height: u16, fps: u32) -> WinResult<IMFMediaType> {
    unsafe {
        let t = set_common_video_type(&MFVideoFormat_H264, width, height, fps)?;
        // Live Quick Sync emits High profile (CABAC, 8x8). The software decoder
        // still accepts a Baseline fallback bitstream when the type says High.
        t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 0)?;
        Ok(t)
    }
}

fn hevc_input_type(
    subtype: &GUID,
    width: u16,
    height: u16,
    fps: u32,
    with_profile: bool,
) -> WinResult<IMFMediaType> {
    unsafe {
        let t = set_common_video_type(subtype, width, height, fps)?;
        if with_profile {
            let _ = t.SetUINT32(
                &MF_MT_MPEG2_PROFILE,
                eAVEncH265VProfile_Main_420_8.0 as u32,
            );
        }
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 0)?;
        Ok(t)
    }
}

unsafe fn activate_friendly_name(act: &IMFActivate) -> String {
    let mut pw = PWSTR::null();
    let mut len = 0u32;
    if act
        .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pw, &mut len)
        .is_ok()
    {
        let s = pw
            .to_string()
            .unwrap_or_else(|_| "HEVC Decoder MFT".into());
        CoTaskMemFree(Some(pw.0.cast()));
        return s;
    }
    "HEVC Decoder MFT".into()
}

unsafe fn enumerate_hevc_decoders(subtype: GUID) -> Vec<IMFActivate> {
    let in_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    if MFTEnumEx(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG_SYNCMFT
            | MFT_ENUM_FLAG_LOCALMFT
            | MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_SORTANDFILTER,
        Some(&in_info),
        Some(&out_info),
        &mut array,
        &mut count,
    )
    .is_err()
        || array.is_null()
    {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        if let Some(act) = (*array.add(i)).take() {
            out.push(act);
        }
    }
    CoTaskMemFree(Some(array.cast()));
    out
}

/// 探测当前 Windows 机器是否具备可用的 D3D11 DXVA HEVC 硬件解码器（结果按进程缓存）。
///
/// 探测必须在独立子线程中初始化 MTA COM，严禁在 GUI 主线程调用 `CoInitializeEx(COINIT_MULTITHREADED)`，
/// 否则后续 `winit::EventLoop` 的 `OleInitialize` (STA) 会因 `RPC_E_CHANGED_MODE` 触发 panic。
pub fn has_hw_hevc_decoder() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| {
        if std::env::var("MORADESK_WIN_DECODER_SW")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
        {
            return false;
        }
        std::thread::Builder::new()
            .name("hevc-dec-probe".into())
            .spawn(|| {
                crate::com_init();
                let ok = match unsafe { MftDecoder::new_with_codec_quiet(VideoCodec::Hevc, 1920, 1080, 60, true) } {
                    Ok(dec) => dec.is_dxva(),
                    Err(e) => {
                        eprintln!("[winmedia] HEVC DXVA 硬件解码探测不可用（将使用 H.264）: {e:#}");
                        false
                    }
                };
                unsafe {
                    windows::Win32::System::Com::CoUninitialize();
                }
                ok
            })
            .ok()
            .and_then(|h| h.join().ok())
            .unwrap_or(false)
    })
}

fn output_type(width: u16, height: u16, fps: u32) -> WinResult<IMFMediaType> {
    unsafe {
        let t = set_common_video_type(&MFVideoFormat_NV12, width, height, fps)?;
        let stride = u32::from(width);
        let sample_size = u32::from(width)
            .saturating_mul(u32::from(height))
            .saturating_mul(3)
            / 2;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, stride)?;
        t.SetUINT32(&MF_MT_SAMPLE_SIZE, sample_size)?;
        t.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        // Keep the stream's color declaration aligned with the host and the
        // wgpu presenter: BT.709 limited range.
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(t)
    }
}

impl MftDecoder {
    /// # Safety
    /// The calling thread must have initialized COM (MTA).  The returned MFT
    /// remains bound to that thread and is moved only through the `Send`
    /// contract used by the viewer's dedicated receive/decode thread.
    pub unsafe fn new(width: u16, height: u16, fps: u32) -> Result<Self> {
        Self::new_with_codec(VideoCodec::H264, width, height, fps)
    }

    pub unsafe fn new_with_codec(
        codec: VideoCodec,
        width: u16,
        height: u16,
        fps: u32,
    ) -> Result<Self> {
        Self::new_with_codec_quiet(codec, width, height, fps, false)
    }

    unsafe fn new_with_codec_quiet(
        codec: VideoCodec,
        width: u16,
        height: u16,
        fps: u32,
        quiet: bool,
    ) -> Result<Self> {
        anyhow::ensure!(
            width >= 2 && height >= 2 && width % 2 == 0 && height % 2 == 0,
            "解码尺寸必须为正偶数：{width}x{height}"
        );
        anyhow::ensure!((1..=240).contains(&fps), "解码帧率非法：{fps}");

        MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| anyhow!("MFStartup: {e}"))?;
        let result = match codec {
            VideoCodec::H264 => Self::open_h264(width, height, fps, quiet),
            VideoCodec::Hevc => Self::open_hevc_dxva(width, height, fps, quiet),
        };
        if result.is_err() {
            let _ = MFShutdown();
        }
        result
    }

    pub fn is_dxva(&self) -> bool {
        self.dxva.is_some()
    }

    unsafe fn open_h264(width: u16, height: u16, fps: u32, quiet: bool) -> Result<Self> {
        let transform: IMFTransform =
            CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| anyhow!("创建 MSH264DecoderMFT: {e}"))?;
        // Default buffering holds about a second of frames. RDP shows the
        // newest picture; this decoder should too.
        if let Ok(attrs) = transform.GetAttributes() {
            if let Err(e) = attrs.SetUINT32(&MF_LOW_LATENCY, 1) {
                if !quiet {
                    eprintln!("解码器未接受低延迟标记: {e}");
                }
            }
        }
        let dxva = match try_enable_dxva(&transform) {
            Ok(Some((ctx, adapter_name))) => {
                if !quiet {
                    eprintln!(
                        "[winmedia] MftDecoder(h264) 已启用 D3D11 DXVA 硬件解码 ({adapter_name}, {width}x{height}@{fps})"
                    );
                }
                Some(ctx)
            }
            Ok(None) => {
                if !quiet {
                    eprintln!("[winmedia] MftDecoder(h264) 使用 CPU 软解路径 ({width}x{height}@{fps})");
                }
                None
            }
            Err(e) => {
                if !quiet {
                    eprintln!("[winmedia] MftDecoder(h264) DXVA 硬件解码初始化失败，改用 CPU 解码: {e:#}");
                }
                None
            }
        };
        if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
            // MSH264DecoderMFT 要求 CODECAPI_AVLowLatencyMode 为 VT_UI4（1u32），传 VT_BOOL 会报 0x80070057。
            if let Err(e) = codec_api
                .SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32))
                .or_else(|_| codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true)))
            {
                if !quiet {
                    eprintln!("解码器未接受 AVLowLatencyMode: {e}");
                }
            }
            let workers = std::thread::available_parallelism()
                .map(|n| n.get().clamp(2, 6) as u32)
                .unwrap_or(4);
            let _ = codec_api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &VARIANT::from(workers));
        }
        let input = input_type(width, height, fps)?;
        transform
            .SetInputType(0, &input, 0)
            .map_err(|e| anyhow!("设置 H.264 输入类型: {e}"))?;

        Self::finish_open(transform, None, dxva, VideoCodec::H264, width, height, fps)
    }

    unsafe fn open_hevc_dxva(width: u16, height: u16, fps: u32, quiet: bool) -> Result<Self> {
        let mut candidates = enumerate_hevc_decoders(MFVideoFormat_HEVC);
        if candidates.is_empty() {
            candidates = enumerate_hevc_decoders(MFVideoFormat_HEVC_ES);
        }
        anyhow::ensure!(
            !candidates.is_empty(),
            "系统未安装 HEVC 视频扩展解码 MFT"
        );
        let mut last_err = anyhow!("未找到支持同步 D3D11 DXVA 的 HEVC 解码 MFT");
        for act in candidates {
            let name = activate_friendly_name(&act);
            let transform: IMFTransform = match act.ActivateObject() {
                Ok(t) => t,
                Err(e) => {
                    last_err = anyhow!("激活 HEVC 解码 MFT({name}): {e}");
                    continue;
                }
            };
            if let Ok(attrs) = transform.GetAttributes() {
                if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    let _ = act.ShutdownObject();
                    continue;
                }
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let dxva = match try_enable_dxva(&transform) {
                Ok(Some((ctx, adapter_name))) => {
                    if !quiet {
                        eprintln!(
                            "[winmedia] MftDecoder(hevc) 已启用 D3D11 DXVA 硬件解码 ({name} @ {adapter_name}, {width}x{height}@{fps})"
                        );
                    }
                    ctx
                }
                Ok(None) => {
                    last_err = anyhow!("HEVC MFT({name}) 不支持 D3D11 DXVA 硬解");
                    let _ = act.ShutdownObject();
                    continue;
                }
                Err(e) => {
                    last_err = anyhow!("HEVC MFT({name}) DXVA 初始化失败: {e:#}");
                    let _ = act.ShutdownObject();
                    continue;
                }
            };
            if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
                let _ = codec_api
                    .SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32))
                    .or_else(|_| {
                        codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true))
                    });
            }
            let mut input_ok = false;
            for (sub, prof) in [
                (&MFVideoFormat_HEVC, true),
                (&MFVideoFormat_HEVC, false),
                (&MFVideoFormat_HEVC_ES, false),
            ] {
                if let Ok(t) = hevc_input_type(sub, width, height, fps, prof) {
                    if transform.SetInputType(0, &t, 0).is_ok() {
                        input_ok = true;
                        break;
                    }
                }
            }
            if !input_ok {
                last_err = anyhow!("HEVC MFT({name}) 拒绝设置 HEVC 输入类型");
                let _ = transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                let _ = act.ShutdownObject();
                continue;
            }
            match Self::finish_open(
                transform,
                Some(act.clone()),
                Some(dxva),
                VideoCodec::Hevc,
                width,
                height,
                fps,
            ) {
                Ok(dec) => return Ok(dec),
                Err(e) => {
                    last_err = e;
                    let _ = act.ShutdownObject();
                }
            }
        }
        Err(last_err)
    }

    unsafe fn finish_open(
        transform: IMFTransform,
        activate: Option<IMFActivate>,
        dxva: Option<DxvaContext>,
        codec: VideoCodec,
        width: u16,
        height: u16,
        fps: u32,
    ) -> Result<Self> {
        let mut output_set = false;
        if dxva.is_some() {
            if let Some(offered) = find_nv12_output_type(&transform) {
                let _ = offered.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
                let _ = offered
                    .SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
                let _ =
                    offered.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
                let _ =
                    offered.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
                if transform.SetOutputType(0, &offered, 0).is_ok() {
                    output_set = true;
                } else if let Some(plain) = find_nv12_output_type(&transform) {
                    output_set = transform.SetOutputType(0, &plain, 0).is_ok();
                }
            }
        }
        if !output_set {
            let output = output_type(width, height, fps)?;
            transform
                .SetOutputType(0, &output, 0)
                .map_err(|e| anyhow!("设置 NV12 输出类型: {e}"))?;
        }
        // Re-assert low-latency mode after media type negotiation so DXVA decoders flush immediately.
        if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
            let _ = codec_api
                .SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32))
                .or_else(|_| codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true)));
        }
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            .map_err(|e| anyhow!("开始解码流: {e}"))?;
        transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
            .map_err(|e| anyhow!("开始解码: {e}"))?;

        let frame_bytes = usize::from(width) * usize::from(height) * 3 / 2;
        Ok(Self {
            transform,
            activate,
            dxva,
            codec,
            width,
            height,
            coded_width: width,
            coded_height: height,
            fps,
            pending_meta: VecDeque::with_capacity(8),
            output: OutputBuffers::new(frame_bytes),
            _thread: Default::default(),
        })
    }

    fn input_sample(&self, au: &EncodedAu) -> Result<IMFSample> {
        unsafe {
            let sample = MFCreateSample().map_err(|e| anyhow!("创建输入 sample: {e}"))?;
            let buffer = MFCreateMemoryBuffer(
                u32::try_from(au.data.len()).context("H.264 AU 超过 MF 缓冲区限制")?,
            )
            .map_err(|e| anyhow!("创建 H.264 输入 buffer: {e}"))?;
            let mut ptr = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| anyhow!("锁定 H.264 输入 buffer: {e}"))?;
            std::ptr::copy_nonoverlapping(au.data.as_ptr(), ptr, au.data.len());
            buffer
                .Unlock()
                .map_err(|e| anyhow!("解锁 H.264 输入 buffer: {e}"))?;
            buffer
                .SetCurrentLength(u32::try_from(au.data.len()).context("H.264 AU 长度溢出")?)
                .map_err(|e| anyhow!("设置 H.264 输入长度: {e}"))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| anyhow!("附加 H.264 输入 buffer: {e}"))?;
            // The viewer uses frame_id as the decoder PTS domain.  It is
            // monotonic and avoids coupling Windows MF timestamps to the
            // session clock's microsecond domain.
            sample
                .SetSampleTime(
                    i64::try_from(au.meta.frame_id).context("frame_id 超出 MF PTS 范围")?,
                )
                .map_err(|e| anyhow!("设置 H.264 输入时间戳: {e}"))?;
            sample
                .SetSampleDuration(10_000_000i64 / i64::from(self.fps))
                .map_err(|e| anyhow!("设置 H.264 输入时长: {e}"))?;
            if au.meta.idr {
                let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, 1);
            }
            Ok(sample)
        }
    }

    unsafe fn release_output(out: &mut MFT_OUTPUT_DATA_BUFFER) -> Option<IMFSample> {
        // Both fields are ManuallyDrop in windows-rs.  They must be taken on
        // every ProcessOutput path, including NEED_MORE_INPUT.
        let _events = ManuallyDrop::take(&mut out.pEvents);
        ManuallyDrop::take(&mut out.pSample)
    }

    fn output_sample(&self, info: MFT_OUTPUT_STREAM_INFO) -> Result<MFT_OUTPUT_DATA_BUFFER> {
        unsafe {
            let provides = (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
            let sample = if provides {
                None
            } else {
                let size = info
                    .cbSize
                    .max(u32::from(self.width) * u32::from(self.height) * 3 / 2);
                let sample = MFCreateSample().map_err(|e| anyhow!("创建 NV12 输出 sample: {e}"))?;
                let buffer = MFCreateMemoryBuffer(size)
                    .map_err(|e| anyhow!("创建 NV12 输出 buffer: {e}"))?;
                sample
                    .AddBuffer(&buffer)
                    .map_err(|e| anyhow!("附加 NV12 输出 buffer: {e}"))?;
                Some(sample)
            };
            Ok(MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            })
        }
    }

    fn copy_dxgi_nv12_into(
        dxva: &mut DxvaContext,
        dxgi_buf: &IMFDXGIBuffer,
        width: u16,
        height: u16,
        dst: &mut [u8],
    ) -> Result<()> {
        unsafe {
            let mut raw_tex: *mut std::ffi::c_void = std::ptr::null_mut();
            dxgi_buf
                .GetResource(&ID3D11Texture2D::IID, &mut raw_tex)
                .map_err(|e| anyhow!("读取 DXVA 输出纹理: {e}"))?;
            anyhow::ensure!(!raw_tex.is_null(), "DXVA 输出纹理指针为空");
            let tex = ID3D11Texture2D::from_raw(raw_tex);
            let subresource = dxgi_buf
                .GetSubresourceIndex()
                .map_err(|e| anyhow!("读取 DXVA 子资源索引: {e}"))?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            anyhow::ensure!(
                desc.Format == DXGI_FORMAT_NV12,
                "DXVA 解码输出纹理格式不是 NV12: {:?}",
                desc.Format
            );
            anyhow::ensure!(
                desc.Width >= u32::from(width) && desc.Height >= u32::from(height),
                "DXVA 纹理尺寸 {}x{} 小于会话 {}x{}",
                desc.Width,
                desc.Height,
                width,
                height
            );
            let recreate = dxva
                .staging
                .as_ref()
                .is_none_or(|(sw, sh, _)| *sw != desc.Width || *sh != desc.Height);
            if recreate {
                let st_desc = D3D11_TEXTURE2D_DESC {
                    Width: desc.Width,
                    Height: desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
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
                dxva.device
                    .CreateTexture2D(&st_desc, None, Some(&mut st_opt))
                    .map_err(|e| anyhow!("创建 DXVA NV12 staging 纹理: {e}"))?;
                let st = st_opt.ok_or_else(|| anyhow!("DXVA NV12 staging 纹理为空"))?;
                dxva.staging = Some((desc.Width, desc.Height, st));
            }
            let (_, _, ref staging) = dxva.staging.as_ref().unwrap();
            dxva.ctx
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &tex, subresource, None);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            dxva.ctx
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
                .map_err(|e| anyhow!("Map DXVA NV12 staging: {e}"))?;
            let copy_res = pack_visible_nv12_into(
                map.pData as *const u8,
                map.RowPitch as usize,
                u16::try_from(desc.Height).context("DXVA 纹理高度溢出")?,
                width,
                height,
                dst,
            );
            dxva.ctx.Unmap(staging, 0);
            copy_res
        }
    }

    fn copy_nv12(&mut self, sample: &IMFSample) -> Result<Arc<Vec<u8>>> {
        let width = self.width;
        let height = self.height;
        let coded_width = self.coded_width;
        let coded_height = self.coded_height;
        if let Some(dxva) = self.dxva.as_mut() {
            if let Ok(buf0) = unsafe { sample.GetBufferByIndex(0) } {
                if let Ok(dxgi_buf) = buf0.cast::<IMFDXGIBuffer>() {
                    return self.output.write(|dst| {
                        Self::copy_dxgi_nv12_into(dxva, &dxgi_buf, width, height, dst)
                    });
                }
            }
        }
        let expected = usize::from(width) * usize::from(height) * 3 / 2;
        let buffer = unsafe {
            sample
                .ConvertToContiguousBuffer()
                .map_err(|e| anyhow!("NV12 输出转连续 buffer: {e}"))?
        };

        // Video MFTs commonly expose IMF2DBuffer with a padded pitch.  Copy
        // rows explicitly so the media crate's stride==width invariant stays
        // true for all common D3D/MF allocation alignments.
        if let Ok(buffer_2d) = buffer.cast::<IMF2DBuffer>() {
            return self.output.write(|dst| unsafe {
                let mut scanline = std::ptr::null_mut();
                let mut pitch = 0i32;
                buffer_2d
                    .Lock2D(&mut scanline, &mut pitch)
                    .map_err(|e| anyhow!("锁定 NV12 2D buffer: {e}"))?;
                let copy_result = (|| -> Result<()> {
                    anyhow::ensure!(pitch > 0, "不支持负 NV12 pitch={pitch}");
                    let pitch = usize::try_from(pitch).context("NV12 pitch 溢出")?;
                    pack_visible_nv12_into(scanline, pitch, coded_height, width, height, dst)
                })();
                let _ = buffer_2d.Unlock2D();
                copy_result
            });
        }

        self.output.write(|dst| unsafe {
            let mut ptr = std::ptr::null_mut();
            let mut max = 0u32;
            let mut current = 0u32;
            buffer
                .Lock(&mut ptr, Some(&mut max), Some(&mut current))
                .map_err(|e| anyhow!("锁定 NV12 buffer: {e}"))?;
            let copy_result = (|| -> Result<()> {
                let stride = usize::from(coded_width);
                let coded_bytes = stride * usize::from(coded_height) * 3 / 2;
                anyhow::ensure!(
                    current as usize >= coded_bytes.max(expected),
                    "NV12 输出长度不足：{current} < {}",
                    coded_bytes.max(expected)
                );
                pack_visible_nv12_into(ptr, stride, coded_height, width, height, dst)
            })();
            let _ = buffer.Unlock();
            copy_result
        })
    }

    fn take_meta(&mut self, pts: i64) -> Result<FrameMeta> {
        anyhow::ensure!(pts >= 0, "解码输出 PTS 非法：{pts}");
        let frame_id = u64::try_from(pts).context("解码输出 PTS 溢出")?;
        let index = self
            .pending_meta
            .iter()
            .position(|meta| meta.frame_id == frame_id)
            .with_context(|| format!("解码输出 PTS={pts} 没有对应输入帧"))?;
        let meta = self.pending_meta[index];
        self.pending_meta.drain(..=index);
        Ok(meta)
    }
}

impl VideoDecoder for MftDecoder {
    fn push(&mut self, au: &EncodedAu) -> Result<()> {
        anyhow::ensure!(
            self.pending_meta.len() < 240,
            "Windows MFT 解码器积压超过 240 帧"
        );
        let sample = self.input_sample(au)?;
        unsafe {
            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|e| anyhow!("H.264 解码送包: {e}"))?;
        }
        self.pending_meta.push_back(au.meta);
        Ok(())
    }

    fn take_frame(&mut self) -> Result<Option<(GpuFrame, FrameMeta)>> {
        // The Microsoft H.264 decoder returns MF_E_TRANSFORM_STREAM_CHANGE on
        // the first picture, and again after a later IDR (for example an
        // encoder bitrate restart). That is a request to set the output type,
        // not a broken bitstream. Failing it closes the viewer.
        for _ in 0..3 {
            unsafe {
                let info = self
                    .transform
                    .GetOutputStreamInfo(0)
                    .map_err(|e| anyhow!("查询解码输出: {e}"))?;
                let mut out = self.output_sample(info)?;
                let mut status = 0u32;
                let result =
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut out), &mut status);
                let sample = Self::release_output(&mut out);
                match result {
                    Ok(()) => {
                        let sample = sample
                            .ok_or_else(|| anyhow!("ProcessOutput 成功但没有 NV12 输出 sample"))?;
                        let pts = sample
                            .GetSampleTime()
                            .map_err(|e| anyhow!("读取 NV12 输出时间戳: {e}"))?;
                        let mut meta = self.take_meta(pts)?;
                        meta.idr = sample
                            .GetUINT32(&MFSampleExtension_CleanPoint)
                            .map(|v| v != 0)
                            .unwrap_or(meta.idr);
                        let data = self.copy_nv12(&sample)?;
                        return Ok(Some((
                            GpuFrame::CpuNv12(CpuNv12 {
                                data,
                                width: self.width,
                                height: self.height,
                            }),
                            meta,
                        )));
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        self.renegotiate_output()
                            .context("H.264 解码器要求重新协商输出")?;
                    }
                    Err(e) => return Err(anyhow!("H.264 解码取帧: {e}")),
                }
            }
        }
        Err(anyhow!("H.264 解码器连续要求重新协商输出格式"))
    }
}

impl MftDecoder {
    fn renegotiate_output(&mut self) -> Result<()> {
        unsafe {
            let offered = find_nv12_output_type(&self.transform)
                .ok_or_else(|| anyhow!("读取解码器新 NV12 输出格式失败"))?;
            self.note_coded_size(&offered)?;
            let _ = offered.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = offered.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            let _ = offered.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = offered.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            if self.transform.SetOutputType(0, &offered, 0).is_ok() {
                return Ok(());
            }
            let plain = find_nv12_output_type(&self.transform)
                .ok_or_else(|| anyhow!("再次读取解码器 NV12 输出格式失败"))?;
            self.note_coded_size(&plain)?;
            self.transform
                .SetOutputType(0, &plain, 0)
                .map_err(|e| anyhow!("重新协商 NV12 输出: {e}"))?;
            Ok(())
        }
    }

    unsafe fn note_coded_size(&mut self, media: &IMFMediaType) -> Result<()> {
        let subtype = media
            .GetGUID(&MF_MT_SUBTYPE)
            .map_err(|e| anyhow!("读取解码器输出子类型: {e}"))?;
        anyhow::ensure!(subtype == MFVideoFormat_NV12, "解码器输出不再是 NV12");
        if let Ok(size) = media.GetUINT64(&MF_MT_FRAME_SIZE) {
            let width = u16::try_from(size >> 32).unwrap_or(0);
            let height = u16::try_from(size & 0xffff_ffff).unwrap_or(0);
            anyhow::ensure!(
                coded_size_valid(self.codec, self.width, width)
                    && coded_size_valid(self.codec, self.height, height),
                "解码输出尺寸变为 {width}x{height}，会话尺寸是 {}x{}",
                self.width,
                self.height
            );
            self.coded_width = width;
            self.coded_height = height;
        }
        Ok(())
    }
}

/// Copy the visible NV12 picture out of a macroblock/CTU-padded plane directly into a pooled buffer.
unsafe fn pack_visible_nv12_into(
    src: *const u8,
    stride: usize,
    coded_height: u16,
    width: u16,
    height: u16,
    dst: &mut [u8],
) -> Result<()> {
    let row_w = usize::from(width);
    let h = usize::from(height);
    let y_bytes = row_w * h;
    let uv_rows = h / 2;
    let uv_bytes = row_w * uv_rows;
    let expected = y_bytes + uv_bytes;
    anyhow::ensure!(stride >= row_w, "NV12 stride 小于宽度");
    anyhow::ensure!(dst.len() == expected, "NV12 目标缓冲长度不符");
    let dst_ptr = dst.as_mut_ptr();
    if stride == row_w {
        if usize::from(coded_height) == h {
            std::ptr::copy_nonoverlapping(src, dst_ptr, expected);
        } else {
            std::ptr::copy_nonoverlapping(src, dst_ptr, y_bytes);
            let uv_src = src.add(usize::from(coded_height) * stride);
            std::ptr::copy_nonoverlapping(uv_src, dst_ptr.add(y_bytes), uv_bytes);
        }
        return Ok(());
    }
    for row in 0..h {
        std::ptr::copy_nonoverlapping(src.add(row * stride), dst_ptr.add(row * row_w), row_w);
    }
    let uv_src = src.add(usize::from(coded_height) * stride);
    let uv_dst = dst_ptr.add(y_bytes);
    for row in 0..uv_rows {
        std::ptr::copy_nonoverlapping(uv_src.add(row * stride), uv_dst.add(row * row_w), row_w);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::macroblock_padded;

    #[test]
    fn a_1080p_picture_may_be_coded_as_1088() {
        assert!(macroblock_padded(1920, 1920));
        assert!(macroblock_padded(1080, 1088));
        assert!(!macroblock_padded(1080, 1096));
        assert!(!macroblock_padded(1080, 1072));
    }
}

impl Drop for MftDecoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if self.dxva.is_some() {
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                self.dxva = None;
            }
            if let Some(act) = self.activate.take() {
                let _ = act.ShutdownObject();
            }
            let _ = MFShutdown();
        }
    }
}

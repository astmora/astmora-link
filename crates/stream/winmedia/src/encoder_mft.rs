//! Windows Media Foundation H.264 编码器：
//! - 优先枚举真实硬件 GPU MFT（`MFTEnumEx` + `MFT_ENUM_FLAG_HARDWARE`），绑定 `IMFDXGIDeviceManager`
//!   消费 `GpuFrame::D3d11` 零拷贝 NV12 表面，开启 Low-Delay VBR / High Profile / 0 B 帧；
//! - 若无硬件 MFT 可用，显式回退至系统软编 `CMSH264EncoderMFT` 并记录选择结果。

use crate::capture_wgc::D3d11Nv12Sample;
use crate::VideoCodec;
use anyhow::{anyhow, Context, Result};
use media::{BitrateUpdate, EncodedAu, FrameMeta, GpuFrame, VideoEncoder};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{
    IUnknown, IUnknown_Vtbl, Interface, Result as WinResult, GUID, HRESULT, PWSTR,
};
use windows::Win32::Foundation::{
    CloseHandle, E_NOTIMPL, E_POINTER, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VARIANT;

const MAX_BITRATE_BPS: u32 = 200_000_000;
const RATE_CONTROL_LOW_DELAY_VBR: u32 = 4;
const RATE_CONTROL_CBR: u32 = 0;
const IID_AGILE_OBJECT: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002_u32 as i32);

struct EventHandle(HANDLE);
unsafe impl Send for EventHandle {}
unsafe impl Sync for EventHandle {}
impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_invalid() {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct AsyncEventState {
    ready: EventHandle,
    results: Mutex<VecDeque<*mut c_void>>,
}
unsafe impl Send for AsyncEventState {}
unsafe impl Sync for AsyncEventState {}

impl Drop for AsyncEventState {
    fn drop(&mut self) {
        let q = self.results.get_mut().unwrap_or_else(|e| e.into_inner());
        while let Some(raw) = q.pop_front() {
            unsafe { drop(IMFAsyncResult::from_raw(raw)) };
        }
    }
}

impl AsyncEventState {
    unsafe fn new() -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            ready: EventHandle(CreateEventW(None, true, false, None)?),
            results: Mutex::new(VecDeque::with_capacity(4)),
        }))
    }

    fn take(&self) -> Result<Option<IMFAsyncResult>> {
        let mut q = self.results.lock().unwrap_or_else(|e| e.into_inner());
        let item = q
            .pop_front()
            .map(|raw| unsafe { IMFAsyncResult::from_raw(raw) });
        if q.is_empty() {
            unsafe { ResetEvent(self.ready.0)? };
        }
        Ok(item)
    }

    fn wait_and_take(&self, timeout_ms: u32) -> Result<Option<IMFAsyncResult>> {
        if let Some(ev) = self.take()? {
            return Ok(Some(ev));
        }
        let r = unsafe { WaitForSingleObject(self.ready.0, timeout_ms) };
        match r {
            WAIT_OBJECT_0 => self.take(),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(anyhow!("WaitForSingleObject(MFT) 失败")),
        }
    }
}

#[repr(C)]
struct MftAsyncCallback {
    vtbl: *const IMFAsyncCallback_Vtbl,
    refs: AtomicU32,
    state: Arc<AsyncEventState>,
}

unsafe extern "system" fn cb_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() {
        return E_POINTER;
    }
    *ppv = std::ptr::null_mut();
    if iid.is_null() {
        return E_NOINTERFACE;
    }
    let want = *iid;
    if want == IUnknown::IID || want == IMFAsyncCallback::IID || want == IID_AGILE_OBJECT {
        cb_add_ref(this);
        *ppv = this;
        return HRESULT(0);
    }
    E_NOINTERFACE
}

unsafe extern "system" fn cb_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const MftAsyncCallback);
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn cb_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const MftAsyncCallback);
    let prev = obj.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this as *mut MftAsyncCallback));
    }
    prev - 1
}

unsafe extern "system" fn cb_get_parameters(
    _this: *mut c_void,
    _flags: *mut u32,
    _queue: *mut u32,
) -> HRESULT {
    E_NOTIMPL
}

unsafe extern "system" fn cb_invoke(this: *mut c_void, async_result: *mut c_void) -> HRESULT {
    if async_result.is_null() {
        return E_POINTER;
    }
    let obj = &*(this as *const MftAsyncCallback);
    let borrowed = ManuallyDrop::new(IMFAsyncResult::from_raw(async_result));
    let owned_raw = (*borrowed).clone().into_raw();
    {
        let mut q = obj.state.results.lock().unwrap_or_else(|e| e.into_inner());
        if q.len() >= 64 {
            drop(IMFAsyncResult::from_raw(owned_raw));
            return MF_E_UNEXPECTED;
        }
        q.push_back(owned_raw);
        if let Err(e) = SetEvent(obj.state.ready.0) {
            return e.code();
        }
    }
    HRESULT(0)
}

static CB_VTBL: IMFAsyncCallback_Vtbl = IMFAsyncCallback_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: cb_query_interface,
        AddRef: cb_add_ref,
        Release: cb_release,
    },
    GetParameters: cb_get_parameters,
    Invoke: cb_invoke,
};

struct AsyncMftDriver {
    events: IMFMediaEventGenerator,
    state: Arc<AsyncEventState>,
    callback: IMFAsyncCallback,
    credits: u32,
}

pub struct MftEncoder {
    transform: IMFTransform,
    codec: ICodecAPI,
    activate: Option<IMFActivate>,
    async_driver: Option<AsyncMftDriver>,
    input_id: u32,
    output_id: u32,
    provides_output_samples: bool,
    output_alignment: u32,
    output_buf_size: u32,
    backend_name: String,
    video_codec: VideoCodec,
    is_hw: bool,
    d3d11_hardware: bool,
    cpu_input_sample: Option<IMFSample>,
    cpu_input_buf: Option<IMFMediaBuffer>,
    cpu_input_bytes: usize,
    output_sample: Option<IMFSample>,
    output_buf: Option<IMFMediaBuffer>,
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u32,
    frame_index: u64,
    last_pts: Option<i64>,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

unsafe impl Send for MftEncoder {}

fn output_subtype(codec: VideoCodec) -> GUID {
    match codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
    }
}

fn configure_output_type(
    t: &IMFMediaType,
    subtype: &GUID,
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u32,
    profile: Option<u32>,
) -> WinResult<()> {
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(w) << 32) | u64::from(h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        if let Some(p) = profile {
            t.SetUINT32(&MF_MT_MPEG2_PROFILE, p)?;
        }
        Ok(())
    }
}

fn configure_input_type(t: &IMFMediaType, w: u32, h: u32, fps: u32) -> WinResult<()> {
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, (u64::from(w) << 32) | u64::from(h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(())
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
            .unwrap_or_else(|_| "Hardware H.264 MFT".into());
        CoTaskMemFree(Some(pw.0.cast()));
        return s;
    }
    "Hardware H.264 MFT".into()
}

unsafe fn enumerate_hw_encoders(subtype: GUID) -> Vec<IMFActivate> {
    let in_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    if MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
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

/// 探测当前 Windows 机器是否存在硬件 HEVC 编码 MFT（结果按进程缓存，独立子线程隔离 COM 模型）。
pub fn has_hw_hevc_encoder() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| {
        std::thread::Builder::new()
            .name("hevc-enc-probe".into())
            .spawn(|| {
                crate::com_init();
                let found = unsafe {
                    if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
                        false
                    } else {
                        let f = !enumerate_hw_encoders(MFVideoFormat_HEVC).is_empty();
                        let _ = MFShutdown();
                        f
                    }
                };
                unsafe {
                    windows::Win32::System::Com::CoUninitialize();
                }
                found
            })
            .ok()
            .and_then(|h| h.join().ok())
            .unwrap_or(false)
    })
}

#[derive(Debug, PartialEq, Eq)]
enum OutputPoll<T> {
    Sample(T),
    StreamChanged,
    NeedMoreInput,
}

fn stream_provides_samples(flags: u32) -> bool {
    (flags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0
}

fn alignment_mask(cb_alignment: u32) -> u32 {
    if cb_alignment > 1 && cb_alignment.is_power_of_two() {
        cb_alignment - 1
    } else {
        0
    }
}

/// Async HaveOutput grants at most one ProcessOutput call per event;
/// StreamChanged consumes that event credit too and waits for the next HaveOutput.
fn handle_async_have_output<T, E>(
    poll_once: impl FnOnce() -> std::result::Result<OutputPoll<T>, E>,
) -> std::result::Result<Option<T>, E> {
    match poll_once()? {
        OutputPoll::Sample(v) => Ok(Some(v)),
        OutputPoll::StreamChanged | OutputPoll::NeedMoreInput => Ok(None),
    }
}

unsafe fn set_codec_params(
    codec: &ICodecAPI,
    video_codec: VideoCodec,
    fps: u32,
    bitrate: u32,
    is_hw: bool,
) {
    let _ = codec
        .SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32))
        .or_else(|_| codec.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true)));
    let _ = codec.SetValue(&CODECAPI_AVEncCommonLowLatency, &VARIANT::from(true));
    let _ = codec.SetValue(&CODECAPI_AVEncCommonRealTime, &VARIANT::from(true));
    let _ = codec.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
    if codec
        .SetValue(
            &CODECAPI_AVEncCommonRateControlMode,
            &VARIANT::from(RATE_CONTROL_LOW_DELAY_VBR),
        )
        .is_err()
    {
        let _ = codec.SetValue(
            &CODECAPI_AVEncCommonRateControlMode,
            &VARIANT::from(RATE_CONTROL_CBR),
        );
    }
    let _ = codec.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate));
    let max_br = bitrate.saturating_add(bitrate / 4).min(250_000_000);
    let _ = codec.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_br));
    // Tight low-latency VBV buffer (~125ms) so hardware MFTs (especially Intel QSV) do not
    // accumulate multi-frame lookahead latency or rate-control overshoot bursts.
    let vbv_bytes = (bitrate / 8).clamp(65_536, 4_000_000);
    let _ = codec.SetValue(&CODECAPI_AVEncCommonBufferSize, &VARIANT::from(vbv_bytes));
    // Maximum-speed low-latency preset (0 -> Intel QSV TU7 fastest hardware target usage;
    // qvs>=34 drops into TU4 balanced which costs 8-14ms/frame on Intel Arc 140T).
    let qvs = 0u32;
    let _ = codec.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &VARIANT::from(qvs));
    if video_codec == VideoCodec::H264 {
        let _ = codec.SetValue(&CODECAPI_AVEncH264CABACEnable, &VARIANT::from(is_hw));
    }
    if !is_hw {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(2, 8) as u32;
        let _ = codec.SetValue(&CODECAPI_AVEncNumWorkerThreads, &VARIANT::from(threads));
    }
    // 2-second GOP gives browser MSE/WebCodecs frequent zero-cost keyframe sync points
    // and rapid loss recovery without hurting desktop bandwidth.
    let gop = fps.saturating_mul(2).max(30);
    let _ = codec.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(gop));
}

unsafe fn try_open_transform(
    transform: IMFTransform,
    activate: Option<IMFActivate>,
    name: &str,
    video_codec: VideoCodec,
    w: u32,
    h: u32,
    fps: u32,
    bitrate: u32,
    dxgi_manager: Option<&IMFDXGIDeviceManager>,
    is_hw: bool,
) -> Result<MftEncoder> {
    let attrs = transform.GetAttributes().context("GetAttributes")?;
    let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
    if is_async {
        attrs
            .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
            .context("MF_TRANSFORM_ASYNC_UNLOCK")?;
    }
    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

    let mut d3d11_hardware = false;
    if let Some(mgr) = dxgi_manager {
        if attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) != 0 {
            if transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)
                .is_ok()
            {
                d3d11_hardware = true;
            }
        }
    }

    let (mut input_ids, mut output_ids) = ([0u32], [0u32]);
    if let Err(e) = transform.GetStreamIDs(&mut input_ids, &mut output_ids) {
        if e.code() != E_NOTIMPL {
            return Err(anyhow!("GetStreamIDs: {e}"));
        }
    }
    let (input_id, output_id) = (input_ids[0], output_ids[0]);

    let codec: ICodecAPI = transform.cast().context("cast ICodecAPI")?;
    set_codec_params(&codec, video_codec, fps, bitrate, is_hw);

    let subtype = output_subtype(video_codec);
    let mut chosen_profile: Option<u32> = None;
    let mut output_set = false;
    let profiles: Vec<Option<u32>> = match video_codec {
        VideoCodec::H264 => {
            if is_hw {
                vec![Some(100), Some(77), Some(66)]
            } else {
                vec![Some(77), Some(66), Some(100)]
            }
        }
        VideoCodec::Hevc => vec![Some(eAVEncH265VProfile_Main_420_8.0 as u32), None],
    };
    for profile in profiles {
        let mut idx = 0u32;
        while let Ok(avail) = transform.GetOutputAvailableType(output_id, idx) {
            idx += 1;
            if avail.GetGUID(&MF_MT_SUBTYPE).ok() != Some(subtype) {
                continue;
            }
            if configure_output_type(&avail, &subtype, w, h, fps, bitrate, profile).is_ok()
                && transform.SetOutputType(output_id, &avail, 0).is_ok()
            {
                chosen_profile = profile;
                output_set = true;
                break;
            }
        }
        if output_set {
            break;
        }
        let fresh = MFCreateMediaType()?;
        configure_output_type(&fresh, &subtype, w, h, fps, bitrate, profile)?;
        if transform.SetOutputType(output_id, &fresh, 0).is_ok() {
            chosen_profile = profile;
            output_set = true;
            break;
        }
    }
    anyhow::ensure!(
        output_set,
        "无法协商 {} 输出媒体类型",
        video_codec.as_str()
    );

    let mut input_set = false;
    let mut idx = 0u32;
    while let Ok(avail) = transform.GetInputAvailableType(input_id, idx) {
        idx += 1;
        if avail.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_NV12) {
            continue;
        }
        if configure_input_type(&avail, w, h, fps).is_ok()
            && transform.SetInputType(input_id, &avail, 0).is_ok()
        {
            input_set = true;
            break;
        }
    }
    if !input_set {
        let fresh = MFCreateMediaType()?;
        configure_input_type(&fresh, w, h, fps)?;
        transform
            .SetInputType(input_id, &fresh, 0)
            .context("SetInputType")?;
    }

    // Re-assert critical interactive knobs after media type negotiation (vendor MFT guard).
    set_codec_params(&codec, video_codec, fps, bitrate, is_hw);

    let out_info = transform
        .GetOutputStreamInfo(output_id)
        .context("GetOutputStreamInfo")?;
    let provides_output_samples = stream_provides_samples(out_info.dwFlags);
    let output_alignment = alignment_mask(out_info.cbAlignment);
    let output_buf_size = out_info.cbSize.max(1 << 20);

    transform
        .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
        .context("BEGIN_STREAMING")?;
    transform
        .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        .context("START_OF_STREAM")?;

    let async_driver = if is_async {
        let events: IMFMediaEventGenerator =
            transform.cast().context("cast IMFMediaEventGenerator")?;
        let state = AsyncEventState::new()?;
        let raw_cb = Box::into_raw(Box::new(MftAsyncCallback {
            vtbl: &CB_VTBL,
            refs: AtomicU32::new(1),
            state: Arc::clone(&state),
        }));
        let callback: IMFAsyncCallback = Interface::from_raw(raw_cb as *mut c_void);
        events
            .BeginGetEvent(&callback, None::<&IUnknown>)
            .context("BeginGetEvent")?;
        Some(AsyncMftDriver {
            events,
            state,
            callback,
            credits: 0,
        })
    } else {
        None
    };

    let prof_label = match (video_codec, chosen_profile) {
        (VideoCodec::Hevc, _) => "Main",
        (VideoCodec::H264, Some(100)) => "High",
        (VideoCodec::H264, Some(77)) => "Main",
        _ => "Baseline",
    };
    eprintln!(
        "[encode] MFT 就绪: {name} | {} | codec={} | async={is_async} | d3d11={d3d11_hardware} | profile={prof_label} | qvs=0 | gop={} | {w}x{h}@{fps} | {} Mbps",
        if is_hw { "HW" } else { "SW" },
        video_codec.as_str(),
        fps.saturating_mul(2).max(30),
        bitrate / 1_000_000,
    );

    Ok(MftEncoder {
        transform,
        codec,
        activate,
        async_driver,
        input_id,
        output_id,
        provides_output_samples,
        output_alignment,
        output_buf_size,
        backend_name: name.to_string(),
        video_codec,
        is_hw,
        d3d11_hardware,
        cpu_input_sample: None,
        cpu_input_buf: None,
        cpu_input_bytes: 0,
        output_sample: None,
        output_buf: None,
        w,
        h,
        fps,
        bitrate,
        frame_index: 0,
        last_pts: None,
        _thread: Default::default(),
    })
}

impl MftEncoder {
    /// # Safety
    /// 调用线程需已初始化 COM（MTA）；对象绑定创建线程使用。
    pub unsafe fn new(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self> {
        Self::new_with_d3d_and_codec(w, h, fps, bitrate, None, VideoCodec::H264)
    }

    /// 优先创建支持 D3D11 零拷贝的硬件 H.264 MFT；全部不可用时回退 `CMSH264EncoderMFT`。
    /// # Safety
    /// 调用线程需已初始化 COM（MTA）；若提供 `dxgi_manager`，其 `ID3D11Device` 需启用多线程保护。
    pub unsafe fn new_with_d3d(
        w: u32,
        h: u32,
        fps: u32,
        bitrate: u32,
        dxgi_manager: Option<&IMFDXGIDeviceManager>,
    ) -> Result<Self> {
        Self::new_with_d3d_and_codec(w, h, fps, bitrate, dxgi_manager, VideoCodec::H264)
    }

    /// 创建指定编解码格式（`H264` 或 `Hevc`）的 MFT 编码器；HEVC 仅允许硬件 MFT，无软编回退。
    /// # Safety
    /// 调用线程需已初始化 COM（MTA）；若提供 `dxgi_manager`，其 `ID3D11Device` 需启用多线程保护。
    pub unsafe fn new_with_d3d_and_codec(
        w: u32,
        h: u32,
        fps: u32,
        bitrate: u32,
        dxgi_manager: Option<&IMFDXGIDeviceManager>,
        video_codec: VideoCodec,
    ) -> Result<Self> {
        if w % 2 != 0 || h % 2 != 0 || !(100_000..=MAX_BITRATE_BPS).contains(&bitrate) {
            anyhow::bail!("编码参数非法 {w}x{h}@{fps} bitrate={bitrate}");
        }
        MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| anyhow!("MFStartup: {e}"))?;

        let hw_list = enumerate_hw_encoders(output_subtype(video_codec));
        for act in hw_list {
            let name = activate_friendly_name(&act);
            match act.ActivateObject::<IMFTransform>() {
                Ok(transform) => {
                    match try_open_transform(
                        transform,
                        Some(act.clone()),
                        &name,
                        video_codec,
                        w,
                        h,
                        fps,
                        bitrate,
                        dxgi_manager,
                        true,
                    ) {
                        Ok(enc) => return Ok(enc),
                        Err(e) => {
                            eprintln!("[encode] 跳过硬件 MFT ({name}): {e:#}");
                            let _ = act.ShutdownObject();
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[encode] 激活硬件 MFT 失败 ({name}): {e}");
                }
            }
        }

        if video_codec == VideoCodec::Hevc {
            let _ = MFShutdown();
            anyhow::bail!("未找到可用硬件 HEVC 编码 MFT");
        }

        eprintln!("[encode] 未找到可用硬件 H.264 MFT，回退软件 CMSH264EncoderMFT");
        let transform: IMFTransform =
            CoCreateInstance(&CMSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| anyhow!("创建 CMSH264EncoderMFT: {e}"))?;
        try_open_transform(
            transform,
            None,
            "CMSH264EncoderMFT",
            VideoCodec::H264,
            w,
            h,
            fps,
            bitrate,
            None,
            false,
        )
    }

    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }

    pub fn is_hardware(&self) -> bool {
        self.is_hw
    }

    pub fn is_d3d11_hardware(&self) -> bool {
        self.d3d11_hardware
    }

    fn force_idr(&self) {
        unsafe {
            let _ = self
                .codec
                .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
        }
    }

    unsafe fn prepare_cpu_input_sample(&mut self, nv12: &[u8], pts: i64) -> Result<IMFSample> {
        let bytes = self.w as usize * self.h as usize * 3 / 2;
        if nv12.len() != bytes || self.last_pts.is_some_and(|l| pts <= l) {
            anyhow::bail!("送帧非法（长度/时间戳）");
        }
        if self.cpu_input_sample.is_none() || self.cpu_input_bytes != bytes {
            let sample = MFCreateSample().map_err(|e| anyhow!("{e}"))?;
            let buffer = MFCreateMemoryBuffer(bytes as u32).map_err(|e| anyhow!("{e}"))?;
            sample.AddBuffer(&buffer).map_err(|e| anyhow!("{e}"))?;
            self.cpu_input_sample = Some(sample);
            self.cpu_input_buf = Some(buffer);
            self.cpu_input_bytes = bytes;
        }
        let sample = self.cpu_input_sample.as_ref().unwrap().clone();
        let buffer = self.cpu_input_buf.as_ref().unwrap();
        let mut ptr = std::ptr::null_mut();
        buffer
            .Lock(&mut ptr, None, None)
            .map_err(|e| anyhow!("{e}"))?;
        std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, bytes);
        buffer.Unlock().map_err(|e| anyhow!("{e}"))?;
        buffer
            .SetCurrentLength(bytes as u32)
            .map_err(|e| anyhow!("{e}"))?;
        sample.SetSampleTime(pts).map_err(|e| anyhow!("{e}"))?;
        sample
            .SetSampleDuration(10_000_000i64 / self.fps.max(1) as i64)
            .map_err(|e| anyhow!("{e}"))?;
        self.last_pts = Some(pts);
        Ok(sample)
    }

    unsafe fn poll_output_single(&mut self) -> Result<OutputPoll<(Vec<u8>, bool)>> {
        let mut out = if self.provides_output_samples {
            MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }
        } else {
            if self.output_sample.is_none() {
                let s = MFCreateSample().map_err(|e| anyhow!("{e}"))?;
                let b = MFCreateAlignedMemoryBuffer(self.output_buf_size, self.output_alignment)
                    .map_err(|e| anyhow!("{e}"))?;
                s.AddBuffer(&b).map_err(|e| anyhow!("{e}"))?;
                self.output_sample = Some(s);
                self.output_buf = Some(b);
            }
            if let Some(buf) = &self.output_buf {
                let _ = buf.SetCurrentLength(0);
            }
            let s = self.output_sample.as_ref().unwrap().clone();
            let _ = s.DeleteAllItems();
            MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: ManuallyDrop::new(Some(s)),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }
        };

        let mut status = 0u32;
        let mut buffers = [std::mem::replace(
            &mut out,
            MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.output_id,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            },
        )];
        let r = self.transform.ProcessOutput(0, &mut buffers, &mut status);
        std::mem::swap(&mut buffers[0], &mut out);

        let sample_opt = ManuallyDrop::take(&mut out.pSample);
        let _events = ManuallyDrop::take(&mut out.pEvents);

        match r {
            Ok(()) => {
                let sample = sample_opt.ok_or_else(|| anyhow!("ProcessOutput 成功但无 sample"))?;
                let buf = sample
                    .ConvertToContiguousBuffer()
                    .map_err(|e| anyhow!("{e}"))?;
                let mut ptr = std::ptr::null_mut();
                let mut cur = 0u32;
                let mut max = 0u32;
                buf.Lock(&mut ptr, Some(&mut max), Some(&mut cur))
                    .map_err(|e| anyhow!("{e}"))?;
                let data = std::slice::from_raw_parts(ptr, cur as usize).to_vec();
                let _ = buf.Unlock();
                let key = sample
                    .GetUINT32(&MFSampleExtension_CleanPoint)
                    .map(|v| v != 0)
                    .unwrap_or(false)
                    || is_annexb_keyframe(self.video_codec, &data);
                Ok(OutputPoll::Sample((data, key)))
            }
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let expected = output_subtype(self.video_codec);
                let avail = self
                    .transform
                    .GetOutputAvailableType(self.output_id, 0)
                    .map_err(|err| anyhow!("GetOutputAvailableType(STREAM_CHANGE): {err}"))?;
                anyhow::ensure!(
                    avail.GetGUID(&MF_MT_SUBTYPE).ok() == Some(expected),
                    "STREAM_CHANGE 后非 {} 输出类型",
                    self.video_codec.as_str()
                );
                self.transform
                    .SetOutputType(self.output_id, &avail, 0)
                    .map_err(|err| anyhow!("SetOutputType(STREAM_CHANGE): {err}"))?;
                let info = self
                    .transform
                    .GetOutputStreamInfo(self.output_id)
                    .map_err(|err| anyhow!("GetOutputStreamInfo(STREAM_CHANGE): {err}"))?;
                self.provides_output_samples = stream_provides_samples(info.dwFlags);
                self.output_alignment = alignment_mask(info.cbAlignment);
                self.output_buf_size = info.cbSize.max(1 << 20);
                self.output_sample = None;
                self.output_buf = None;
                Ok(OutputPoll::StreamChanged)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(OutputPoll::NeedMoreInput),
            Err(e) => Err(anyhow!("ProcessOutput: {e}")),
        }
    }

    unsafe fn encode_sync(&mut self, sample: &IMFSample) -> Result<(Vec<u8>, bool)> {
        self.transform
            .ProcessInput(self.input_id, sample, 0)
            .map_err(|e| anyhow!("ProcessInput: {e}"))?;
        let mut au = Vec::new();
        let mut key = false;
        loop {
            match self.poll_output_single()? {
                OutputPoll::Sample((data, k)) => {
                    au.extend_from_slice(&data);
                    key |= k;
                }
                OutputPoll::StreamChanged => continue,
                OutputPoll::NeedMoreInput => break,
            }
        }
        if au.is_empty() {
            anyhow::bail!("违反 one-in/one-out：送帧后无输出");
        }
        Ok((au, key))
    }

    unsafe fn encode_async(&mut self, sample: &IMFSample) -> Result<(Vec<u8>, bool)> {
        let mut submitted = false;

        loop {
            // Submit once we have at least 1 METransformNeedInput credit.
            if !submitted {
                let credits = self.async_driver.as_ref().map_or(0, |d| d.credits);
                if credits > 0 {
                    self.transform
                        .ProcessInput(self.input_id, sample, 0)
                        .map_err(|e| anyhow!("ProcessInput(Async): {e}"))?;
                    if let Some(d) = self.async_driver.as_mut() {
                        d.credits -= 1;
                    }
                    submitted = true;
                }
            }

            let ev = {
                let drv = self.async_driver.as_mut().unwrap();
                let Some(async_res) = drv.state.wait_and_take(500)? else {
                    anyhow::bail!("硬件 MFT 编码等待事件超时 (submitted={submitted})");
                };
                let ev = drv
                    .events
                    .EndGetEvent(&async_res)
                    .map_err(|e| anyhow!("EndGetEvent: {e}"))?;
                drv.events
                    .BeginGetEvent(&drv.callback, None::<&IUnknown>)
                    .map_err(|e| anyhow!("BeginGetEvent: {e}"))?;
                ev
            };

            let status = ev
                .GetStatus()
                .map_err(|e| anyhow!("Event GetStatus: {e}"))?;
            status.ok().map_err(|e| anyhow!("MFT Async Error: {e}"))?;
            let kind = ev.GetType().map_err(|e| anyhow!("Event GetType: {e}"))?;

            if kind == METransformNeedInput.0 as u32 {
                if let Some(d) = self.async_driver.as_mut() {
                    d.credits = d.credits.saturating_add(1);
                }
            } else if kind == METransformHaveOutput.0 as u32 {
                if let Some(out) = handle_async_have_output(|| self.poll_output_single())? {
                    return Ok(out);
                }
            }
        }
    }
}

impl VideoEncoder for MftEncoder {
    fn encode(&mut self, frame: GpuFrame, meta: FrameMeta, force_idr: bool) -> Result<EncodedAu> {
        let pts = self.frame_index as i64 * 10_000_000 / self.fps.max(1) as i64;
        self.frame_index += 1;

        let sample = match frame {
            GpuFrame::D3d11(d3d) => {
                anyhow::ensure!(self.d3d11_hardware, "当前 MFT 不支持 D3D11 零拷贝表面");
                let inner = d3d
                    .handle
                    .downcast_ref::<D3d11Nv12Sample>()
                    .ok_or_else(|| anyhow!("无效 D3D11 帧句柄"))?;
                if self.last_pts.is_some_and(|l| pts <= l) {
                    anyhow::bail!("D3D11 帧时间戳非递增");
                }
                let s = inner.sample.clone();
                unsafe {
                    s.SetSampleTime(pts).map_err(|e| anyhow!("{e}"))?;
                    s.SetSampleDuration(10_000_000i64 / self.fps.max(1) as i64)
                        .map_err(|e| anyhow!("{e}"))?;
                }
                self.last_pts = Some(pts);
                s
            }
            GpuFrame::CpuNv12(nv) => unsafe { self.prepare_cpu_input_sample(&nv.data, pts)? },
            GpuFrame::Dmabuf(_) => anyhow::bail!("Windows MFT 编码器不支持 DMA-BUF"),
        };

        if force_idr {
            self.force_idr();
        }

        let (au, key) = unsafe {
            if self.async_driver.is_some() {
                self.encode_async(&sample)?
            } else {
                self.encode_sync(&sample)?
            }
        };

        let mut out_meta = meta;
        out_meta.idr = key;
        Ok(EncodedAu {
            data: au,
            meta: out_meta,
        })
    }

    fn set_bitrate(&mut self, bps: u32) -> Result<BitrateUpdate> {
        media::bitrate::apply_bitrate_request(&mut self.bitrate, bps, |requested| {
            unsafe {
                self.codec
                    .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(requested))?;
                let max_br = requested.saturating_add(requested / 4).min(250_000_000);
                let _ = self
                    .codec
                    .SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from(max_br));
            }
            Ok(())
        })
    }

    fn bitrate(&self) -> u32 {
        self.bitrate
    }
}

impl Drop for MftEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(act) = self.activate.take() {
                let _ = act.ShutdownObject();
            }
            let _ = MFShutdown();
        }
    }
}

fn is_annexb_keyframe(codec: VideoCodec, data: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 3 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let nal_hdr = data[i + 3];
            let is_irap = match codec {
                VideoCodec::H264 => (nal_hdr & 0x1f) == 5,
                // HEVC IRAP: IDR_W_RADL (19), IDR_N_LP (20), CRA_NUT (21)
                VideoCodec::Hevc => matches!((nal_hdr >> 1) & 0x3f, 19..=21),
            };
            if is_irap {
                return true;
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn annexb_keyframe_detects_h264_and_hevc_irap_nals() {
        // H.264 SPS (7) + PPS (8) + IDR (5)
        let h264_idr = [
            0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 1, 0x65, 0x88,
        ];
        assert!(is_annexb_keyframe(VideoCodec::H264, &h264_idr));
        // H.264 non-IDR slice (1)
        let h264_p = [0, 0, 0, 1, 0x41, 0x9a, 0x22];
        assert!(!is_annexb_keyframe(VideoCodec::H264, &h264_p));

        // HEVC VPS (32=0x40) + SPS (33=0x42) + PPS (34=0x44) + IDR_W_RADL (19=0x26)
        let hevc_idr = [
            0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x42, 0x01, 0, 0, 0, 1, 0x44, 0x01, 0, 0, 0, 1,
            0x26, 0x01,
        ];
        assert!(is_annexb_keyframe(VideoCodec::Hevc, &hevc_idr));
        // HEVC IDR_N_LP (20=0x28) and CRA_NUT (21=0x2a)
        assert!(is_annexb_keyframe(VideoCodec::Hevc, &[0, 0, 1, 0x28, 0x01]));
        assert!(is_annexb_keyframe(VideoCodec::Hevc, &[0, 0, 0, 1, 0x2a, 0x01]));
        // HEVC TRAIL_R (1=0x02)
        assert!(!is_annexb_keyframe(VideoCodec::Hevc, &[0, 0, 0, 1, 0x02, 0x01]));
    }

    #[test]
    fn have_output_event_calls_poll_once_even_on_stream_change_or_sample() {
        let have_output_credit = Cell::new(true);
        let calls = Cell::new(0);
        let mut poll = || -> Result<OutputPoll<u32>> {
            assert!(
                have_output_credit.replace(false),
                "ProcessOutput called twice without a new HaveOutput event"
            );
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Ok(OutputPoll::StreamChanged)
            } else {
                Ok(OutputPoll::Sample(77))
            }
        };

        assert_eq!(handle_async_have_output(&mut poll).unwrap(), None);
        assert_eq!(calls.get(), 1);
        have_output_credit.set(true);
        assert_eq!(handle_async_have_output(&mut poll).unwrap(), Some(77));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn alignment_mask_uses_power_of_two_minus_one() {
        assert_eq!(alignment_mask(0), 0);
        assert_eq!(alignment_mask(1), 0);
        assert_eq!(alignment_mask(16), 15);
        assert_eq!(alignment_mask(3), 0);
    }
}

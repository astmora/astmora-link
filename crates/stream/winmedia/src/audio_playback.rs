//! Windows 原生 GPU Viewer 的 WASAPI 共享模式音频播放（48 kHz 立体声 s16le）。
//!
//! - 优先使用 `AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY`，
//!   让 Windows 音频引擎直接承接 48 kHz 立体声 s16le 并做混音/重采样。
//! - 若驱动拒绝自动格式转换，则自动回退到 `GetMixFormat()`，将 48 kHz 立体声 s16le 线性重采样并转换为目标混音格式（f32/s16/s24/s32，单声道/立体声/多声道）。
//! - 设备失效（`AUDCLNT_E_DEVICE_INVALIDATED` 等）或默认播放设备切换时自动退避重连，永不 panic 或阻塞画面渲染。

use crate::com_init;
use anyhow::anyhow;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{Error as WinError, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, IAudioClient, IAudioRenderClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use wire::audio::{self, Pace};

const DEFAULT_BUFFER_HNS: i64 = 400_000; // 40 ms
const MIN_BUFFER_HNS: i64 = 300_000; // 30 ms
const MAX_BUFFER_HNS: i64 = 600_000; // 60 ms
const EVENT_WAIT_MS: u32 = 10;
const DEVICE_CHECK_INTERVAL: Duration = Duration::from_millis(500);
const INITIAL_BACKOFF: Duration = Duration::from_millis(200);
const INVALIDATED_BACKOFF: Duration = Duration::from_millis(150);
const MAX_BACKOFF: Duration = Duration::from_secs(2);

struct StopOnDrop<'a>(&'a IAudioClient);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
        }
    }
}

struct EventHandle(HANDLE);

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleKind {
    I16,
    I24,
    I32,
    F32,
}

impl SampleKind {
    fn label(self) -> &'static str {
        match self {
            Self::I16 => "s16",
            Self::I24 => "s24",
            Self::I32 => "s32",
            Self::F32 => "f32",
        }
    }

    fn width(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
        }
    }

    fn write_sample(self, sample: f32, out: &mut VecDeque<u8>) {
        let clamped = sample.clamp(-1.0, 1.0);
        match self {
            Self::I16 => {
                let v = (clamped * 32_767.0).round() as i16;
                out.extend(v.to_le_bytes());
            }
            Self::I24 => {
                let v = (clamped as f64 * 8_388_607.0).round() as i32;
                let bytes = v.to_le_bytes();
                out.extend([bytes[0], bytes[1], bytes[2]]);
            }
            Self::I32 => {
                let v = (clamped as f64 * 2_147_483_647.0).round() as i32;
                out.extend(v.to_le_bytes());
            }
            Self::F32 => {
                out.extend(clamped.to_le_bytes());
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct TargetFormat {
    channels: u16,
    rate: u32,
    kind: SampleKind,
    block: u16,
    direct_s16_48k_stereo: bool,
}

impl TargetFormat {
    fn native_wire() -> Self {
        Self {
            channels: audio::CHANNELS as u16,
            rate: audio::SAMPLE_RATE,
            kind: SampleKind::I16,
            block: audio::CHANNELS as u16 * 2,
            direct_s16_48k_stereo: true,
        }
    }

    fn write_stereo_frame(self, left: f32, right: f32, out: &mut VecDeque<u8>) {
        let channels = self.channels as usize;
        let width = self.kind.width();
        let block = self.block as usize;
        if channels == 1 {
            self.kind.write_sample((left + right) * 0.5, out);
        } else {
            self.kind.write_sample(left, out);
            self.kind.write_sample(right, out);
            for _ in 2..channels {
                self.kind.write_sample(0.0, out);
            }
        }
        let written = channels * width;
        if block > written {
            out.extend(std::iter::repeat(0u8).take(block - written));
        }
    }
}

struct AudioConverter {
    fmt: TargetFormat,
    pos: f64,
    last_l: f32,
    last_r: f32,
}

impl AudioConverter {
    fn new(fmt: TargetFormat) -> Self {
        Self {
            fmt,
            pos: 0.0,
            last_l: 0.0,
            last_r: 0.0,
        }
    }

    fn reset(&mut self) {
        self.pos = 0.0;
        self.last_l = 0.0;
        self.last_r = 0.0;
    }

    fn push_silence_packets(&mut self, packets: u32, out: &mut VecDeque<u8>) {
        if packets == 0 {
            return;
        }
        if self.fmt.direct_s16_48k_stereo {
            let total = packets as usize * audio::PCM_BYTES;
            out.extend(std::iter::repeat(0u8).take(total));
            return;
        }
        let src_frames = packets as u64 * audio::FRAMES_PER_PACKET as u64;
        let dst_frames = ((src_frames * self.fmt.rate as u64) / audio::SAMPLE_RATE as u64) as usize;
        let bytes = dst_frames * self.fmt.block as usize;
        out.extend(std::iter::repeat(0u8).take(bytes));
        self.last_l = 0.0;
        self.last_r = 0.0;
    }

    fn push_s16_stereo(&mut self, pcm: &[u8], out: &mut VecDeque<u8>) {
        if pcm.len() < 4 {
            return;
        }
        let frames = pcm.len() / 4;
        let usable = &pcm[..frames * 4];
        if self.fmt.direct_s16_48k_stereo {
            out.extend(usable);
            return;
        }
        if self.fmt.rate == audio::SAMPLE_RATE {
            for frame in usable.chunks_exact(4) {
                let l = i16::from_le_bytes([frame[0], frame[1]]) as f32 / 32_768.0;
                let r = i16::from_le_bytes([frame[2], frame[3]]) as f32 / 32_768.0;
                self.fmt.write_stereo_frame(l, r, out);
            }
            return;
        }
        let step = audio::SAMPLE_RATE as f64 / self.fmt.rate.max(1) as f64;
        let read_frame = |idx: usize| -> (f32, f32) {
            let off = idx * 4;
            let l = i16::from_le_bytes([usable[off], usable[off + 1]]) as f32 / 32_768.0;
            let r = i16::from_le_bytes([usable[off + 2], usable[off + 3]]) as f32 / 32_768.0;
            (l, r)
        };
        while self.pos < frames as f64 {
            let i0 = self.pos.floor() as usize;
            let frac = (self.pos - i0 as f64) as f32;
            let (l0, r0) = if i0 == 0 {
                (self.last_l, self.last_r)
            } else {
                read_frame(i0 - 1)
            };
            let (l1, r1) = read_frame(i0);
            let l = l0 + (l1 - l0) * frac;
            let r = r0 + (r1 - r0) * frac;
            self.fmt.write_stereo_frame(l, r, out);
            self.pos += step;
        }
        self.pos -= frames as f64;
        let (last_l, last_r) = read_frame(frames - 1);
        self.last_l = last_l;
        self.last_r = last_r;
    }
}

struct RenderSession {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: Option<EventHandle>,
    buffer_frames: u32,
    fmt: TargetFormat,
    device_id: Option<String>,
    mode_label: &'static str,
}

enum SessionEnd {
    Disconnected,
    ReopenImmediately,
    DeviceInvalidated,
    Error(String),
}

/// 在专用线程运行 WASAPI 共享模式播放，接收 48 kHz 立体声 s16le 音频线包。
/// 播放失败或设备热插拔只影响音频，永不 panic，也绝不干扰视频渲染。
pub fn run_playback(rx: Receiver<Vec<u8>>, enabled: Arc<AtomicBool>) {
    com_init();
    let mut expected: Option<u32> = None;
    let mut announced = false;
    let mut bad_logged = false;
    let mut open_error_logged = false;
    let mut backoff = INITIAL_BACKOFF;

    loop {
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(en) => en,
                Err(err) => {
                    if !open_error_logged {
                        eprintln!("系统声音播放未启动，画面继续 (MMDeviceEnumerator: {err})");
                        open_error_logged = true;
                    }
                    if !wait_or_drain(&rx, backoff) {
                        return;
                    }
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            };

        let session = match open_render_session(&enumerator) {
            Ok(session) => {
                open_error_logged = false;
                backoff = INITIAL_BACKOFF;
                eprintln!(
                    "系统声音播放已启动（WASAPI {} · {} Hz {}ch {}）",
                    session.mode_label,
                    session.fmt.rate,
                    session.fmt.channels,
                    session.fmt.kind.label()
                );
                session
            }
            Err(err) => {
                if !open_error_logged {
                    eprintln!("系统声音播放未启动，画面继续: {err:#}");
                    open_error_logged = true;
                }
                if !wait_or_drain(&rx, backoff) {
                    return;
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };

        match pump_session(
            &enumerator,
            &session,
            &rx,
            &enabled,
            &mut expected,
            &mut announced,
            &mut bad_logged,
        ) {
            SessionEnd::Disconnected => return,
            SessionEnd::ReopenImmediately => {
                expected = None;
                if !wait_or_drain(&rx, Duration::from_millis(50)) {
                    return;
                }
            }
            SessionEnd::DeviceInvalidated => {
                eprintln!("系统声音播放设备已失效，正在重新打开默认输出设备");
                expected = None;
                if !wait_or_drain(&rx, INVALIDATED_BACKOFF) {
                    return;
                }
            }
            SessionEnd::Error(msg) => {
                eprintln!("系统声音播放中断（{msg}），正在重试，画面继续");
                expected = None;
                if !wait_or_drain(&rx, backoff) {
                    return;
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

fn wait_or_drain(rx: &Receiver<Vec<u8>>, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return true;
        };
        if remaining.is_zero() {
            return true;
        }
        match rx.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok(_) => {}
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
}

fn is_device_invalidated(err: &WinError) -> bool {
    let code = err.code();
    code == AUDCLNT_E_DEVICE_INVALIDATED || code == AUDCLNT_E_SERVICE_NOT_RUNNING
}

fn classify_wasapi_error(op: &str, err: WinError) -> SessionEnd {
    if is_device_invalidated(&err) {
        SessionEnd::DeviceInvalidated
    } else {
        SessionEnd::Error(format!("{op}: {err}"))
    }
}

fn pump_session(
    enumerator: &IMMDeviceEnumerator,
    session: &RenderSession,
    rx: &Receiver<Vec<u8>>,
    enabled: &AtomicBool,
    expected: &mut Option<u32>,
    announced: &mut bool,
    bad_logged: &mut bool,
) -> SessionEnd {
    let _stop_client = StopOnDrop(&session.client);
    let frame_bytes = (session.fmt.block as usize).max(1);
    let max_queue_frames = ((session.fmt.rate as usize) / 10).max(512);
    let max_queue_bytes = max_queue_frames * frame_bytes;
    let idle_floor_frames = ((session.fmt.rate / 100).max(1))
        .min((session.buffer_frames / 2).max(1))
        .min(session.buffer_frames.max(1));

    let mut converter = AudioConverter::new(session.fmt);
    let mut pcm_queue: VecDeque<u8> = VecDeque::with_capacity(max_queue_bytes);
    let mut last_device_check = Instant::now();

    loop {
        loop {
            match rx.try_recv() {
                Ok(body) => {
                    if !enabled.load(Ordering::Relaxed) {
                        *expected = None;
                        pcm_queue.clear();
                        converter.reset();
                        continue;
                    }
                    let packet = match audio::decode(&body) {
                        Ok(packet) => packet,
                        Err(_) => {
                            if !*bad_logged {
                                eprintln!("系统声音包无法解析，画面继续");
                                *bad_logged = true;
                            }
                            continue;
                        }
                    };
                    if packet.rate != audio::SAMPLE_RATE || packet.channels != audio::CHANNELS {
                        if !*bad_logged {
                            eprintln!(
                                "系统声音格式不支持: {} Hz {} ch，画面继续",
                                packet.rate, packet.channels
                            );
                            *bad_logged = true;
                        }
                        *expected = None;
                        continue;
                    }
                    let (pace, next) = audio::pace(*expected, packet.seq);
                    match pace {
                        Pace::Drop => continue,
                        Pace::Play { silence_packets } => {
                            if silence_packets > 0 {
                                converter.push_silence_packets(silence_packets, &mut pcm_queue);
                            }
                            converter.push_s16_stereo(packet.pcm, &mut pcm_queue);
                            *expected = next;
                            if !*announced {
                                eprintln!("系统声音：正在播放");
                                *announced = true;
                            }
                        }
                    }
                    if pcm_queue.len() > max_queue_bytes {
                        let excess_frames = (pcm_queue.len() - max_queue_bytes) / frame_bytes;
                        if excess_frames > 0 {
                            pcm_queue.drain(..excess_frames * frame_bytes);
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return SessionEnd::Disconnected,
            }
        }

        if !enabled.load(Ordering::Relaxed) && !pcm_queue.is_empty() {
            pcm_queue.clear();
            *expected = None;
            converter.reset();
        }

        if last_device_check.elapsed() >= DEVICE_CHECK_INTERVAL {
            last_device_check = Instant::now();
            if let Some(current_id) = default_render_device_id(enumerator) {
                if session.device_id.as_deref() != Some(current_id.as_str()) {
                    eprintln!("系统声音默认播放设备已切换，重新打开 WASAPI 输出");
                    return SessionEnd::ReopenImmediately;
                }
            }
        }

        let padding = match unsafe { session.client.GetCurrentPadding() } {
            Ok(p) => p,
            Err(err) => return classify_wasapi_error("GetCurrentPadding", err),
        };
        let avail = session.buffer_frames.saturating_sub(padding);
        if avail > 0 {
            let queued_frames = (pcm_queue.len() / frame_bytes) as u32;
            if queued_frames > 0 && enabled.load(Ordering::Relaxed) {
                let write_frames = avail.min(queued_frames);
                let write_bytes = write_frames as usize * frame_bytes;
                let dst = match unsafe { session.render.GetBuffer(write_frames) } {
                    Ok(ptr) => ptr,
                    Err(err) => return classify_wasapi_error("GetBuffer", err),
                };
                if !dst.is_null() {
                    let (head, tail) = pcm_queue.as_slices();
                    let head_take = head.len().min(write_bytes);
                    unsafe {
                        std::ptr::copy_nonoverlapping(head.as_ptr(), dst, head_take);
                        let rem = write_bytes - head_take;
                        if rem > 0 {
                            std::ptr::copy_nonoverlapping(
                                tail.as_ptr(),
                                dst.add(head_take),
                                rem,
                            );
                        }
                    }
                }
                pcm_queue.drain(..write_bytes);
                if let Err(err) = unsafe { session.render.ReleaseBuffer(write_frames, 0) } {
                    return classify_wasapi_error("ReleaseBuffer", err);
                }
            } else if padding < idle_floor_frames {
                let silent_frames = (idle_floor_frames - padding).min(avail);
                if silent_frames > 0 {
                    if let Err(err) = unsafe { session.render.GetBuffer(silent_frames) } {
                        return classify_wasapi_error("GetBuffer(silent)", err);
                    }
                    if let Err(err) = unsafe {
                        session
                            .render
                            .ReleaseBuffer(silent_frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)
                    } {
                        return classify_wasapi_error("ReleaseBuffer(silent)", err);
                    }
                }
            }
        }

        if let Some(ev) = &session.event {
            unsafe {
                let _ = WaitForSingleObject(ev.0, EVENT_WAIT_MS);
            }
        } else {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
}

fn open_render_session(enumerator: &IMMDeviceEnumerator) -> anyhow::Result<RenderSession> {
    let device = pick_render_device(enumerator)?;
    let device_id = device_id(&device);

    // 1) 首选：事件驱动 + Windows 音频引擎自动格式转换/重采样（直收 48 kHz 立体声 s16le）
    if let Ok(session) = try_init_autoconvert(&device, device_id.clone(), true) {
        return Ok(session);
    }
    // 2) 回退：事件驱动 + 设备原始混音格式（软件转换为 f32/s16/s24/s32 + 线性重采样）
    if let Ok(session) = try_init_mix_format(&device, device_id.clone(), true) {
        return Ok(session);
    }
    // 3) 兼容兜底：部分虚拟声卡不支持 EVENTCALLBACK，降级到短周期轮询模式
    if let Ok(session) = try_init_autoconvert(&device, device_id.clone(), false) {
        return Ok(session);
    }
    try_init_mix_format(&device, device_id, false)
}

fn compute_buffer_hns(client: &IAudioClient) -> i64 {
    let mut default_period = 0i64;
    let _ = unsafe { client.GetDevicePeriod(Some(&mut default_period), None) };
    if default_period <= 0 {
        DEFAULT_BUFFER_HNS
    } else {
        (default_period * 4).clamp(MIN_BUFFER_HNS, MAX_BUFFER_HNS)
    }
}

fn try_init_autoconvert(
    device: &IMMDevice,
    device_id: Option<String>,
    use_event: bool,
) -> anyhow::Result<RenderSession> {
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|err| anyhow!("Activate IAudioClient: {err}"))?;
    let buffer_hns = compute_buffer_hns(&client);
    let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if use_event {
        flags |= AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    }
    let fmt = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: audio::CHANNELS as u16,
        nSamplesPerSec: audio::SAMPLE_RATE,
        nAvgBytesPerSec: audio::SAMPLE_RATE * audio::CHANNELS as u32 * 2,
        nBlockAlign: audio::CHANNELS as u16 * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            buffer_hns,
            0,
            &fmt,
            None,
        )
    }
    .map_err(|err| anyhow!("Initialize(autoconvert): {err}"))?;

    finalize_session(
        client,
        TargetFormat::native_wire(),
        device_id,
        use_event,
        if use_event {
            "event+autoconvert"
        } else {
            "poll+autoconvert"
        },
    )
}

fn try_init_mix_format(
    device: &IMMDevice,
    device_id: Option<String>,
    use_event: bool,
) -> anyhow::Result<RenderSession> {
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|err| anyhow!("Activate IAudioClient: {err}"))?;
    let buffer_hns = compute_buffer_hns(&client);
    let mix_ptr = unsafe { client.GetMixFormat() }.map_err(|err| anyhow!("GetMixFormat: {err}"))?;
    let parsed = parse_mix(mix_ptr);
    let flags = if use_event {
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK
    } else {
        0
    };
    let init_res = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            flags,
            buffer_hns,
            0,
            mix_ptr,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(mix_ptr as *const c_void)) };
    init_res.map_err(|err| anyhow!("Initialize(mix): {err}"))?;
    let fmt = parsed?;

    finalize_session(
        client,
        fmt,
        device_id,
        use_event,
        if use_event {
            "event+mix"
        } else {
            "poll+mix"
        },
    )
}

fn finalize_session(
    client: IAudioClient,
    fmt: TargetFormat,
    device_id: Option<String>,
    use_event: bool,
    mode_label: &'static str,
) -> anyhow::Result<RenderSession> {
    let event = if use_event {
        let h = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(|err| anyhow!("CreateEventW: {err}"))?;
        let guard = EventHandle(h);
        unsafe { client.SetEventHandle(guard.0) }
            .map_err(|err| anyhow!("SetEventHandle: {err}"))?;
        Some(guard)
    } else {
        None
    };

    let buffer_frames = unsafe { client.GetBufferSize() }
        .map_err(|err| anyhow!("GetBufferSize: {err}"))?;
    anyhow::ensure!(buffer_frames > 0, "WASAPI GetBufferSize 返回 0");

    let render: IAudioRenderClient = unsafe { client.GetService() }
        .map_err(|err| anyhow!("GetService(IAudioRenderClient): {err}"))?;

    // 启动前预填充约 10 ms 静音，避免首帧欠载爆音，同时保持低延迟。
    let prefill = (fmt.rate / 100).clamp(1, buffer_frames);
    if unsafe { render.GetBuffer(prefill) }.is_ok() {
        let _ = unsafe { render.ReleaseBuffer(prefill, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) };
    }

    unsafe { client.Start() }.map_err(|err| anyhow!("IAudioClient::Start: {err}"))?;

    Ok(RenderSession {
        client,
        render,
        event,
        buffer_frames,
        fmt,
        device_id,
        mode_label,
    })
}

fn pick_render_device(enumerator: &IMMDeviceEnumerator) -> anyhow::Result<IMMDevice> {
    if let Ok(dev) = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
    {
        return Ok(dev);
    }
    if let Ok(collection) = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) } {
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        for index in 0..count {
            if let Ok(dev) = unsafe { collection.Item(index) } {
                return Ok(dev);
            }
        }
    }
    Err(anyhow!("没有可用的 Windows 音频播放设备"))
}

fn default_render_device_id(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    let dev = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
        .ok()?;
    device_id(&dev)
}

fn device_id(device: &IMMDevice) -> Option<String> {
    unsafe {
        let raw = device.GetId().ok()?;
        let id = if raw.is_null() {
            None
        } else {
            raw.to_string().ok()
        };
        CoTaskMemFree(Some(raw.0 as *const c_void));
        id
    }
}

fn parse_mix(fmt: *const WAVEFORMATEX) -> anyhow::Result<TargetFormat> {
    anyhow::ensure!(!fmt.is_null(), "GetMixFormat 返回空指针");
    let base = unsafe { &*fmt };
    let channels = base.nChannels;
    let rate = base.nSamplesPerSec;
    let bits = base.wBitsPerSample;
    let block = base.nBlockAlign;
    let tag = base.wFormatTag;
    let extra = base.cbSize;
    anyhow::ensure!(channels >= 1 && rate >= 8_000, "混音格式不可用");
    let kind = match tag {
        tag if tag == WAVE_FORMAT_PCM as u16 => sample_kind(bits)?,
        3 => SampleKind::F32,
        0xFFFE => {
            anyhow::ensure!(extra >= 22, "扩展音频格式长度不足");
            let bytes = unsafe { std::slice::from_raw_parts(fmt as *const u8, 40) };
            let sub = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
            anyhow::ensure!(
                bytes[28..32] == [0, 0, 16, 0] && bytes[32] == 128,
                "扩展子格式不是音频 PCM"
            );
            match sub {
                1 => sample_kind(bits)?,
                3 => SampleKind::F32,
                other => anyhow::bail!("不支持的扩展子格式 {other}"),
            }
        }
        other => anyhow::bail!("不支持的混音格式 tag={other} bits={bits}"),
    };
    anyhow::ensure!(
        block as usize >= kind.width() * channels as usize,
        "混音块对齐与采样宽度不一致"
    );
    let direct_s16_48k_stereo = channels == audio::CHANNELS as u16
        && rate == audio::SAMPLE_RATE
        && kind == SampleKind::I16
        && block == audio::CHANNELS as u16 * 2;
    Ok(TargetFormat {
        channels,
        rate,
        kind,
        block,
        direct_s16_48k_stereo,
    })
}

fn sample_kind(bits: u16) -> anyhow::Result<SampleKind> {
    match bits {
        16 => Ok(SampleKind::I16),
        24 => Ok(SampleKind::I24),
        32 => Ok(SampleKind::I32),
        other => anyhow::bail!("不支持的采样位宽 {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_48k_s16_stereo_passthrough_and_silence() {
        let mut conv = AudioConverter::new(TargetFormat::native_wire());
        let mut q = VecDeque::new();
        conv.push_silence_packets(2, &mut q);
        assert_eq!(q.len(), 2 * audio::PCM_BYTES);
        assert!(q.iter().all(|&b| b == 0));

        let src = [1u8, 2, 3, 4, 5, 6, 7, 8];
        conv.push_s16_stereo(&src, &mut q);
        assert_eq!(q.len(), 2 * audio::PCM_BYTES + 8);
    }

    #[test]
    fn fallback_f32_44100_linear_resample_produces_expected_frames() {
        let fmt = TargetFormat {
            channels: 2,
            rate: 44_100,
            kind: SampleKind::F32,
            block: 8,
            direct_s16_48k_stereo: false,
        };
        let mut conv = AudioConverter::new(fmt);
        let mut q = VecDeque::new();
        // 10 packets = 40 ms @ 48 kHz = 1920 frames -> ~1764 frames @ 44.1 kHz
        let pkt = vec![0u8; audio::PCM_BYTES];
        for _ in 0..10 {
            conv.push_s16_stereo(&pkt, &mut q);
        }
        let out_frames = q.len() / 8;
        assert!((1760..=1768).contains(&out_frames), "got {out_frames} frames");
    }
}

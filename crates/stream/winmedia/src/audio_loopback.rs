//! 默认播放设备的 WASAPI 环回。采集系统正在播放的声音，转成 48 kHz 立体声 s16。
//! 系统默认播放设备优先；无默认端点时在活动端点中优先选择虚拟声卡。采集失败由调用方重试，不碰画面。

use crate::com_init;
use anyhow::anyhow;
use session::control::AudioMode;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Vtbl, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    DEVICE_STATE_ACTIVE, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, BLOB, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Variant::{VT_BLOB, VT_LPWSTR};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_POLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
const IID_AGILE_OBJECT: GUID = GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002_u32 as i32);
const E_POINTER: HRESULT = HRESULT(0x80004003_u32 as i32);

static PROCESS_LOOPBACK_ACTIVE: AtomicBool = AtomicBool::new(false);

const BUFFER_HNS: i64 = 200_000;
const MAX_FRAMES: u32 = 48_000;

struct Chunker {
    pending: Vec<u8>,
    seq: u32,
    body: Vec<u8>,
}

impl Chunker {
    fn new() -> Self {
        Self {
            pending: Vec::with_capacity(wire::audio::PCM_BYTES * 2),
            seq: 0,
            body: Vec::with_capacity(wire::audio::AUDIO_HEADER_LEN + wire::audio::PCM_BYTES),
        }
    }

    fn push(&mut self, pcm: &[u8], emit: &mut impl FnMut(&[u8]) -> bool) -> bool {
        self.pending.extend_from_slice(pcm);
        while self.pending.len() >= wire::audio::PCM_BYTES {
            let packet = &self.pending[..wire::audio::PCM_BYTES];
            if wire::audio::encode(
                self.seq,
                wire::audio::SAMPLE_RATE,
                wire::audio::CHANNELS,
                packet,
                &mut self.body,
            )
            .is_err()
            {
                self.pending.drain(..wire::audio::PCM_BYTES);
                continue;
            }
            let keep_going = emit(&self.body);
            self.pending.drain(..wire::audio::PCM_BYTES);
            self.seq = self.seq.wrapping_add(1);
            if !keep_going {
                return false;
            }
        }
        true
    }
}

struct StopOnDrop<'a>(&'a IAudioClient);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
        }
    }
}

#[repr(C)]
struct ProcessLoopbackHandler {
    vtbl: *const IActivateAudioInterfaceCompletionHandler_Vtbl,
    refs: AtomicU32,
    signal: Arc<(Mutex<bool>, Condvar)>,
}

unsafe extern "system" fn handler_query_interface(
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
    if want == IUnknown::IID
        || want == IActivateAudioInterfaceCompletionHandler::IID
        || want == IID_AGILE_OBJECT
    {
        handler_add_ref(this);
        *ppv = this;
        return HRESULT(0);
    }
    E_NOINTERFACE
}

unsafe extern "system" fn handler_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const ProcessLoopbackHandler);
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn handler_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const ProcessLoopbackHandler);
    let prev = obj.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this as *mut ProcessLoopbackHandler));
    }
    prev - 1
}

unsafe extern "system" fn handler_activate_completed(
    this: *mut c_void,
    _operation: *mut c_void,
) -> HRESULT {
    let obj = &*(this as *const ProcessLoopbackHandler);
    let (lock, cv) = &*obj.signal;
    let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
    *done = true;
    cv.notify_all();
    HRESULT(0)
}

static HANDLER_VTBL: IActivateAudioInterfaceCompletionHandler_Vtbl =
    IActivateAudioInterfaceCompletionHandler_Vtbl {
        base__: IUnknown_Vtbl {
            QueryInterface: handler_query_interface,
            AddRef: handler_add_ref,
            Release: handler_release,
        },
        ActivateCompleted: handler_activate_completed,
    };

fn open_process_loopback() -> anyhow::Result<(IAudioClient, IAudioCaptureClient, Mix)> {
    com_init();
    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let raw_handler = Box::into_raw(Box::new(ProcessLoopbackHandler {
        vtbl: &HANDLER_VTBL,
        refs: AtomicU32::new(1),
        signal: Arc::clone(&signal),
    }));
    let handler: IActivateAudioInterfaceCompletionHandler =
        unsafe { Interface::from_raw(raw_handler as *mut c_void) };

    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: std::process::id(),
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let mut prop = std::mem::ManuallyDrop::new(PROPVARIANT::default());
    unsafe {
        let inner = &mut *prop.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&raw mut params) as *mut u8,
        };
    }

    let op: IActivateAudioInterfaceAsyncOperation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &handler,
        )
    }
    .map_err(|err| anyhow!("ActivateAudioInterfaceAsync: {err}"))?;

    let (lock, cv) = &*signal;
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, timeout) = cv
        .wait_timeout_while(guard, Duration::from_secs(2), |done| !*done)
        .unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(
        *guard && !timeout.timed_out(),
        "ProcessLoopback 激活等待超时"
    );
    drop(guard);

    let mut activate_hr = HRESULT(0);
    let mut unk: Option<IUnknown> = None;
    unsafe { op.GetActivateResult(&mut activate_hr, &mut unk) }
        .map_err(|err| anyhow!("GetActivateResult: {err}"))?;
    activate_hr
        .ok()
        .map_err(|err| anyhow!("ProcessLoopback 激活结果失败: {err}"))?;
    let client: IAudioClient = unk
        .ok_or_else(|| anyhow!("ProcessLoopback 未返回 IAudioClient"))?
        .cast()
        .map_err(|err| anyhow!("cast IAudioClient: {err}"))?;

    let fmt = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: wire::audio::CHANNELS as u16,
        nSamplesPerSec: wire::audio::SAMPLE_RATE,
        nAvgBytesPerSec: wire::audio::SAMPLE_RATE * wire::audio::CHANNELS as u32 * 2,
        nBlockAlign: wire::audio::CHANNELS as u16 * 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            BUFFER_HNS,
            0,
            &fmt,
            None,
        )
    }
    .map_err(|err| anyhow!("ProcessLoopback Initialize: {err}"))?;
    let capture = unsafe { client.GetService() }
        .map_err(|err| anyhow!("ProcessLoopback GetService: {err}"))?;
    unsafe { client.Start() }.map_err(|err| anyhow!("ProcessLoopback Start: {err}"))?;
    Ok((
        client,
        capture,
        Mix {
            channels: wire::audio::CHANNELS as u16,
            rate: wire::audio::SAMPLE_RATE,
            kind: SampleKind::I16,
            block: wire::audio::CHANNELS as u16 * 2,
        },
    ))
}

/// `emit` 收到一包音频体。返回 `false` 或 `stop` 置位时结束。`Ok` 也表示正常停。
/// `on_ready` 在环回真正 `Start` 之后调用一次。调用方要在打开编码器之前等到它，
/// 会话中途再 `Initialize` 会和正在工作的硬件编码器互相卡住。
pub fn capture_render_loopback(
    stop: &AtomicBool,
    on_ready: &mut dyn FnMut(),
    mut emit: impl FnMut(&[u8]) -> bool,
) -> anyhow::Result<()> {
    com_init();
    let mut enumerator: Option<IMMDeviceEnumerator> = None;
    let mut active_id: Option<String> = None;
    let (client, capture, mix, is_process_loopback) = match open_process_loopback() {
        Ok((client, capture, mix)) => {
            PROCESS_LOOPBACK_ACTIVE.store(true, Ordering::Relaxed);
            println!("系统声音采集：Windows 进程环回 (VAD\\Process_Loopback)");
            (client, capture, mix, true)
        }
        Err(err) => {
            PROCESS_LOOPBACK_ACTIVE.store(false, Ordering::Relaxed);
            eprintln!("进程环回不可用，回退默认播放设备环回: {err:#}");
            let en: IMMDeviceEnumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
                    .map_err(|err| anyhow!("MMDeviceEnumerator: {err}"))?;
            let (device, name) = pick_render_device(&en)?;
            active_id = device_id(&device);
            println!("系统声音采集：{name}");
            let (client, capture, mix) = open_loopback(&device)?;
            enumerator = Some(en);
            (client, capture, mix, false)
        }
    };
    println!(
        "系统声音格式：{} Hz {}ch {}，输出 48 kHz stereo",
        mix.rate,
        mix.channels,
        mix.kind.label()
    );
    let _stop_client = StopOnDrop(&client);
    on_ready();
    let mut scratch = Vec::new();
    let mut pcm = Vec::new();
    let mut chunker = Chunker::new();
    let mut warned = false;
    let opened = Instant::now();
    let mut last_device_check = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if !is_process_loopback && last_device_check.elapsed() >= Duration::from_millis(250) {
            last_device_check = Instant::now();
            if let Some(en) = &enumerator {
                if let Ok((next_dev, next_name)) = pick_render_device(en) {
                    let next_id = device_id(&next_dev);
                    if next_id.is_some() && next_id != active_id {
                        println!("系统声音默认播放设备已切换为 {next_name}，重新打开环回");
                        break;
                    }
                }
            }
        }
        let ready = unsafe { capture.GetNextPacketSize() }
            .map_err(|err| anyhow!("GetNextPacketSize: {err}"))?;
        if ready == 0 {
            if !warned && opened.elapsed() >= Duration::from_secs(1) && chunker.seq == 0 {
                println!("系统声音：环回已打开，还没有采样");
                warned = true;
            }
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        if !take_packet(
            &capture,
            &mix,
            &mut scratch,
            &mut pcm,
            &mut chunker,
            &mut emit,
        )? {
            break;
        }
    }
    Ok(())
}

pub fn probe_render_loopback() -> anyhow::Result<String> {
    com_init();
    if let Ok((client, _capture, mix)) = open_process_loopback() {
        let _stop_client = StopOnDrop(&client);
        return Ok(format!(
            "Windows 进程环回 VAD\\Process_Loopback ({} Hz {}ch {})",
            mix.rate,
            mix.channels,
            mix.kind.label()
        ));
    }
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|err| anyhow!("MMDeviceEnumerator: {err}"))?;
    let (device, name) = pick_render_device(&enumerator)?;
    let (client, _capture, mix) = open_loopback(&device)?;
    let _stop_client = StopOnDrop(&client);
    Ok(format!(
        "{name} ({} Hz {}ch {})",
        mix.rate,
        mix.channels,
        mix.kind.label()
    ))
}

#[allow(dead_code)]
#[repr(C)]
struct IPolicyConfigVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    _reserved: [*const c_void; 10],
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, u32) -> HRESULT,
}

#[repr(C)]
struct IPolicyConfigRaw {
    vtbl: *const IPolicyConfigVtbl,
}

struct PolicyConfigPtr(*mut c_void);

impl Drop for PolicyConfigPtr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let obj = &*(self.0 as *const IPolicyConfigRaw);
                ((*obj.vtbl).release)(self.0);
            }
        }
    }
}

fn set_default_render_endpoint(target_id: &str) -> anyhow::Result<()> {
    com_init();
    let unknown: IUnknown =
        unsafe { CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL) }
            .map_err(|err| anyhow!("CoCreateInstance(CPolicyConfigClient): {err}"))?;
    let mut raw: *mut c_void = std::ptr::null_mut();
    let hr = unsafe {
        (Interface::vtable(&unknown).QueryInterface)(unknown.as_raw(), &IID_POLICY_CONFIG, &mut raw)
    };
    hr.ok()
        .map_err(|err| anyhow!("QueryInterface(IPolicyConfig): {err}"))?;
    anyhow::ensure!(!raw.is_null(), "IPolicyConfig 返回空指针");
    let guard = PolicyConfigPtr(raw);
    let wide: Vec<u16> = target_id.encode_utf16().chain(std::iter::once(0)).collect();
    let obj = unsafe { &*(guard.0 as *const IPolicyConfigRaw) };
    // eConsole=0, eMultimedia=1, eCommunications=2
    for role in 0..3u32 {
        let hr =
            unsafe { ((*obj.vtbl).set_default_endpoint)(guard.0, PCWSTR(wide.as_ptr()), role) };
        hr.ok()
            .map_err(|err| anyhow!("SetDefaultEndpoint(role={role}): {err}"))?;
    }
    Ok(())
}

fn current_default_device(enumerator: &IMMDeviceEnumerator) -> Option<(IMMDevice, String, String)> {
    let dev = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
        .ok()?;
    let id = device_id(&dev)?;
    let name = friendly_name(&dev).unwrap_or_else(|| "默认播放设备".to_string());
    Some((dev, id, name))
}

fn current_default_endpoint(enumerator: &IMMDeviceEnumerator) -> Option<(String, String)> {
    let (_dev, id, name) = current_default_device(enumerator)?;
    Some((id, name))
}

fn device_by_id(enumerator: &IMMDeviceEnumerator, id: &str) -> Option<IMMDevice> {
    let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())).ok() }
}

fn endpoint_volume(device: &IMMDevice) -> anyhow::Result<IAudioEndpointVolume> {
    unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|err| anyhow!("IAudioEndpointVolume: {err}"))
}

fn endpoint_get_mute(device: &IMMDevice) -> anyhow::Result<bool> {
    let vol = endpoint_volume(device)?;
    let muted = unsafe { vol.GetMute() }.map_err(|err| anyhow!("GetMute: {err}"))?;
    Ok(muted.as_bool())
}

fn endpoint_set_mute(device: &IMMDevice, muted: bool) -> anyhow::Result<()> {
    let vol = endpoint_volume(device)?;
    unsafe { vol.SetMute(muted, std::ptr::null()) }
        .map_err(|err| anyhow!("SetMute({muted}): {err}"))
}

fn list_active_render_endpoints(enumerator: &IMMDeviceEnumerator) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Ok(collection) = (unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) })
    else {
        return out;
    };
    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    for index in 0..count {
        let Ok(device) = (unsafe { collection.Item(index) }) else {
            continue;
        };
        let Some(id) = device_id(&device) else {
            continue;
        };
        let name = friendly_name(&device).unwrap_or_else(|| format!("播放设备 #{index}"));
        out.push((id, name));
    }
    out
}

/// 控制机发声时优先通过进程环回 + 物理扬声器静音（兼容无虚拟声卡环境），
/// 否则切至虚拟声卡实现主机静音；切回主机/同时发声或会话结束时自动恢复。
#[derive(Default)]
pub struct AudioRouteGuard {
    original_mute: Option<(String, String, bool)>,
    muted_by_guard: bool,
    original_physical: Option<(String, String)>,
    switched: bool,
    warned_no_virtual: bool,
}

impl AudioRouteGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&mut self, mode: AudioMode) {
        com_init();
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(err) => {
                    eprintln!("[audio] MMDeviceEnumerator: {err}");
                    return;
                }
            };
        if PROCESS_LOOPBACK_ACTIVE.load(Ordering::Relaxed) {
            self.apply_process_loopback_mute(&enumerator, mode);
            return;
        }
        let default_ep = current_default_endpoint(&enumerator);
        let active = list_active_render_endpoints(&enumerator);
        if self.original_physical.is_none() {
            if let Some((id, name)) = &default_ep {
                if !wire::audio::prefers_virtual_endpoint(name) {
                    self.original_physical = Some((id.clone(), name.clone()));
                }
            }
            if self.original_physical.is_none() {
                if let Some((id, name)) = active
                    .iter()
                    .find(|(_, name)| !wire::audio::prefers_virtual_endpoint(name))
                {
                    self.original_physical = Some((id.clone(), name.clone()));
                }
            }
        }
        let default_id = default_ep.as_ref().map(|(id, _)| id.as_str());
        match mode {
            AudioMode::Viewer => {
                if let Some((virt_id, virt_name)) = active
                    .iter()
                    .find(|(_, name)| wire::audio::prefers_virtual_endpoint(name))
                {
                    if default_id != Some(virt_id.as_str()) {
                        match set_default_render_endpoint(virt_id) {
                            Ok(()) => {
                                self.switched = true;
                                println!(
                                    "[audio] 控制机发声：被控端默认输出切至虚拟声卡 {virt_name}"
                                );
                            }
                            Err(err) => {
                                eprintln!("[audio] 切换默认输出至虚拟声卡失败: {err:#}");
                            }
                        }
                    }
                } else if !self.warned_no_virtual {
                    println!("[audio] 未检测到虚拟声卡，控制机发声模式下保留当前默认输出");
                    self.warned_no_virtual = true;
                }
            }
            AudioMode::Host | AudioMode::Both => {
                let target = self.original_physical.clone().or_else(|| {
                    active
                        .iter()
                        .find(|(_, name)| !wire::audio::prefers_virtual_endpoint(name))
                        .cloned()
                });
                if let Some((phys_id, phys_name)) = target {
                    if default_id == Some(phys_id.as_str()) {
                        self.switched = false;
                    } else {
                        match set_default_render_endpoint(&phys_id) {
                            Ok(()) => {
                                self.switched = false;
                                println!(
                                    "[audio] {}：被控端默认输出恢复至 {phys_name}",
                                    mode.label_zh()
                                );
                            }
                            Err(err) => {
                                eprintln!("[audio] 恢复物理声卡默认输出失败: {err:#}");
                            }
                        }
                    }
                }
            }
        }
    }

    fn apply_process_loopback_mute(&mut self, enumerator: &IMMDeviceEnumerator, mode: AudioMode) {
        let default_ep = current_default_device(enumerator);
        if self.original_mute.is_none() {
            if let Some((ref dev, ref id, ref name)) = default_ep {
                let was_muted = endpoint_get_mute(dev).unwrap_or(false);
                self.original_mute = Some((id.clone(), name.clone(), was_muted));
            }
        }
        match mode {
            AudioMode::Viewer => {
                let target = default_ep
                    .as_ref()
                    .map(|(dev, _, name)| (dev, name.as_str()));
                let saved = self.original_mute.as_ref().and_then(|(id, name, _)| {
                    device_by_id(enumerator, id).map(|d| (d, name.clone()))
                });
                if let Some((dev, name)) = target.map(|(d, n)| (d.clone(), n.to_string())).or(saved)
                {
                    match endpoint_set_mute(&dev, true) {
                        Ok(()) => {
                            self.muted_by_guard = true;
                            println!("[audio] 控制机发声：被控端物理输出已静音 ({name})");
                        }
                        Err(err) => eprintln!("[audio] 静音被控端物理输出失败: {err:#}"),
                    }
                }
            }
            AudioMode::Host | AudioMode::Both => {
                if let Some((ref saved_id, ref saved_name, _)) = self.original_mute {
                    if let Some(dev) = device_by_id(enumerator, saved_id) {
                        if let Err(err) = endpoint_set_mute(&dev, false) {
                            eprintln!("[audio] 取消静音 {saved_name} 失败: {err:#}");
                        }
                    }
                }
                if let Some((ref dev, ref def_id, ref def_name)) = default_ep {
                    let same_as_saved = self
                        .original_mute
                        .as_ref()
                        .is_some_and(|(id, _, _)| id == def_id);
                    if !same_as_saved {
                        if let Err(err) = endpoint_set_mute(dev, false) {
                            eprintln!("[audio] 取消静音 {def_name} 失败: {err:#}");
                        }
                    }
                    println!(
                        "[audio] {}：被控端物理输出已开启 ({def_name})",
                        mode.label_zh()
                    );
                }
                self.muted_by_guard = false;
            }
        }
    }

    pub fn restore(&mut self) {
        if self.muted_by_guard {
            com_init();
            if let Ok(enumerator) = unsafe {
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            } {
                if let Some((ref id, ref name, was_muted)) = self.original_mute {
                    let dev = device_by_id(&enumerator, id)
                        .or_else(|| current_default_device(&enumerator).map(|(d, _, _)| d));
                    if let Some(dev) = dev {
                        match endpoint_set_mute(&dev, was_muted) {
                            Ok(()) => {
                                println!(
                                    "[audio] 会话结束，被控端输出已恢复 ({name}, mute={was_muted})"
                                );
                            }
                            Err(err) => eprintln!("[audio] 会话结束恢复静音状态失败: {err:#}"),
                        }
                    }
                }
            }
            self.muted_by_guard = false;
        }
        if !self.switched {
            return;
        }
        if let Some((phys_id, phys_name)) = self.original_physical.clone() {
            match set_default_render_endpoint(&phys_id) {
                Ok(()) => {
                    println!("[audio] 会话结束，被控端默认输出已恢复为 {phys_name}");
                    self.switched = false;
                }
                Err(err) => eprintln!("[audio] 会话结束恢复默认输出失败: {err:#}"),
            }
        } else {
            self.switched = false;
        }
    }
}

impl Drop for AudioRouteGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn pick_render_device(enumerator: &IMMDeviceEnumerator) -> anyhow::Result<(IMMDevice, String)> {
    let default = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) });
    if let Ok(device) = default {
        let name = friendly_name(&device).unwrap_or_else(|| "默认播放设备".to_string());
        return Ok((device, name));
    }
    if let Ok(collection) = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) } {
        let count = unsafe { collection.GetCount() }.unwrap_or(0);
        let mut fallback: Option<(IMMDevice, String)> = None;
        for index in 0..count {
            let Ok(device) = (unsafe { collection.Item(index) }) else {
                continue;
            };
            let name = friendly_name(&device).unwrap_or_else(|| format!("播放设备 #{index}"));
            if wire::audio::prefers_virtual_endpoint(&name) {
                return Ok((device, name));
            }
            if fallback.is_none() {
                fallback = Some((device, name));
            }
        }
        if let Some(found) = fallback {
            return Ok(found);
        }
    }
    Err(anyhow!("没有可用的播放设备"))
}

fn device_id(device: &IMMDevice) -> Option<String> {
    unsafe {
        let raw = device.GetId().ok()?;
        let id = if raw.is_null() {
            None
        } else {
            raw.to_string().ok()
        };
        CoTaskMemFree(Some(raw.0 as *const std::ffi::c_void));
        id
    }
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
    unsafe {
        let store: IPropertyStore = device.OpenPropertyStore(STGM_READ).ok()?;
        let key = PROPERTYKEY {
            fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
            pid: 14,
        };
        let mut value = store.GetValue(&key).ok()?;
        let name = lpwstr(&value);
        let _ = PropVariantClear(&mut value);
        name
    }
}

unsafe fn lpwstr(value: &PROPVARIANT) -> Option<String> {
    let vt = value.Anonymous.Anonymous.vt;
    if vt != VT_LPWSTR {
        return None;
    }
    let pw = value.Anonymous.Anonymous.Anonymous.pwszVal;
    if pw.is_null() {
        return None;
    }
    pw.to_string().ok()
}

#[derive(Clone, Copy)]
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

    fn read(self, sample: &[u8]) -> f32 {
        match self {
            Self::I16 => i16::from_le_bytes([sample[0], sample[1]]) as f32 / 32768.0,
            Self::I24 => {
                let v = (sample[0] as i32) | ((sample[1] as i32) << 8) | ((sample[2] as i32) << 16);
                let v = if v & 0x80_0000 != 0 {
                    v | !0xFF_FFFF
                } else {
                    v
                };
                v as f32 / 8_388_608.0
            }
            Self::I32 => {
                i32::from_le_bytes(sample[..4].try_into().unwrap()) as f32 / 2_147_483_648.0
            }
            Self::F32 => f32::from_le_bytes(sample[..4].try_into().unwrap()),
        }
    }

    fn width(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
        }
    }
}

struct Mix {
    channels: u16,
    rate: u32,
    kind: SampleKind,
    block: u16,
}

fn parse_mix(fmt: *const WAVEFORMATEX) -> anyhow::Result<Mix> {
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
            anyhow::ensure!(extra >= 22, "扩展格式太短");
            let bytes = unsafe { std::slice::from_raw_parts(fmt as *const u8, 40) };
            let sub = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
            // KSDATAFORMAT_SUBTYPE tail: Data2=0, Data3=0x0010, Data4 starts with 0x80.
            anyhow::ensure!(
                bytes[28..32] == [0, 0, 16, 0] && bytes[32] == 128,
                "扩展子格式不是音频 PCM"
            );
            match sub {
                1 => sample_kind(bits)?,
                3 => SampleKind::F32,
                other => anyhow::bail!("不支持的子格式 {other}"),
            }
        }
        other => anyhow::bail!("不支持的混音格式 tag={other} bits={bits}"),
    };
    anyhow::ensure!(
        block as usize >= kind.width() * channels as usize,
        "块对齐和采样宽度不一致"
    );
    Ok(Mix {
        channels,
        rate,
        kind,
        block,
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

fn buffer_duration(period: i64) -> i64 {
    if period <= 0 {
        return BUFFER_HNS;
    }
    let periods = (BUFFER_HNS / period).max(1);
    periods * period
}

fn open_loopback(device: &IMMDevice) -> anyhow::Result<(IAudioClient, IAudioCaptureClient, Mix)> {
    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None) }
        .map_err(|err| anyhow!("打开播放设备: {err}"))?;
    let mut period = 0i64;
    let _ = unsafe { client.GetDevicePeriod(Some(&mut period), None) };
    // 环回必须用设备混音格式。指定 16-bit 48 kHz 再让引擎转换时，有的设备会打开成功但永远不给采样。
    let mix_ptr = unsafe { client.GetMixFormat() }.map_err(|err| anyhow!("GetMixFormat: {err}"))?;
    let mix = parse_mix(mix_ptr);
    let init = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            buffer_duration(period),
            0,
            mix_ptr,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(mix_ptr as *const std::ffi::c_void)) };
    init.map_err(|err| anyhow!("初始化环回: {err}"))?;
    let mix = mix?;
    let capture =
        unsafe { client.GetService() }.map_err(|err| anyhow!("IAudioCaptureClient: {err}"))?;
    unsafe { client.Start() }.map_err(|err| anyhow!("启动环回: {err}"))?;
    Ok((client, capture, mix))
}

fn take_packet(
    capture: &IAudioCaptureClient,
    mix: &Mix,
    scratch: &mut Vec<u8>,
    pcm: &mut Vec<u8>,
    chunker: &mut Chunker,
    emit: &mut impl FnMut(&[u8]) -> bool,
) -> anyhow::Result<bool> {
    let mut data = std::ptr::null_mut();
    let mut frames = 0u32;
    let mut flags = 0u32;
    unsafe { capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) }
        .map_err(|err| anyhow!("GetBuffer: {err}"))?;
    if frames == 0 || frames > MAX_FRAMES {
        unsafe { capture.ReleaseBuffer(frames) }.map_err(|err| anyhow!("ReleaseBuffer: {err}"))?;
        return Ok(true);
    }
    let bytes = frames as usize * mix.block as usize;
    let silent = flags & 2 != 0 || data.is_null();
    scratch.clear();
    if silent {
        scratch.resize(bytes, 0);
    } else {
        // WASAPI 缓冲只活到 ReleaseBuffer。先拷走再放回。
        unsafe {
            scratch.extend_from_slice(std::slice::from_raw_parts(data, bytes));
        }
    }
    unsafe { capture.ReleaseBuffer(frames) }.map_err(|err| anyhow!("ReleaseBuffer: {err}"))?;
    mix_to_s16_stereo(mix, scratch, pcm);
    if pcm.is_empty() {
        return Ok(true);
    }
    Ok(chunker.push(pcm, emit))
}

/// 设备混音格式转成 48 kHz 立体声 s16。采样率不同时按最近的源帧取值，不做滤波。
fn mix_to_s16_stereo(mix: &Mix, src: &[u8], out: &mut Vec<u8>) {
    out.clear();
    let frame_stride = mix.block as usize;
    let channels = mix.channels as usize;
    if channels == 0 || frame_stride < mix.kind.width() || src.len() < frame_stride {
        return;
    }
    let frames = src.len() / frame_stride;
    let sample_stride = frame_stride / channels;
    let src_rate = mix.rate.max(1) as u64;
    let dst_rate = wire::audio::SAMPLE_RATE as u64;
    let out_frames = ((frames as u64 * dst_rate) / src_rate).clamp(1, (frames as u64) * 4) as usize;
    for index in 0..out_frames {
        let src_index = ((index as u64 * src_rate) / dst_rate) as usize;
        if src_index >= frames {
            break;
        }
        let frame = &src[src_index * frame_stride..];
        let left = read_channel(mix, frame, sample_stride, 0);
        let right = if channels >= 2 {
            read_channel(mix, frame, sample_stride, 1)
        } else {
            left
        };
        push_s16(out, left);
        push_s16(out, right);
    }
}

fn read_channel(mix: &Mix, frame: &[u8], sample_stride: usize, channel: usize) -> f32 {
    let width = mix.kind.width();
    let start = channel * sample_stride;
    if frame.len() < start + width {
        return 0.0;
    }
    mix.kind.read(&frame[start..start + width])
}

fn push_s16(out: &mut Vec<u8>, sample: f32) {
    let scaled = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
    out.extend_from_slice(&scaled.to_le_bytes());
}

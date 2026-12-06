//! Shared WGC pool. Frame leases close explicitly and never outlive synchronous consumers.
use crate::capture_queue::{select_queued, CAPTURE_POOL_BUFFERS};
use crate::display_selection::{select_indices, CaptureDisplay};
use anyhow::{anyhow, ensure, Context, Result};
use std::{
    marker::PhantomData,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    sync::Arc,
};
use windows::{
    core::{Interface, BOOL},
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Graphics::{Direct3D11::*, Dxgi::IDXGIDevice},
        System::{
            Threading::{WaitForSingleObject, INFINITE},
            WinRT::{
                Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
                Graphics::Capture::IGraphicsCaptureItemInterop,
                RoInitialize, RO_INIT_MULTITHREADED,
            },
        },
        UI::WindowsAndMessaging::{
            EnumWindows, GetDesktopWindow, GetShellWindow, GetWindowRect, IsWindowVisible,
        },
    },
};

struct Wake(HANDLE);
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}
impl Drop for Wake {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub(crate) struct WgcPool {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    device: ID3D11Device,
    _item: GraphicsCaptureItem,
    _d3d_keep: IDirect3DDevice,
    wake: Arc<Wake>,
    token: i64,
    closed: Arc<AtomicBool>,
    closed_token: i64,
    size: (u32, u32),
    display: Option<CaptureDisplay>,
    _thread: PhantomData<Rc<()>>,
}

/// Largest visible top-level windows, then the shell. Used when the monitor itself cannot be captured.
fn fallback_window_item(
    interop: &IGraphicsCaptureItemInterop,
) -> Option<(HWND, GraphicsCaptureItem)> {
    let mut windows: Vec<(HWND, i64)> = Vec::new();
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<(HWND, i64)>) };
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return true.into();
        }
        let shell = unsafe { GetShellWindow() };
        let desktop = unsafe { GetDesktopWindow() };
        if hwnd == shell || hwnd == desktop || hwnd.is_invalid() {
            return true.into();
        }
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
            let width = i64::from(rect.right.saturating_sub(rect.left));
            let height = i64::from(rect.bottom.saturating_sub(rect.top));
            if width >= 64 && height >= 64 {
                list.push((hwnd, width * height));
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(
            Some(collect),
            LPARAM((&mut windows as *mut Vec<(HWND, i64)>) as isize),
        );
    }
    windows.sort_by_key(|(_, area)| std::cmp::Reverse(*area));
    windows.truncate(8);
    let shell = unsafe { GetShellWindow() };
    if !shell.is_invalid() {
        windows.push((shell, 0i64));
    }
    for (hwnd, _) in windows {
        if let Ok(item) = unsafe { interop.CreateForWindow(hwnd) } {
            return Some((hwnd, item));
        }
    }
    None
}

pub(crate) struct WgcLease {
    frame: Direct3D11CaptureFrame,
    pub texture: ID3D11Texture2D,
    pub timestamp_100ns: i64,
    pub first_timestamp_100ns: i64,
    pub discarded_before_delivery: usize,
}

impl Drop for WgcLease {
    fn drop(&mut self) {
        let _ = self.frame.Close();
    }
}

impl WgcPool {
    pub fn for_display(
        device: &ID3D11Device,
        fps: u32,
        name: Option<&str>,
        capture_cursor: bool,
    ) -> Result<Self> {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
            // 主显示器 HMONITOR → GraphicsCaptureItem
            // 云主机虚拟屏拓扑随远程会话动态变化，且主屏可能是不可捕获的间接显示器：
            // 枚举全部显示器逐个尝试，全部失败时重试几轮
            let interop: IGraphicsCaptureItemInterop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .context("IGraphicsCaptureItemInterop")?;
            let mut item = None;
            let mut display = None;
            let mut last_err = String::new();
            'retry: for attempt in 0..5 {
                let monitors = crate::display::capture_targets()?;
                if monitors.is_empty() {
                    last_err = "未枚举到显示器".into();
                }
                let metadata: Vec<_> = monitors.iter().map(|(_, info)| info.clone()).collect();
                let candidates = select_indices(&metadata, name)?;
                for index in candidates {
                    let (mon, info) = &monitors[index];
                    match interop.CreateForMonitor(*mon) {
                        Ok(i) => {
                            eprintln!(
                                "[capture] source={} {}x{} reported_hz={:?}; requested={}FPS",
                                info.device_name,
                                info.width,
                                info.height,
                                info.reported_integer_hz,
                                fps
                            );
                            eprintln!("[capture] WGC 绑定显示器 {mon:?}（第{}轮）", attempt + 1);
                            item = Some(i);
                            display = Some(info.clone());
                            break 'retry;
                        }
                        Err(e) => {
                            last_err = format!("{}: {e}", info.device_name);
                            // 0x80070424 (ERROR_SERVICE_DOES_NOT_EXIST): CaptureService not available
                            // in this token (e.g. SYSTEM Session-1 worker). Do not stall 2.4s retrying.
                            if e.code().0 as u32 == 0x8007_0424 {
                                break 'retry;
                            }
                        }
                    }
                }
                // 若当前进程所在会话处于 RDP 断开（Disc），物理输出已被挂起；优先切回 Console 后重枚举。
                if item.is_none() && attempt == 0 && crate::capture_wgc::ensure_console_session() {
                    continue 'retry;
                }
                // 断开的远程会话里 CreateForMonitor 返回 E_INVALIDARG，shell 窗口又往往不产帧。
                // 仅当会话已挂载控制台且未指定显示器时，才退回捕获可见顶层窗口。
                if item.is_none() && name.is_none() && !crate::capture_wgc::is_session_off_console()
                {
                    if let Some((hwnd, captured)) = fallback_window_item(&interop) {
                        eprintln!("[capture] 显示器不可捕获（{last_err}），改抓窗口 {hwnd:?}");
                        item = Some(captured);
                        display = metadata.first().cloned();
                        break 'retry;
                    }
                }
                if attempt == 0 && !monitors.is_empty() {
                    eprintln!(
                        "[capture] 全部 {} 个显示器均不可捕获: {last_err}",
                        monitors.len()
                    );
                }
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(600));
                }
            }
            let item: GraphicsCaptureItem =
                item.ok_or_else(|| anyhow!("CreateForMonitor 重试耗尽: {last_err}"))?;
            let size = item.Size().context("item.Size")?;
            let src_w = size.Width as u32;
            let src_h = size.Height as u32;
            if src_w < 64 || src_h < 64 {
                return Err(anyhow!("捕获尺寸异常 {src_w}x{src_h}"));
            }

            // IDirect3DDevice（WGC 需要）
            let dxgi_dev: IDXGIDevice = device.cast().context("cast IDXGIDevice")?;
            let d3d_inspect = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev)
                .context("CreateDirect3D11DeviceFromDXGIDevice")?;
            let d3d_device: IDirect3DDevice = d3d_inspect.cast().context("cast IDirect3DDevice")?;

            let wake = Arc::new(Wake(
                windows::Win32::System::Threading::CreateEventW(None, false, false, None)
                    .context("CreateEventW")?,
            ));
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d3d_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                CAPTURE_POOL_BUFFERS as i32,
                size,
            )
            .context("CreateFreeThreaded")?;
            let callback_wake = wake.clone();
            let handler = windows::Foundation::TypedEventHandler::<
                Direct3D11CaptureFramePool,
                windows::core::IInspectable,
            >::new(move |_sender, _args| {
                {
                    let _ = windows::Win32::System::Threading::SetEvent(callback_wake.0);
                }
                Ok(())
            });
            let session = pool
                .CreateCaptureSession(&item)
                .context("CreateCaptureSession")?;
            let token = pool.FrameArrived(&handler).context("注册 FrameArrived")?;
            // 去黄框（失败不阻断——Win11 桌面应用可关）
            let _ = session.SetIsBorderRequired(false);
            // The viewer keeps its own pointer unless `--capture-cursor` is enabled.
            if let Err(error) = session.SetIsCursorCaptureEnabled(capture_cursor) {
                eprintln!("[capture] 设置画面内光标({capture_cursor})失败: {error}");
            }
            // 采集节奏由 host 的 next_frame(deadline) 控制；WGC 不再额外限频。
            // 显式清零 WGC 最小更新间隔，避免在 host 节拍之外再叠一层节流。
            const UNTHROTTLED_TICKS: i64 = 0;
            match session.SetMinUpdateInterval(windows::Foundation::TimeSpan {
                Duration: UNTHROTTLED_TICKS,
            }) {
                Ok(()) => match session.MinUpdateInterval() {
                    Ok(actual) => eprintln!(
                        "[capture] WGC 最小更新间隔 requested={} actual={}",
                        UNTHROTTLED_TICKS, actual.Duration
                    ),
                    Err(e) => eprintln!(
                        "[capture] WGC 最小更新间隔读取失败 requested={} hresult={:08x}",
                        UNTHROTTLED_TICKS,
                        e.code().0
                    ),
                },
                Err(e) => eprintln!(
                    "[capture] WGC 最小更新间隔设置失败 requested={} hresult={:08x}",
                    UNTHROTTLED_TICKS,
                    e.code().0
                ),
            }
            let closed = Arc::new(AtomicBool::new(false));
            let closed_flag = closed.clone();
            let closed_wake = wake.clone();
            let closed_handler = windows::Foundation::TypedEventHandler::<
                GraphicsCaptureItem,
                windows::core::IInspectable,
            >::new(move |_sender, _args| {
                closed_flag.store(true, Ordering::Relaxed);
                let _ = windows::Win32::System::Threading::SetEvent(closed_wake.0);
                Ok(())
            });
            let closed_token = item.Closed(&closed_handler).context("注册 Closed")?;
            let result = Self {
                session,
                pool,
                device: device.clone(),
                _item: item,
                _d3d_keep: d3d_device,
                wake,
                token,
                closed,
                closed_token,
                size: (src_w, src_h),
                display,
                _thread: Default::default(),
            };
            result.session.StartCapture().context("StartCapture")?;
            Ok(result)
        }
    }
    pub fn dims(&self) -> (u32, u32) {
        self.size
    }
    pub fn display(&self) -> Option<&CaptureDisplay> {
        self.display.as_ref()
    }
    pub fn set_cursor_capture(&mut self, enabled: bool) -> Result<()> {
        self.session
            .SetIsCursorCaptureEnabled(enabled)
            .with_context(|| format!("SetIsCursorCaptureEnabled({enabled})"))
    }

    /// Waits only when empty; drops bounded stale capture leases before encoding.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Option<WgcLease>> {
        ensure!(timeout_ms != INFINITE, "capture wait must be bounded");
        let first = match self.try_acquire()? {
            some @ Some(_) => some,
            None if timeout_ms == 0 => None,
            None => match unsafe { WaitForSingleObject(self.wake.0, timeout_ms) } {
                WAIT_OBJECT_0 => self.try_acquire()?,
                WAIT_TIMEOUT => None,
                _ => return Err(anyhow!("WGC frame event wait failed")),
            },
        };
        let Some(first) = first else { return Ok(None) };
        let first_timestamp = first.timestamp_100ns;
        let (mut selected, discarded) = select_queued(
            first,
            CAPTURE_POOL_BUFFERS,
            || self.try_acquire(),
            |lease| lease.timestamp_100ns,
        )?;
        selected.discarded_before_delivery = discarded;
        selected.first_timestamp_100ns = first_timestamp;
        Ok(Some(selected))
    }
    fn try_acquire(&mut self) -> Result<Option<WgcLease>> {
        ensure!(
            !self.closed.load(Ordering::Relaxed),
            "WGC size changed; rebuild pipeline"
        );
        // Generated bindings turn successful null into Error::empty(). Preserve
        // actual HRESULT failures, including E_FAIL, instead of swallowing them.
        let frame: Direct3D11CaptureFrame = unsafe {
            let mut raw = std::ptr::null_mut();
            (Interface::vtable(&self.pool).TryGetNextFrame)(
                Interface::as_raw(&self.pool),
                &mut raw,
            )
            .ok()
            .context("WGC TryGetNextFrame")?;
            if raw.is_null() {
                return Ok(None);
            }
            Interface::from_raw(raw)
        };
        // The lease closes even if shape/interface validation below fails.
        let result = (|| {
            let size = frame.ContentSize()?;
            ensure!(
                (size.Width as u32, size.Height as u32) == self.size,
                "WGC size changed; rebuild pipeline"
            );
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
            ensure!(
                unsafe { texture.GetDevice()? }.cast::<windows::core::IUnknown>()?
                    == self.device.cast::<windows::core::IUnknown>()?,
                "WGC device mismatch"
            );
            let timestamp = frame.SystemRelativeTime()?.Duration;
            Ok(WgcLease {
                timestamp_100ns: timestamp,
                first_timestamp_100ns: timestamp,
                discarded_before_delivery: 0,
                texture,
                frame: frame.clone(),
            })
        })();
        if result.is_err() {
            let _ = frame.Close();
        }
        result.map(Some)
    }
}
impl Drop for WgcPool {
    fn drop(&mut self) {
        let _ = self._item.RemoveClosed(self.closed_token);
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
        // Callback owns an Arc<Wake>: an in-flight notification cannot signal a recycled HANDLE.
    }
}

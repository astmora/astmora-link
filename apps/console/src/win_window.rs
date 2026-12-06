//! Native frameless Windows desktop WebView2 container for `moralink-console`.
//!
//! Renders MoraLink's embedded Web UI (`http://127.0.0.1:16889`) inside an OS-native
//! Win32 + Edge WebView2 window with:
//! - True frameless custom titlebar via `WM_NCCALCSIZE` + `DwmExtendFrameIntoClientArea`
//!   (retaining Windows 11 rounded corners, native drop shadow, 8-way resize, and Aero Snap)
//! - Single-instance focus reuse (`FindWindowW` + `WM_COPYDATA` deep-link forwarding)
//! - Embedded multi-size brand `.ico` (`resource ID 1`) for crisp taskbar & Alt+Tab icons
//! - Synchronous JS↔native bridge (`window.__MORALINK_NATIVE_WINDOW__`) for drag, top resize,
//!   minimize, maximize/restore, close, focus/maximized events, and DWM theme synchronization
//! - Automatic Edge/Chrome `--app=` fallback when the WebView2 runtime is unavailable

#![cfg(all(target_os = "windows", feature = "desktop-window"))]

use serde::Deserialize;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::rc::Rc;
use std::sync::mpsc;
use tracing::{info, warn};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN,
    COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN, COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC,
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2,
    ICoreWebView2AcceleratorKeyPressedEventArgs2, ICoreWebView2Controller,
    ICoreWebView2Controller2, ICoreWebView2Settings6,
};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CoTaskMemPWSTR, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NewWindowRequestedEventHandler,
    WebMessageReceivedEventHandler, WindowCloseRequestedEventHandler, string_from_pcwstr,
};
use windows::Win32::Foundation::{COLORREF, E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromWindow, UpdateWindow,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetFocus, VK_LBUTTON,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowW, GWLP_USERDATA, GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowLongPtrW, HICON, HTCAPTION, HTTOP, HTTOPLEFT, HTTOPRIGHT, IMAGE_ICON, IsIconic,
    IsZoomed, LR_DEFAULTSIZE, LR_SHARED, LoadImageW, MINMAXINFO, MSG, NCCALCSIZE_PARAMS,
    PostMessageW, PostQuitMessage, RegisterClassExW, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    SW_SHOW, SW_SHOWNORMAL, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, TranslateMessage, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_COPYDATA,
    WM_DESTROY, WM_DPICHANGED, WM_GETMINMAXINFO, WM_NCCALCSIZE, WM_NCLBUTTONDOWN, WM_SETFOCUS,
    WM_SIZE, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WINDOW_EX_STYLE,
};
use windows_core::{Interface, PCWSTR, PWSTR, w};

pub const DESKTOP_WINDOW_CLASS: &str = "MoraLinkDesktopWindow";
const COPYDATA_NAVIGATE_URL: usize = 0x4D4C_5552; // "MLUR"
const WM_APP_DRAG: u32 = WM_APP + 1;
const WM_APP_RESIZE: u32 = WM_APP + 2;

const DARK_CHROME_COLORREF: u32 = 0x0017_1412; // BGR for #121417
const DARK_BORDER_COLORREF: u32 = 0x0034_312E; // BGR for #2E3134
const LIGHT_CHROME_COLORREF: u32 = 0x00F4_F2F1; // BGR for #F1F2F4
const LIGHT_BORDER_COLORREF: u32 = 0x00DF_DBDA; // BGR for #DADCDF

struct OleGuard(bool);

impl Drop for OleGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                OleUninitialize();
            }
        }
    }
}

struct BrushGuard(HBRUSH);

impl Drop for BrushGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }
}

struct WindowState {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    last_maximized: bool,
    last_focused: bool,
}

impl Drop for WindowState {
    fn drop(&mut self) {
        unsafe {
            let _ = self.controller.Close();
        }
    }
}

#[derive(Deserialize)]
struct NativeIpcMessage {
    cmd: String,
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    mode: Option<String>,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Launches (or brings to front) the native frameless WebView2 desktop window.
pub fn run_native_window(
    url: &str,
    title: &str,
    width: i32,
    height: i32,
    state_dir: &Path,
    fallback_browser: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let class_w = to_wide_null(DESKTOP_WINDOW_CLASS);

    // 1. Single-instance focus reuse: bring existing window to front instead of duplicating.
    if let Ok(existing) = unsafe { FindWindowW(PCWSTR(class_w.as_ptr()), PCWSTR::null()) }
        && !existing.0.is_null()
    {
        unsafe {
            if IsIconic(existing).as_bool() {
                let _ = ShowWindow(existing, SW_RESTORE);
            } else {
                let _ = ShowWindow(existing, SW_SHOW);
            }
            let _ = BringWindowToTop(existing);
            let _ = SetForegroundWindow(existing);
        }
        if url.contains('?') {
            forward_url_to_existing(existing, url);
        }
        return Ok(());
    }

    // 2. Initialize PerMonitorV2 DPI awareness and OLE STA (required by WebView2 clipboard/DnD).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let ole_ok = unsafe { OleInitialize(None) }.is_ok();
    let _ole_guard = OleGuard(ole_ok);

    let hmod = unsafe { GetModuleHandleW(None) }?;
    let hinstance = HINSTANCE(hmod.0);

    let bg_brush = unsafe { CreateSolidBrush(COLORREF(DARK_CHROME_COLORREF)) };
    let _brush_guard = BrushGuard(bg_brush);

    let h_icon = unsafe {
        LoadImageW(
            Some(hinstance),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE | LR_SHARED,
        )
    }
    .ok()
    .map(|h| HICON(h.0))
    .unwrap_or_default();
    let h_icon_sm = unsafe {
        LoadImageW(
            Some(hinstance),
            PCWSTR(1usize as *const u16),
            IMAGE_ICON,
            16,
            16,
            LR_SHARED,
        )
    }
    .ok()
    .map(|h| HICON(h.0))
    .unwrap_or(h_icon);

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: hinstance,
        hIcon: h_icon,
        hIconSm: h_icon_sm,
        hbrBackground: bg_brush,
        lpszClassName: PCWSTR(class_w.as_ptr()),
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let err = windows::core::Error::from_thread();
        return Err(format!("RegisterClassExW failed: {err}").into());
    }

    let (x, y, w, h) = compute_centered_geometry(width.max(960), height.max(640));
    let title_w = to_wide_null(if title.trim().is_empty() {
        "MoraLink"
    } else {
        title.trim()
    });

    // Create hidden first so WebView2 attaches with dark #121417 background before reveal (zero white flash).
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinstance),
            None,
        )
    }?;
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(title_w.as_ptr()));
    }

    apply_frameless_dwm(hwnd, true);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }

    // 3. Create WebView2 Environment + Controller; gracefully fall back to Edge/Chrome app window on error.
    let profile_dir = state_dir.join("webview2-profile");
    let _ = std::fs::create_dir_all(&profile_dir);
    let init_res = init_webview2(hwnd, &profile_dir, url);
    let state = match init_res {
        Ok(st) => st,
        Err(err) => {
            warn!("WebView2 desktop shell unavailable ({err}); falling back to app browser");
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            if fallback_browser {
                launch_app_browser_fallback(url, state_dir);
                return Ok(());
            }
            return Err(err);
        }
    };

    let state_box = Box::new(state);
    let state_ptr = Box::into_raw(state_box);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    // 4. Reveal window cleanly now that WebView2 bounds + dark background + bridge are ready.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        if let Some(st) = (state_ptr).as_ref() {
            let _ = st
                .controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
    }

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
        match ret {
            -1 => {
                let err = windows::core::Error::from_thread();
                return Err(format!("GetMessageW failed: {err}").into());
            }
            0 => break,
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }

    Ok(())
}

fn compute_centered_geometry(req_w: i32, req_h: i32) -> (i32, i32, i32, i32) {
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        let work = mi.rcWork;
        let work_w = (work.right - work.left).max(800);
        let work_h = (work.bottom - work.top).max(600);
        let w = req_w.min((work_w * 92) / 100).max(960.min(work_w));
        let h = req_h.min((work_h * 92) / 100).max(640.min(work_h));
        let x = work.left + (work_w - w) / 2;
        let y = work.top + (work_h - h) / 2;
        (x, y, w, h)
    } else {
        (120, 80, req_w, req_h)
    }
}

fn forward_url_to_existing(hwnd: HWND, url: &str) {
    let bytes = url.as_bytes();
    let cds = COPYDATASTRUCT {
        dwData: COPYDATA_NAVIGATE_URL,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as *mut _,
    };
    unsafe {
        let _ = SendMessageW(
            hwnd,
            WM_COPYDATA,
            Some(WPARAM(0)),
            Some(LPARAM((&cds as *const COPYDATASTRUCT) as isize)),
        );
    }
}

fn apply_frameless_dwm(hwnd: HWND, dark: bool) {
    unsafe {
        // 1px top DWM margin keeps Windows 11 rounded corners + drop shadow intact
        // even when WM_NCCALCSIZE removes the standard caption bar.
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 1,
            cyBottomHeight: 0,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let dark_val: u32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        // Fallback attribute ID 19 for older Windows 10 builds.
        let _ = DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(19),
            (&dark_val as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let round_pref: u32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&round_pref as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let caption_color = if dark {
            DARK_CHROME_COLORREF
        } else {
            LIGHT_CHROME_COLORREF
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&caption_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );

        let border_color = if dark {
            DARK_BORDER_COLORREF
        } else {
            LIGHT_BORDER_COLORREF
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&border_color as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn init_webview2(
    hwnd: HWND,
    profile_dir: &Path,
    url: &str,
) -> Result<WindowState, Box<dyn std::error::Error>> {
    let user_data_w = to_wide_null(&profile_dir.to_string_lossy());

    let environment = {
        let env_slot: Rc<RefCell<Option<webview2_com::Result<_>>>> = Rc::new(RefCell::new(None));
        let slot_cb = env_slot.clone();
        CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                CreateCoreWebView2EnvironmentWithOptions(
                    PCWSTR::null(),
                    PCWSTR(user_data_w.as_ptr()),
                    None,
                    &handler,
                )
                .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |error_code, environment| {
                let res = error_code.map_err(webview2_com::Error::WindowsError).and_then(|()| {
                    environment.ok_or_else(|| {
                        webview2_com::Error::WindowsError(windows::core::Error::from(E_POINTER))
                    })
                });
                *slot_cb.borrow_mut() = Some(res);
                Ok(())
            }),
        )?;
        env_slot
            .borrow_mut()
            .take()
            .ok_or("WebView2 environment callback did not produce a value")??
    };

    let controller = {
        let env = environment.clone();
        let ctrl_slot: Rc<RefCell<Option<webview2_com::Result<ICoreWebView2Controller>>>> =
            Rc::new(RefCell::new(None));
        let slot_cb = ctrl_slot.clone();
        CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                env.CreateCoreWebView2Controller(hwnd, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |error_code, controller| {
                let res = error_code.map_err(webview2_com::Error::WindowsError).and_then(|()| {
                    controller.ok_or_else(|| {
                        webview2_com::Error::WindowsError(windows::core::Error::from(E_POINTER))
                    })
                });
                *slot_cb.borrow_mut() = Some(res);
                Ok(())
            }),
        )?;
        ctrl_slot
            .borrow_mut()
            .take()
            .ok_or("WebView2 controller callback did not produce a value")??
    };

    set_controller_bg_color(&controller, true);

    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rect);
        controller.SetBounds(rect)?;
        controller.SetIsVisible(true)?;
    }

    let webview = unsafe { controller.CoreWebView2()? };

    unsafe {
        let settings = webview.Settings()?;
        let _ = settings.SetIsStatusBarEnabled(false);
        let _ = settings.SetAreDefaultContextMenusEnabled(false);
        let _ = settings.SetIsZoomControlEnabled(false);
        if let Ok(settings6) = settings.cast::<ICoreWebView2Settings6>() {
            let _ = settings6.SetIsSwipeNavigationEnabled(false);
        }
        let devtools_on =
            cfg!(debug_assertions) || std::env::var_os("MORALINK_DEVTOOLS").is_some();
        let _ = settings.SetAreDevToolsEnabled(devtools_on);
    }

    // Intercept Chromium browser accelerators (F5, Ctrl+R/P/S, Alt+Left/Right, Zoom, Browser Back/Forward)
    // so WebView2 never wipes live SSH/DB/ACP sessions via full-page reload or native history navigation,
    // while keeping DOM/xterm shortcuts working normally.
    let wv_accel = webview.clone();
    unsafe {
        let mut token = 0i64;
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut vk = 0u32;
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                let _ = args.VirtualKey(&mut vk);
                let _ = args.KeyEventKind(&mut kind);
                let is_down = kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    || kind == COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN;
                let ctrl = GetAsyncKeyState(0x11) < 0;
                let alt = GetAsyncKeyState(0x12) < 0;
                let shift = GetAsyncKeyState(0x10) < 0;

                if vk == 0xA6 || vk == 0xA7 {
                    let _ = args.SetHandled(true);
                    if is_down {
                        notify_js_str(
                            &wv_accel,
                            "_onNavKey",
                            if vk == 0xA6 { "back" } else { "forward" },
                        );
                    }
                    return Ok(());
                }

                let block_browser_accel = vk == 0xA8
                    || vk == 0x74
                    || (ctrl && !alt && !shift && matches!(vk, 0x52 | 0x50 | 0x53))
                    || (alt && !ctrl && !shift && matches!(vk, 0x25 | 0x27))
                    || (ctrl && !alt && matches!(vk, 0xBB | 0xBD | 0x6B | 0x6D | 0x30 | 0x60));
                if block_browser_accel {
                    if let Ok(args2) = args.cast::<ICoreWebView2AcceleratorKeyPressedEventArgs2>() {
                        let _ = args2.SetIsBrowserAcceleratorKeyEnabled(false);
                    } else if vk == 0xA8 || (vk == 0x74 && !ctrl && !alt) {
                        let _ = args.SetHandled(true);
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
    }

    // Install synchronous JS native window bridge before navigating so React sees it at boot.
    let bridge_js_w = to_wide_null(NATIVE_WINDOW_INIT_SCRIPT);
    {
        let wv = webview.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let _ = AddScriptToExecuteOnDocumentCreatedCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                wv.AddScriptToExecuteOnDocumentCreated(
                    PCWSTR(bridge_js_w.as_ptr()),
                    &handler,
                )
                .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |_err, _id| {
                let _ = done_tx.send(());
                Ok(())
            }),
        );
        let _ = done_rx.try_recv();
    }

    // IPC messages from frontend titlebar / controls -> Win32 HWND actions.
    let ctrl_ipc = controller.clone();
    let wv_ipc = webview.clone();
    unsafe {
        let mut token = 0i64;
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                if let Some(raw_msg) = read_web_message_string(&args)
                    && let Ok(parsed) = serde_json::from_str::<NativeIpcMessage>(&raw_msg)
                {
                    handle_ipc_command(hwnd, &ctrl_ipc, &wv_ipc, parsed);
                }
                Ok(())
            })),
            &mut token,
        )?;
    }

    // External URL popups open in OS default browser; loopback URLs stay inside WebView2.
    unsafe {
        let mut token = 0i64;
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut uri_pwstr = PWSTR(ptr::null_mut());
                if args.Uri(&mut uri_pwstr).is_ok() {
                    let uri_holder = CoTaskMemPWSTR::from(uri_pwstr);
                    let uri_str = string_from_pcwstr(uri_holder.as_ref().as_pcwstr());
                    if !is_loopback_http_url(&uri_str) {
                        let _ = args.SetHandled(true);
                        if uri_str.starts_with("http://") || uri_str.starts_with("https://") {
                            let uri_w = to_wide_null(&uri_str);
                            let _ = ShellExecuteW(
                                Some(hwnd),
                                w!("open"),
                                PCWSTR(uri_w.as_ptr()),
                                PCWSTR::null(),
                                PCWSTR::null(),
                                SW_SHOWNORMAL,
                            );
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
    }

    // Allow window.close() from WebView2 content to close the Win32 host cleanly.
    unsafe {
        let mut token = 0i64;
        webview.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_sender, _args| {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                Ok(())
            })),
            &mut token,
        )?;
    }

    let url_w = to_wide_null(url);
    unsafe {
        webview.Navigate(PCWSTR(url_w.as_ptr()))?;
    }

    info!(%url, "opened native frameless MoraLink WebView2 window");

    Ok(WindowState {
        controller,
        webview,
        last_maximized: unsafe { IsZoomed(hwnd).as_bool() },
        last_focused: true,
    })
}

fn read_web_message_string(
    args: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2WebMessageReceivedEventArgs,
) -> Option<String> {
    unsafe {
        let mut str_pwstr = PWSTR(ptr::null_mut());
        if args.TryGetWebMessageAsString(&mut str_pwstr).is_ok() {
            let holder = CoTaskMemPWSTR::from(str_pwstr);
            let s = string_from_pcwstr(holder.as_ref().as_pcwstr());
            if !s.is_empty() {
                return Some(s);
            }
        }
        let mut json_pwstr = PWSTR(ptr::null_mut());
        if args.WebMessageAsJson(&mut json_pwstr).is_ok() {
            let holder = CoTaskMemPWSTR::from(json_pwstr);
            let raw = string_from_pcwstr(holder.as_ref().as_pcwstr());
            if !raw.is_empty() {
                if let Ok(serde_json::Value::String(inner)) = serde_json::from_str(&raw) {
                    return Some(inner);
                }
                return Some(raw);
            }
        }
    }
    None
}

fn is_loopback_http_url(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
        || lower.starts_with("http://[::1]")
}

fn set_controller_bg_color(controller: &ICoreWebView2Controller, dark: bool) {
    if let Ok(ctrl2) = controller.cast::<ICoreWebView2Controller2>() {
        let color = if dark {
            COREWEBVIEW2_COLOR {
                A: 255,
                R: 0x12,
                G: 0x14,
                B: 0x17,
            }
        } else {
            COREWEBVIEW2_COLOR {
                A: 255,
                R: 0xF1,
                G: 0xF2,
                B: 0xF4,
            }
        };
        unsafe {
            let _ = ctrl2.SetDefaultBackgroundColor(color);
        }
    }
}

fn handle_ipc_command(
    hwnd: HWND,
    controller: &ICoreWebView2Controller,
    webview: &ICoreWebView2,
    msg: NativeIpcMessage,
) {
    match msg.cmd.as_str() {
        "drag" => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_DRAG, WPARAM(0), LPARAM(0));
        },
        "resize" => {
            let ht = match msg.dir.as_deref().unwrap_or("") {
                "nw" => HTTOPLEFT as usize,
                "ne" => HTTOPRIGHT as usize,
                _ => HTTOP as usize,
            };
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_RESIZE, WPARAM(ht), LPARAM(0));
            }
        }
        "minimize" => unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        },
        "toggle_maximize" => unsafe {
            if IsZoomed(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
        },
        "close" => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        "set_theme" => {
            let dark = !matches!(msg.mode.as_deref(), Some("light"));
            apply_frameless_dwm(hwnd, dark);
            set_controller_bg_color(controller, dark);
        }
        "sync_state" => unsafe {
            let zoomed = IsZoomed(hwnd).as_bool();
            let focused = GetForegroundWindow() == hwnd;
            notify_js_bool(webview, "_setMaximized", zoomed);
            notify_js_bool(webview, "_setFocused", focused);
        },
        _ => {}
    }
}

fn notify_js_bool(webview: &ICoreWebView2, method: &str, value: bool) {
    let script = format!("window.__MORALINK_NATIVE_WINDOW__?.{method}?.({value});");
    let script_w = to_wide_null(&script);
    unsafe {
        let _ = webview.ExecuteScript(PCWSTR(script_w.as_ptr()), None);
    }
}

fn notify_js_str(webview: &ICoreWebView2, method: &str, value: &str) {
    let encoded = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!("window.__MORALINK_NATIVE_WINDOW__?.{method}?.({encoded});");
    let script_w = to_wide_null(&script);
    unsafe {
        let _ = webview.ExecuteScript(PCWSTR(script_w.as_ptr()), None);
    }
}

unsafe fn begin_nc_drag(hwnd: HWND, ht: WPARAM) -> LRESULT {
    unsafe {
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 {
            return LRESULT(0);
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let lp =
            LPARAM((((pt.y as i16 as u16 as u32) << 16) | (pt.x as i16 as u16 as u32)) as isize);
        let _ = ReleaseCapture();
        DefWindowProcW(hwnd, WM_NCLBUTTONDOWN, ht, lp)
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCALCSIZE if wparam.0 != 0 => unsafe {
            let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
            let orig_top = params.rgrc[0].top;
            let _ = DefWindowProcW(hwnd, msg, wparam, lparam);
            if IsZoomed(hwnd).as_bool() {
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(monitor, &mut mi).as_bool() {
                    params.rgrc[0] = mi.rcWork;
                    // Leave a 1px bottom margin when the taskbar is auto-hidden so edge hover still reveals it.
                    if mi.rcWork == mi.rcMonitor && params.rgrc[0].bottom > params.rgrc[0].top {
                        params.rgrc[0].bottom -= 1;
                    }
                } else {
                    params.rgrc[0].top = orig_top;
                }
            } else {
                // Removing only the top OS titlebar preserves Win11 rounded corners,
                // DWM shadow, and invisible left/right/bottom resize handles.
                params.rgrc[0].top = orig_top;
            }
            LRESULT(0)
        },
        WM_GETMINMAXINFO => unsafe {
            let dpi = GetDpiForWindow(hwnd).max(96) as i32;
            let info = &mut *(lparam.0 as *mut MINMAXINFO);
            info.ptMinTrackSize.x = (920 * dpi) / 96;
            info.ptMinTrackSize.y = (600 * dpi) / 96;
            LRESULT(0)
        },
        WM_SIZE => unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
            if let Some(st) = ptr.as_mut() {
                let mut rect = RECT::default();
                let _ = GetClientRect(hwnd, &mut rect);
                let _ = st.controller.SetBounds(rect);
                let zoomed = IsZoomed(hwnd).as_bool();
                if zoomed != st.last_maximized {
                    st.last_maximized = zoomed;
                    notify_js_bool(&st.webview, "_setMaximized", zoomed);
                }
            }
            LRESULT(0)
        },
        WM_ACTIVATE => unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
            if let Some(st) = ptr.as_mut() {
                let focused = (wparam.0 & 0xFFFF) != 0;
                if focused != st.last_focused {
                    st.last_focused = focused;
                    notify_js_bool(&st.webview, "_setFocused", focused);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        },
        WM_SETFOCUS => unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
            if let Some(st) = ptr.as_ref() {
                let _ = st
                    .controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            }
            LRESULT(0)
        },
        WM_DPICHANGED => unsafe {
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            LRESULT(0)
        },
        WM_COPYDATA => unsafe {
            let cds = &*(lparam.0 as *const COPYDATASTRUCT);
            if cds.dwData == COPYDATA_NAVIGATE_URL
                && !cds.lpData.is_null()
                && cds.cbData > 0
                && cds.cbData < 8192
            {
                let slice =
                    std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                if let Ok(url) = std::str::from_utf8(slice) {
                    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
                    if let Some(st) = ptr.as_ref() {
                        let encoded =
                            serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
                        let script = format!(
                            "if (!(window.__MORALINK_NATIVE_WINDOW__?._handleDeepLink?.({encoded}))) {{ window.location.assign({encoded}); }}"
                        );
                        let script_w = to_wide_null(&script);
                        let _ = st.webview.ExecuteScript(PCWSTR(script_w.as_ptr()), None);
                    }
                }
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        },
        WM_APP_DRAG => unsafe { begin_nc_drag(hwnd, WPARAM(HTCAPTION as usize)) },
        WM_APP_RESIZE => unsafe { begin_nc_drag(hwnd, wparam) },
        WM_DESTROY => unsafe {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut WindowState;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
            PostQuitMessage(0);
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn launch_app_browser_fallback(url: &str, state_dir: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let profile_dir = state_dir.join("web-profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    if let Some(browser) = find_windows_app_browser() {
        let mut cmd = Command::new(&browser);
        cmd.arg(format!("--app={url}"))
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--disable-extensions")
            .arg("--window-size=1320,840")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if cmd.spawn().is_ok() {
            return;
        }
    }
    let _ = Command::new("cmd")
        .args(["/C", "start", "", url])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn find_windows_app_browser() -> Option<PathBuf> {
    let pf86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let mut candidates = Vec::new();
    for base in [&pf86, &pf, &local].into_iter().flatten() {
        candidates.push(base.join("Microsoft/Edge/Application/msedge.exe"));
        candidates.push(base.join("Google/Chrome/Application/chrome.exe"));
        candidates.push(base.join("BraveSoftware/Brave-Browser/Application/brave.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

const NATIVE_WINDOW_INIT_SCRIPT: &str = r#"(function(){
  if (window.__MORALINK_NATIVE_WINDOW__) return;
  let maximized = false;
  let focused = true;
  const listeners = new Set();
  const navListeners = new Set();
  const deepLinkListeners = new Set();
  function emit() {
    for (const fn of listeners) {
      try { fn({ maximized, focused }); } catch (_) {}
    }
  }
  function post(payload) {
    try {
      window.chrome?.webview?.postMessage(JSON.stringify(payload));
    } catch (_) {}
  }
  window.__MORALINK_NATIVE_WINDOW__ = {
    platform: 'windows',
    frameless: true,
    isMaximized: () => maximized,
    isFocused: () => focused,
    startDrag: () => post({ cmd: 'drag' }),
    startResize: (dir) => post({ cmd: 'resize', dir }),
    minimize: () => post({ cmd: 'minimize' }),
    toggleMaximize: () => post({ cmd: 'toggle_maximize' }),
    close: () => post({ cmd: 'close' }),
    setTheme: (mode) => post({ cmd: 'set_theme', mode }),
    subscribe: (fn) => {
      listeners.add(fn);
      try { fn({ maximized, focused }); } catch (_) {}
      return () => { listeners.delete(fn); };
    },
    onNavKey: (fn) => {
      navListeners.add(fn);
      return () => { navListeners.delete(fn); };
    },
    onDeepLink: (fn) => {
      deepLinkListeners.add(fn);
      return () => { deepLinkListeners.delete(fn); };
    },
    _onNavKey: (dir) => {
      for (const fn of navListeners) {
        try { fn(dir); } catch (_) {}
      }
    },
    _handleDeepLink: (url) => {
      if (deepLinkListeners.size === 0) return false;
      let handled = false;
      for (const fn of deepLinkListeners) {
        try {
          if (fn(url) !== false) handled = true;
        } catch (_) {}
      }
      return handled;
    },
    _setMaximized: (v) => {
      maximized = Boolean(v);
      emit();
    },
    _setFocused: (v) => {
      focused = Boolean(v);
      emit();
    },
  };
  post({ cmd: 'sync_state' });
})();"#;

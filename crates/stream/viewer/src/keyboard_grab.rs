//! OS-level keyboard shortcut inhibition & capture across Linux (Wayland/X11) and Windows.

use winit::event_loop::EventLoopProxy;
use winit::keyboard::KeyCode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GrabbedKeyEvent {
    pub code: KeyCode,
    pub scan_code: u16,
    pub pressed: bool,
    pub repeat: bool,
}

pub(crate) struct KeyboardGrab {
    inner: BackendGrab,
}

impl KeyboardGrab {
    pub(crate) fn new(window: &winit::window::Window, proxy: Option<EventLoopProxy<()>>) -> Self {
        Self {
            inner: BackendGrab::new(window, proxy),
        }
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool) -> bool {
        self.inner.set_enabled(enabled)
    }

    pub(crate) fn drain_events(&mut self) -> Vec<GrabbedKeyEvent> {
        self.inner.drain_events()
    }
}

#[cfg(target_os = "linux")]
enum BackendGrab {
    Wayland(Box<wayland::WaylandInhibitGrab>),
    X11(x11::X11KeyboardGrab),
    Noop,
}

#[cfg(target_os = "linux")]
impl BackendGrab {
    fn new(window: &winit::window::Window, _proxy: Option<EventLoopProxy<()>>) -> Self {
        use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

        let Ok(dh) = window.display_handle() else {
            return Self::Noop;
        };
        let Ok(wh) = window.window_handle() else {
            return Self::Noop;
        };
        match (dh.as_raw(), wh.as_raw()) {
            (RawDisplayHandle::Wayland(w_dh), RawWindowHandle::Wayland(w_wh)) => {
                match wayland::WaylandInhibitGrab::new(w_dh.display.as_ptr(), w_wh.surface.as_ptr()) {
                    Ok(grab) => Self::Wayland(Box::new(grab)),
                    Err(err) => {
                        eprintln!("[input] wayland shortcuts-inhibit unavailable: {err}");
                        Self::Noop
                    }
                }
            }
            (RawDisplayHandle::Xlib(x_dh), RawWindowHandle::Xlib(x_wh)) => {
                if let Some(disp) = x_dh.display {
                    match x11::X11KeyboardGrab::new(disp.as_ptr(), x_wh.window) {
                        Ok(grab) => Self::X11(grab),
                        Err(err) => {
                            eprintln!("[input] X11 keyboard grab unavailable: {err}");
                            Self::Noop
                        }
                    }
                } else {
                    Self::Noop
                }
            }
            _ => Self::Noop,
        }
    }

    fn set_enabled(&mut self, enabled: bool) -> bool {
        match self {
            Self::Wayland(w) => w.set_enabled(enabled),
            Self::X11(x) => x.set_enabled(enabled),
            Self::Noop => false,
        }
    }

    fn drain_events(&mut self) -> Vec<GrabbedKeyEvent> {
        Vec::new()
    }
}

#[cfg(target_os = "linux")]
mod wayland {
    use std::ffi::c_void;

    use wayland_client::backend::{Backend, ObjectId};
    use wayland_client::protocol::{wl_registry, wl_seat, wl_surface};
    use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
    use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
        zwp_keyboard_shortcuts_inhibit_manager_v1, zwp_keyboard_shortcuts_inhibitor_v1,
    };

    #[derive(Default)]
    struct WaylandInhibitState {
        seat: Option<wl_seat::WlSeat>,
        manager: Option<zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1>,
        inhibitor: Option<zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1>,
        active: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for WaylandInhibitState {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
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
                if interface == wl_seat::WlSeat::interface().name && state.seat.is_none() {
                    state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                } else if interface
                    == zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1::interface().name
                    && state.manager.is_none()
                {
                    state.manager = Some(registry.bind::<zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
            }
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for WaylandInhibitState {
        fn event(
            _state: &mut Self,
            _proxy: &wl_seat::WlSeat,
            _event: wl_seat::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1, ()>
        for WaylandInhibitState
    {
        fn event(
            _state: &mut Self,
            _proxy: &zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
            _event: zwp_keyboard_shortcuts_inhibit_manager_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1, ()>
        for WaylandInhibitState
    {
        fn event(
            state: &mut Self,
            _proxy: &zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
            event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => {
                    state.active = true;
                }
                zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => {
                    state.active = false;
                }
                _ => {}
            }
        }
    }

    pub(super) struct WaylandInhibitGrab {
        conn: Connection,
        event_queue: EventQueue<WaylandInhibitState>,
        qh: QueueHandle<WaylandInhibitState>,
        surface: wl_surface::WlSurface,
        state: WaylandInhibitState,
    }

    impl WaylandInhibitGrab {
        pub(super) fn new(
            display_ptr: *mut c_void,
            surface_ptr: *mut c_void,
        ) -> Result<Self, String> {
            // Safety: caller guarantees `display_ptr` and `surface_ptr` belong to the active winit window,
            // and `KeyboardGrab` is explicitly dropped before `self.window` is dropped in `exiting()`.
            let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
            let conn = Connection::from_backend(backend);
            let surface_id = unsafe {
                ObjectId::from_ptr(wl_surface::WlSurface::interface(), surface_ptr.cast())
            }
            .map_err(|_| "invalid wl_surface handle".to_string())?;
            let surface = wl_surface::WlSurface::from_id(&conn, surface_id)
                .map_err(|_| "failed to wrap wl_surface".to_string())?;

            let mut event_queue = conn.new_event_queue();
            let qh = event_queue.handle();
            let display = conn.display();
            let _registry = display.get_registry(&qh, ());
            let mut state = WaylandInhibitState::default();
            event_queue
                .roundtrip(&mut state)
                .map_err(|e| format!("wayland roundtrip failed: {e}"))?;
            if state.manager.is_none() {
                return Err("compositor lacks zwp_keyboard_shortcuts_inhibit_manager_v1".into());
            }
            Ok(Self {
                conn,
                event_queue,
                qh,
                surface,
                state,
            })
        }

        pub(super) fn set_enabled(&mut self, enabled: bool) -> bool {
            let _ = self.event_queue.dispatch_pending(&mut self.state);
            if enabled {
                if self.state.inhibitor.is_some() {
                    return true;
                }
                let (Some(mgr), Some(seat)) = (&self.state.manager, &self.state.seat) else {
                    return false;
                };
                let inh = mgr.inhibit_shortcuts(&self.surface, seat, &self.qh, ());
                self.state.inhibitor = Some(inh);
                let _ = self.conn.flush();
                let _ = self.event_queue.dispatch_pending(&mut self.state);
                true
            } else {
                if let Some(inh) = self.state.inhibitor.take() {
                    inh.destroy();
                    let _ = self.conn.flush();
                    let _ = self.event_queue.dispatch_pending(&mut self.state);
                }
                self.state.active = false;
                false
            }
        }
    }

    impl Drop for WaylandInhibitGrab {
        fn drop(&mut self) {
            if let Some(inh) = self.state.inhibitor.take() {
                inh.destroy();
            }
            if let Some(mgr) = self.state.manager.take() {
                mgr.destroy();
            }
            let _ = self.conn.flush();
        }
    }
}

#[cfg(target_os = "linux")]
mod x11 {
    use std::ffi::{c_ulong, c_void};

    use x11_dl::xlib::{CurrentTime, Display, False, GrabModeAsync, Xlib};

    pub(super) struct X11KeyboardGrab {
        xlib: Xlib,
        display: *mut Display,
        window: c_ulong,
        grabbed: bool,
    }

    impl X11KeyboardGrab {
        pub(super) fn new(display_ptr: *mut c_void, window: c_ulong) -> Result<Self, String> {
            let xlib = Xlib::open().map_err(|e| format!("libX11 open failed: {e}"))?;
            Ok(Self {
                xlib,
                display: display_ptr.cast(),
                window,
                grabbed: false,
            })
        }

        pub(super) fn set_enabled(&mut self, enabled: bool) -> bool {
            if enabled {
                if self.grabbed {
                    return true;
                }
                let rc = unsafe {
                    (self.xlib.XGrabKeyboard)(
                        self.display,
                        self.window,
                        False,
                        GrabModeAsync,
                        GrabModeAsync,
                        CurrentTime,
                    )
                };
                unsafe {
                    (self.xlib.XFlush)(self.display);
                }
                self.grabbed = rc == 0;
                self.grabbed
            } else {
                if self.grabbed {
                    unsafe {
                        (self.xlib.XUngrabKeyboard)(self.display, CurrentTime);
                        (self.xlib.XFlush)(self.display);
                    }
                    self.grabbed = false;
                }
                false
            }
        }
    }

    impl Drop for X11KeyboardGrab {
        fn drop(&mut self) {
            let _ = self.set_enabled(false);
        }
    }
}

#[cfg(windows)]
enum BackendGrab {
    Win32(win32::Win32KeyboardGrab),
    Noop,
}

#[cfg(windows)]
impl BackendGrab {
    fn new(window: &winit::window::Window, proxy: Option<EventLoopProxy<()>>) -> Self {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let Ok(wh) = window.window_handle() else {
            return Self::Noop;
        };
        let RawWindowHandle::Win32(win_wh) = wh.as_raw() else {
            return Self::Noop;
        };
        match win32::Win32KeyboardGrab::new(win_wh.hwnd.get(), proxy) {
            Ok(grab) => Self::Win32(grab),
            Err(err) => {
                eprintln!("[input] Win32 WH_KEYBOARD_LL unavailable: {err}");
                Self::Noop
            }
        }
    }

    fn set_enabled(&mut self, enabled: bool) -> bool {
        match self {
            Self::Win32(w) => w.set_enabled(enabled),
            Self::Noop => false,
        }
    }

    fn drain_events(&mut self) -> Vec<GrabbedKeyEvent> {
        match self {
            Self::Win32(w) => w.drain_events(),
            Self::Noop => Vec::new(),
        }
    }
}

#[cfg(windows)]
mod win32 {
    use std::collections::{HashSet, VecDeque};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{mpsc, Mutex, OnceLock};
    use std::thread::{self, JoinHandle};

    use windows_sys::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MapVirtualKeyW, MAPVK_VK_TO_VSC_EX, VK_CONTROL, VK_ESCAPE, VK_F4,
        VK_LWIN, VK_RWIN, VK_SPACE, VK_TAB,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetForegroundWindow, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
        UnhookWindowsHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_EXTENDED,
        LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
        WM_SYSKEYUP,
    };
    use winit::event_loop::EventLoopProxy;
    use winit::keyboard::KeyCode;

    use super::GrabbedKeyEvent;

    static HOOK_ENABLED: AtomicBool = AtomicBool::new(false);
    static HOOK_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
    static HOOK_STATE: OnceLock<Mutex<WinHookState>> = OnceLock::new();

    #[derive(Default)]
    struct WinHookState {
        win_held: HashSet<u32>,
        swallowed_vks: HashSet<u32>,
        events: VecDeque<GrabbedKeyEvent>,
        proxy: Option<EventLoopProxy<()>>,
    }

    fn hook_state() -> &'static Mutex<WinHookState> {
        HOOK_STATE.get_or_init(|| Mutex::new(WinHookState::default()))
    }

    pub(super) struct Win32KeyboardGrab {
        thread_id: u32,
        thread: Option<JoinHandle<()>>,
    }

    impl Win32KeyboardGrab {
        pub(super) fn new(hwnd: isize, proxy: Option<EventLoopProxy<()>>) -> Result<Self, String> {
            HOOK_ENABLED.store(false, Ordering::Release);
            HOOK_TARGET_HWND.store(hwnd, Ordering::Release);
            {
                let mut st = hook_state().lock().unwrap();
                st.win_held.clear();
                st.swallowed_vks.clear();
                st.events.clear();
                st.proxy = proxy;
            }

            let (tx, rx) = mpsc::channel::<Result<u32, String>>();
            let handle = thread::Builder::new()
                .name("win-kbd-hook".into())
                .spawn(move || unsafe {
                    let tid = GetCurrentThreadId();
                    let hhook = SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(ll_keyboard_proc),
                        ptr::null_mut() as HINSTANCE,
                        0,
                    );
                    if hhook.is_null() {
                        let _ = tx.send(Err("SetWindowsHookExW(WH_KEYBOARD_LL) failed".into()));
                        return;
                    }
                    let _ = tx.send(Ok(tid));
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {}
                    let _ = UnhookWindowsHookEx(hhook);
                })
                .map_err(|e| format!("failed to spawn hook thread: {e}"))?;

            let tid = rx
                .recv()
                .map_err(|_| "hook thread exited before initialization".to_string())??;
            Ok(Self {
                thread_id: tid,
                thread: Some(handle),
            })
        }

        pub(super) fn set_enabled(&mut self, enabled: bool) -> bool {
            HOOK_ENABLED.store(enabled, Ordering::Release);
            if !enabled {
                let mut st = hook_state().lock().unwrap();
                st.win_held.clear();
            }
            enabled
        }

        pub(super) fn drain_events(&mut self) -> Vec<GrabbedKeyEvent> {
            let mut st = hook_state().lock().unwrap();
            st.events.drain(..).collect()
        }
    }

    impl Drop for Win32KeyboardGrab {
        fn drop(&mut self) {
            HOOK_ENABLED.store(false, Ordering::Release);
            HOOK_TARGET_HWND.store(0, Ordering::Release);
            {
                let mut st = hook_state().lock().unwrap();
                st.win_held.clear();
                st.swallowed_vks.clear();
                st.events.clear();
                st.proxy = None;
            }
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }

    unsafe extern "system" fn ll_keyboard_proc(
        n_code: i32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        if n_code != HC_ACTION as i32 || l_param == 0 {
            return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
        }
        let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
        if (kb.flags & LLKHF_INJECTED) != 0 {
            return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
        }
        let msg = w_param as u32;
        let pressed = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let released = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if !pressed && !released {
            return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
        }

        let vk = kb.vkCode;
        let enabled = HOOK_ENABLED.load(Ordering::Acquire);
        let target_hwnd = HOOK_TARGET_HWND.load(Ordering::Acquire);
        let is_fg = target_hwnd != 0 && (GetForegroundWindow() as isize) == target_hwnd;

        let mut st = hook_state().lock().unwrap();
        if !is_fg {
            st.win_held.clear();
        }

        if released && st.swallowed_vks.remove(&vk) {
            st.win_held.remove(&vk);
            if enabled && is_fg {
                if let Some((code, scan_code)) = vk_to_keycode_and_scancode(kb) {
                    st.events.push_back(GrabbedKeyEvent {
                        code,
                        scan_code,
                        pressed: false,
                        repeat: false,
                    });
                    if let Some(proxy) = &st.proxy {
                        let _ = proxy.send_event(());
                    }
                }
            }
            return 1;
        }

        if !enabled || !is_fg {
            return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
        }

        let is_win = vk == u32::from(VK_LWIN) || vk == u32::from(VK_RWIN);
        let alt_down = (kb.flags & LLKHF_ALTDOWN) != 0;
        let ctrl_down = GetAsyncKeyState(i32::from(VK_CONTROL)) < 0;
        let should_intercept = is_win
            || !st.win_held.is_empty()
            || (alt_down
                && (vk == u32::from(VK_TAB)
                    || vk == u32::from(VK_ESCAPE)
                    || vk == u32::from(VK_F4)
                    || vk == u32::from(VK_SPACE)))
            || (ctrl_down && vk == u32::from(VK_ESCAPE));

        if !should_intercept {
            return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
        }

        let Some((code, scan_code)) = vk_to_keycode_and_scancode(kb) else {
            return CallNextHookEx(ptr::null_mut(), n_code, w_param, l_param);
        };

        if pressed {
            if is_win {
                st.win_held.insert(vk);
            }
            let repeat = !st.swallowed_vks.insert(vk);
            st.events.push_back(GrabbedKeyEvent {
                code,
                scan_code,
                pressed: true,
                repeat,
            });
            if let Some(proxy) = &st.proxy {
                let _ = proxy.send_event(());
            }
        }
        1
    }

    fn vk_to_keycode_and_scancode(kb: &KBDLLHOOKSTRUCT) -> Option<(KeyCode, u16)> {
        let vk = kb.vkCode;
        match vk as u16 {
            VK_LWIN => return Some((KeyCode::SuperLeft, 0xe05b)),
            VK_RWIN => return Some((KeyCode::SuperRight, 0xe05c)),
            VK_TAB => return Some((KeyCode::Tab, 0x000f)),
            VK_ESCAPE => return Some((KeyCode::Escape, 0x0001)),
            VK_F4 => return Some((KeyCode::F4, 0x003e)),
            VK_SPACE => return Some((KeyCode::Space, 0x0039)),
            _ => {}
        }

        let extended = (kb.flags & LLKHF_EXTENDED) != 0;
        let hw_sc = (kb.scanCode & 0xff) as u16;
        let scan_code = if hw_sc != 0 {
            if extended {
                0xe000 | hw_sc
            } else {
                hw_sc
            }
        } else {
            let mapped = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
            let low = (mapped & 0xff) as u16;
            if low == 0 {
                return None;
            }
            if ((mapped >> 8) & 0xff) == 0xe0 {
                0xe000 | low
            } else {
                low
            }
        };

        let code = scancode_to_keycode(scan_code).unwrap_or(match vk {
            0x41 => KeyCode::KeyA,
            0x42 => KeyCode::KeyB,
            0x43 => KeyCode::KeyC,
            0x44 => KeyCode::KeyD,
            0x45 => KeyCode::KeyE,
            0x46 => KeyCode::KeyF,
            0x47 => KeyCode::KeyG,
            0x48 => KeyCode::KeyH,
            0x49 => KeyCode::KeyI,
            0x4A => KeyCode::KeyJ,
            0x4B => KeyCode::KeyK,
            0x4C => KeyCode::KeyL,
            0x4D => KeyCode::KeyM,
            0x4E => KeyCode::KeyN,
            0x4F => KeyCode::KeyO,
            0x50 => KeyCode::KeyP,
            0x51 => KeyCode::KeyQ,
            0x52 => KeyCode::KeyR,
            0x53 => KeyCode::KeyS,
            0x54 => KeyCode::KeyT,
            0x55 => KeyCode::KeyU,
            0x56 => KeyCode::KeyV,
            0x57 => KeyCode::KeyW,
            0x58 => KeyCode::KeyX,
            0x59 => KeyCode::KeyY,
            0x5A => KeyCode::KeyZ,
            _ => KeyCode::F12,
        });
        Some((code, scan_code))
    }

    fn scancode_to_keycode(sc: u16) -> Option<KeyCode> {
        use KeyCode::*;
        Some(match sc {
            0x0001 => Escape,
            0x0002 => Digit1,
            0x0003 => Digit2,
            0x0004 => Digit3,
            0x0005 => Digit4,
            0x0006 => Digit5,
            0x0007 => Digit6,
            0x0008 => Digit7,
            0x0009 => Digit8,
            0x000a => Digit9,
            0x000b => Digit0,
            0x000c => Minus,
            0x000d => Equal,
            0x000e => Backspace,
            0x000f => Tab,
            0x0010 => KeyQ,
            0x0011 => KeyW,
            0x0012 => KeyE,
            0x0013 => KeyR,
            0x0014 => KeyT,
            0x0015 => KeyY,
            0x0016 => KeyU,
            0x0017 => KeyI,
            0x0018 => KeyO,
            0x0019 => KeyP,
            0x001a => BracketLeft,
            0x001b => BracketRight,
            0x001c => Enter,
            0x001d => ControlLeft,
            0x001e => KeyA,
            0x001f => KeyS,
            0x0020 => KeyD,
            0x0021 => KeyF,
            0x0022 => KeyG,
            0x0023 => KeyH,
            0x0024 => KeyJ,
            0x0025 => KeyK,
            0x0026 => KeyL,
            0x0027 => Semicolon,
            0x0028 => Quote,
            0x0029 => Backquote,
            0x002a => ShiftLeft,
            0x002b => Backslash,
            0x002c => KeyZ,
            0x002d => KeyX,
            0x002e => KeyC,
            0x002f => KeyV,
            0x0030 => KeyB,
            0x0031 => KeyN,
            0x0032 => KeyM,
            0x0033 => Comma,
            0x0034 => Period,
            0x0035 => Slash,
            0x0036 => ShiftRight,
            0x0037 => NumpadMultiply,
            0x0038 => AltLeft,
            0x0039 => Space,
            0x003a => CapsLock,
            0x003b => F1,
            0x003c => F2,
            0x003d => F3,
            0x003e => F4,
            0x003f => F5,
            0x0040 => F6,
            0x0041 => F7,
            0x0042 => F8,
            0x0043 => F9,
            0x0044 => F10,
            0x0045 => NumLock,
            0x0046 => ScrollLock,
            0x0047 => Numpad7,
            0x0048 => Numpad8,
            0x0049 => Numpad9,
            0x004a => NumpadSubtract,
            0x004b => Numpad4,
            0x004c => Numpad5,
            0x004d => Numpad6,
            0x004e => NumpadAdd,
            0x004f => Numpad1,
            0x0050 => Numpad2,
            0x0051 => Numpad3,
            0x0052 => Numpad0,
            0x0053 => NumpadDecimal,
            0x0056 => IntlBackslash,
            0x0057 => F11,
            0x0058 => F12,
            0xe01d => ControlRight,
            0xe038 => AltRight,
            0xe01c => NumpadEnter,
            0xe035 => NumpadDivide,
            0xe052 => Insert,
            0xe053 => Delete,
            0xe047 => Home,
            0xe04f => End,
            0xe049 => PageUp,
            0xe051 => PageDown,
            0xe048 => ArrowUp,
            0xe04b => ArrowLeft,
            0xe050 => ArrowDown,
            0xe04d => ArrowRight,
            0xe05b => SuperLeft,
            0xe05c => SuperRight,
            0xe05d => ContextMenu,
            0xe037 => PrintScreen,
            _ => return None,
        })
    }
}

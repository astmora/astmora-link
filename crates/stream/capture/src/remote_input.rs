//! Linux 远程键鼠输入注入：优先通过 Wayland `zwlr_virtual_pointer_v1`（按显示器映射）+ `/dev/uinput` 键盘注入，
//! 若合成器未提供虚拟指针协议则回退 `/dev/uinput` 指针。

use anyhow::{anyhow, Context, Result};
use std::collections::HashSet;
use std::os::fd::RawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_pointer;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
};
use wire::input::{InputEvent, MouseButton};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

const SYN_REPORT: u16 = 0x00;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_SIDE: u16 = 0x113;
const BTN_EXTRA: u16 = 0x114;

const BUS_VIRTUAL: u16 = 0x06;
const UINPUT_BASE: u8 = b'U';

const fn io(ty: u8, nr: u8) -> libc::Ioctl {
    (((ty as u32) << 8) | (nr as u32)) as libc::Ioctl
}

const fn iow<T>(ty: u8, nr: u8) -> libc::Ioctl {
    ((1u32 << 30)
        | ((std::mem::size_of::<T>() as u32) << 16)
        | ((ty as u32) << 8)
        | (nr as u32)) as libc::Ioctl
}

const UI_DEV_CREATE: libc::Ioctl = io(UINPUT_BASE, 1);
const UI_DEV_DESTROY: libc::Ioctl = io(UINPUT_BASE, 2);
const UI_DEV_SETUP: libc::Ioctl = iow::<libc::uinput_setup>(UINPUT_BASE, 3);
const UI_ABS_SETUP: libc::Ioctl = iow::<libc::uinput_abs_setup>(UINPUT_BASE, 4);
const UI_SET_EVBIT: libc::Ioctl = iow::<libc::c_int>(UINPUT_BASE, 100);
const UI_SET_KEYBIT: libc::Ioctl = iow::<libc::c_int>(UINPUT_BASE, 101);
const UI_SET_RELBIT: libc::Ioctl = iow::<libc::c_int>(UINPUT_BASE, 102);
const UI_SET_ABSBIT: libc::Ioctl = iow::<libc::c_int>(UINPUT_BASE, 103);

/// 将协议层 IBM Set-1 扫描码映射为 Linux evdev 键码。
pub(crate) fn set1_to_evdev(scan_code: u16) -> Option<u16> {
    if (scan_code & 0xff00) == 0 {
        return match scan_code {
            0x0001..=0x0053 | 0x0056..=0x0058 => Some(scan_code),
            _ => None,
        };
    }
    match scan_code {
        0xe01c => Some(96),  // KEY_KPENTER
        0xe01d => Some(97),  // KEY_RIGHTCTRL
        0xe035 => Some(98),  // KEY_KPSLASH
        0xe037 => Some(99),  // KEY_SYSRQ
        0xe038 => Some(100), // KEY_RIGHTALT
        0xe047 => Some(102), // KEY_HOME
        0xe048 => Some(103), // KEY_UP
        0xe049 => Some(104), // KEY_PAGEUP
        0xe04b => Some(105), // KEY_LEFT
        0xe04d => Some(106), // KEY_RIGHT
        0xe04f => Some(107), // KEY_END
        0xe050 => Some(108), // KEY_DOWN
        0xe051 => Some(109), // KEY_PAGEDOWN
        0xe052 => Some(110), // KEY_INSERT
        0xe053 => Some(111), // KEY_DELETE
        0xe05b => Some(125), // KEY_LEFTMETA
        0xe05c => Some(126), // KEY_RIGHTMETA
        0xe05d => Some(127), // KEY_COMPOSE
        _ => None,
    }
}

fn mouse_button_to_evdev(button: MouseButton) -> u16 {
    match button {
        MouseButton::Left => BTN_LEFT,
        MouseButton::Right => BTN_RIGHT,
        MouseButton::Middle => BTN_MIDDLE,
        MouseButton::Back => BTN_SIDE,
        MouseButton::Forward => BTN_EXTRA,
    }
}

struct UinputDevice {
    fd: RawFd,
}

impl UinputDevice {
    fn open_keyboard() -> Result<Self> {
        let fd = open_uinput_fd()?;
        let dev = Self { fd };
        dev.set_evbit(EV_SYN)?;
        dev.set_evbit(EV_KEY)?;
        for code in 1..=248 {
            dev.set_keybit(code)?;
        }
        dev.dev_setup("MoraDesk Virtual Keyboard", 0x4B42)?;
        dev.create()?;
        std::thread::sleep(Duration::from_millis(45));
        Ok(dev)
    }

    fn open_abs_pointer() -> Result<Self> {
        let fd = open_uinput_fd()?;
        let dev = Self { fd };
        dev.set_evbit(EV_SYN)?;
        dev.set_evbit(EV_KEY)?;
        for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA] {
            dev.set_keybit(btn)?;
        }
        // Keep absolute pointer strictly free of REL_X/REL_Y so libinput maps EV_ABS 1:1 on Wayland.
        dev.set_evbit(EV_REL)?;
        dev.set_relbit(REL_WHEEL)?;
        dev.set_evbit(EV_ABS)?;
        dev.set_absbit(ABS_X)?;
        dev.set_absbit(ABS_Y)?;
        dev.abs_setup(ABS_X, 0, 65535)?;
        dev.abs_setup(ABS_Y, 0, 65535)?;
        dev.dev_setup("MoraDesk Virtual Abs Pointer", 0x5054)?;
        dev.create()?;
        std::thread::sleep(Duration::from_millis(45));
        Ok(dev)
    }

    fn open_rel_pointer() -> Result<Self> {
        let fd = open_uinput_fd()?;
        let dev = Self { fd };
        dev.set_evbit(EV_SYN)?;
        dev.set_evbit(EV_KEY)?;
        for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA] {
            dev.set_keybit(btn)?;
        }
        dev.set_evbit(EV_REL)?;
        dev.set_relbit(REL_X)?;
        dev.set_relbit(REL_Y)?;
        dev.set_relbit(REL_WHEEL)?;
        dev.dev_setup("MoraDesk Virtual Rel Pointer", 0x5055)?;
        dev.create()?;
        std::thread::sleep(Duration::from_millis(45));
        Ok(dev)
    }

    fn set_evbit(&self, bit: u16) -> Result<()> {
        ioctl_int(self.fd, UI_SET_EVBIT, libc::c_int::from(bit), "UI_SET_EVBIT")
    }

    fn set_keybit(&self, bit: u16) -> Result<()> {
        ioctl_int(
            self.fd,
            UI_SET_KEYBIT,
            libc::c_int::from(bit),
            "UI_SET_KEYBIT",
        )
    }

    fn set_relbit(&self, bit: u16) -> Result<()> {
        ioctl_int(
            self.fd,
            UI_SET_RELBIT,
            libc::c_int::from(bit),
            "UI_SET_RELBIT",
        )
    }

    fn set_absbit(&self, bit: u16) -> Result<()> {
        ioctl_int(
            self.fd,
            UI_SET_ABSBIT,
            libc::c_int::from(bit),
            "UI_SET_ABSBIT",
        )
    }

    fn abs_setup(&self, code: u16, min: i32, max: i32) -> Result<()> {
        let setup = libc::uinput_abs_setup {
            code,
            absinfo: libc::input_absinfo {
                value: 0,
                minimum: min,
                maximum: max,
                fuzz: 0,
                flat: 0,
                resolution: 0,
            },
        };
        let rc = unsafe { libc::ioctl(self.fd, UI_ABS_SETUP, &setup) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error()).context("UI_ABS_SETUP");
        }
        Ok(())
    }

    fn dev_setup(&self, name: &str, product: u16) -> Result<()> {
        let mut setup = libc::uinput_setup {
            id: libc::input_id {
                bustype: BUS_VIRTUAL,
                vendor: 0x4D52,
                product,
                version: 1,
            },
            name: [0; 80],
            ff_effects_max: 0,
        };
        let bytes = name.as_bytes();
        let copy_len = bytes.len().min(setup.name.len() - 1);
        for (dst, &b) in setup.name[..copy_len].iter_mut().zip(&bytes[..copy_len]) {
            *dst = b as libc::c_char;
        }
        let rc = unsafe { libc::ioctl(self.fd, UI_DEV_SETUP, &setup) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error()).context("UI_DEV_SETUP");
        }
        Ok(())
    }

    fn create(&self) -> Result<()> {
        let rc = unsafe { libc::ioctl(self.fd, UI_DEV_CREATE) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error()).context("UI_DEV_CREATE");
        }
        Ok(())
    }

    fn emit(&self, type_: u16, code: u16, value: i32) -> Result<()> {
        self.write_raw(&[
            make_input_event(type_, code, value),
            make_input_event(EV_SYN, SYN_REPORT, 0),
        ])
    }

    fn emit_pair(&self, type_: u16, c1: u16, v1: i32, c2: u16, v2: i32) -> Result<()> {
        self.write_raw(&[
            make_input_event(type_, c1, v1),
            make_input_event(type_, c2, v2),
            make_input_event(EV_SYN, SYN_REPORT, 0),
        ])
    }

    fn write_raw(&self, events: &[libc::input_event]) -> Result<()> {
        let ptr = events.as_ptr() as *const libc::c_void;
        let len = std::mem::size_of_val(events);
        let written = unsafe { libc::write(self.fd, ptr, len) };
        if written < 0 {
            return Err(std::io::Error::last_os_error()).context("写入 uinput 事件失败");
        }
        anyhow::ensure!(written as usize == len, "uinput 写入不完整");
        Ok(())
    }
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        unsafe {
            let _ = libc::ioctl(self.fd, UI_DEV_DESTROY);
            libc::close(self.fd);
        }
    }
}

fn open_uinput_fd() -> Result<RawFd> {
    let path = c"/dev/uinput";
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error()).context("打开 /dev/uinput 失败");
    }
    Ok(fd)
}

fn ioctl_int(fd: RawFd, req: libc::Ioctl, val: libc::c_int, label: &'static str) -> Result<()> {
    let rc = unsafe { libc::ioctl(fd, req, val) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error()).context(label);
    }
    Ok(())
}

fn make_input_event(type_: u16, code: u16, value: i32) -> libc::input_event {
    let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
    ev.type_ = type_;
    ev.code = code;
    ev.value = value;
    ev
}

struct WaylandOutputInfo {
    id: u32,
    proxy: WlOutput,
    name: Option<String>,
}

#[derive(Default)]
struct PointerState {
    seat: Option<WlSeat>,
    manager: Option<ZwlrVirtualPointerManagerV1>,
    manager_version: u32,
    outputs: Vec<WaylandOutputInfo>,
}

impl Dispatch<WlRegistry, ()> for PointerState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" if state.manager.is_none() => {
                    let bound = version.min(2);
                    state.manager_version = bound;
                    state.manager = Some(registry.bind(name, bound, qh, ()));
                }
                "wl_output" => {
                    let proxy = registry.bind(name, version.min(4), qh, name);
                    state.outputs.push(WaylandOutputInfo {
                        id: name,
                        proxy,
                        name: None,
                    });
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.retain(|o| o.id != name);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for PointerState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for PointerState {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some(entry) = state.outputs.iter_mut().find(|o| o.id == *id) {
                entry.name = Some(name);
            }
        }
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for PointerState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerManagerV1,
        _: zwlr_virtual_pointer_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrVirtualPointerV1, ()> for PointerState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerV1,
        _: zwlr_virtual_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct WaylandVirtualPointer {
    conn: Connection,
    queue: EventQueue<PointerState>,
    qh: QueueHandle<PointerState>,
    state: PointerState,
    pointer: Option<ZwlrVirtualPointerV1>,
    bound_display: Option<String>,
    has_bound_once: bool,
    started: Instant,
}

impl WaylandVirtualPointer {
    fn connect() -> Result<Self> {
        let conn = crate::display::connect_wayland()?;
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut state = PointerState::default();
        queue.roundtrip(&mut state).context("枚举 Wayland 指针对象")?;
        queue.roundtrip(&mut state).context("读取 Wayland 输出名称")?;
        if state.manager.is_none() {
            return Err(anyhow!(
                "合成器未提供 zwlr_virtual_pointer_manager_v1"
            ));
        }
        Ok(Self {
            conn,
            queue,
            qh,
            state,
            pointer: None,
            bound_display: None,
            has_bound_once: false,
            started: Instant::now(),
        })
    }

    fn ensure_pointer(&mut self, desired_display: Option<&str>) -> Result<&ZwlrVirtualPointerV1> {
        let _ = self.queue.dispatch_pending(&mut self.state);
        if !self.has_bound_once || self.bound_display.as_deref() != desired_display {
            let desired_owned = desired_display.map(str::to_string);
            if let Some(target) = desired_display {
                let known = self
                    .state
                    .outputs
                    .iter()
                    .any(|o| o.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(target)));
                if !known {
                    let _ = self.queue.roundtrip(&mut self.state);
                }
            }
            if let Some(prev) = self.pointer.take() {
                prev.destroy();
            }
            let manager = self
                .state
                .manager
                .as_ref()
                .ok_or_else(|| anyhow!("zwlr_virtual_pointer_manager_v1 不可用"))?;
            let target_output = match desired_display {
                Some(name) => self
                    .state
                    .outputs
                    .iter()
                    .find(|o| o.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)))
                    .or_else(|| self.state.outputs.first())
                    .map(|o| &o.proxy),
                None => self.state.outputs.first().map(|o| &o.proxy),
            };
            let ptr = if self.state.manager_version >= 2 {
                manager.create_virtual_pointer_with_output(
                    self.state.seat.as_ref(),
                    target_output,
                    &self.qh,
                    (),
                )
            } else {
                manager.create_virtual_pointer(self.state.seat.as_ref(), &self.qh, ())
            };
            self.conn.flush().context("刷新 Wayland 虚拟指针创建")?;
            self.pointer = Some(ptr);
            self.bound_display = desired_owned;
            self.has_bound_once = true;
        }
        self.pointer
            .as_ref()
            .ok_or_else(|| anyhow!("Wayland 虚拟指针未初始化"))
    }

    fn time_ms(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn flush(&self) -> Result<()> {
        self.conn.flush().context("发送 Wayland 指针事件")
    }
}

impl Drop for WaylandVirtualPointer {
    fn drop(&mut self) {
        if let Some(ptr) = self.pointer.take() {
            ptr.destroy();
        }
        if let Some(mgr) = self.state.manager.take() {
            mgr.destroy();
        }
        let _ = self.conn.flush();
    }
}

struct UinputPointers {
    abs: Option<UinputDevice>,
    rel: Option<UinputDevice>,
    last_rel: bool,
}

impl UinputPointers {
    fn open() -> Result<Self> {
        let abs_res = UinputDevice::open_abs_pointer();
        let rel_res = UinputDevice::open_rel_pointer();
        match (abs_res, rel_res) {
            (Err(e), Err(_)) => Err(e),
            (abs, rel) => {
                if let Err(ref e) = abs {
                    eprintln!("[input] 初始化 uinput 绝对指针失败: {e:#}");
                }
                if let Err(ref e) = rel {
                    eprintln!("[input] 初始化 uinput 相对指针失败: {e:#}");
                }
                Ok(Self {
                    abs: abs.ok(),
                    rel: rel.ok(),
                    last_rel: false,
                })
            }
        }
    }

    fn active(&self) -> Option<&UinputDevice> {
        if self.last_rel {
            self.rel.as_ref().or(self.abs.as_ref())
        } else {
            self.abs.as_ref().or(self.rel.as_ref())
        }
    }
}

pub(crate) fn wake_display_via_uinput() {
    let Ok(rel) = UinputDevice::open_rel_pointer() else {
        return;
    };
    let _ = rel.emit(EV_REL, REL_X, 1);
    std::thread::sleep(Duration::from_millis(25));
    let _ = rel.emit(EV_REL, REL_X, -1);
}

enum PointerBackend {
    Wayland(WaylandVirtualPointer),
    Uinput(UinputPointers),
    None,
}

pub struct RemoteInput {
    active_display: Arc<Mutex<Option<String>>>,
    keyboard: Option<UinputDevice>,
    pointer: PointerBackend,
    keys_down: HashSet<u16>,
    buttons_down: HashSet<MouseButton>,
    last_warn: Option<Instant>,
}

impl RemoteInput {
    pub fn new() -> Self {
        Self::for_display(Arc::new(Mutex::new(None)))
    }

    pub fn for_display(active_display: Arc<Mutex<Option<String>>>) -> Self {
        let keyboard = match UinputDevice::open_keyboard() {
            Ok(dev) => Some(dev),
            Err(e) => {
                eprintln!("[input] 初始化 /dev/uinput 虚拟键盘失败（键盘注入不可用）: {e:#}");
                None
            }
        };
        let pointer = match WaylandVirtualPointer::connect() {
            Ok(vp) => PointerBackend::Wayland(vp),
            Err(werr) => match UinputPointers::open() {
                Ok(devs) => {
                    eprintln!("[input] zwlr_virtual_pointer_v1 不可用（{werr:#}），回退 /dev/uinput 指针");
                    PointerBackend::Uinput(devs)
                }
                Err(uerr) => {
                    eprintln!("[input] 初始化 Wayland/uinput 指针均失败（wlr={werr:#}; uinput={uerr:#}）");
                    PointerBackend::None
                }
            },
        };
        Self {
            active_display,
            keyboard,
            pointer,
            keys_down: HashSet::new(),
            buttons_down: HashSet::new(),
            last_warn: None,
        }
    }

    fn warn_throttled(&mut self, msg: &str) {
        if self
            .last_warn
            .is_none_or(|prev| prev.elapsed() >= Duration::from_secs(5))
        {
            eprintln!("[input] {msg}");
            self.last_warn = Some(Instant::now());
        }
    }

    pub fn apply(&mut self, event: InputEvent) -> Result<bool> {
        let desired_display = self.active_display.lock().ok().and_then(|g| g.clone());
        match event {
            InputEvent::Key { scan_code, pressed } => {
                let Some(ev_code) = set1_to_evdev(scan_code) else {
                    return Ok(false);
                };
                let Some(ref kb) = self.keyboard else {
                    self.warn_throttled("虚拟键盘未就绪，忽略按键");
                    return Ok(false);
                };
                if pressed {
                    let is_repeat = self.keys_down.contains(&ev_code);
                    if is_repeat {
                        return Ok(true);
                    }
                    kb.emit(EV_KEY, ev_code, 1)?;
                    self.keys_down.insert(ev_code);
                    Ok(true)
                } else if self.keys_down.remove(&ev_code) {
                    kb.emit(EV_KEY, ev_code, 0)?;
                    Ok(true)
                } else {
                    Ok(true)
                }
            }
            InputEvent::Pointer { x, y } => match &mut self.pointer {
                PointerBackend::Wayland(vp) => {
                    let t = vp.time_ms();
                    let ptr = vp.ensure_pointer(desired_display.as_deref())?;
                    ptr.motion_absolute(t, u32::from(x), u32::from(y), 65535, 65535);
                    ptr.frame();
                    vp.flush()?;
                    Ok(true)
                }
                PointerBackend::Uinput(devs) => {
                    devs.last_rel = false;
                    if let Some(dev) = devs.abs.as_ref() {
                        dev.emit_pair(EV_ABS, ABS_X, i32::from(x), ABS_Y, i32::from(y))?;
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                }
                PointerBackend::None => {
                    self.warn_throttled("虚拟指针未就绪，忽略绝对移动");
                    Ok(false)
                }
            },
            InputEvent::RelativePointer { dx, dy } => match &mut self.pointer {
                PointerBackend::Wayland(vp) => {
                    let t = vp.time_ms();
                    let ptr = vp.ensure_pointer(desired_display.as_deref())?;
                    ptr.motion(t, f64::from(dx), f64::from(dy));
                    ptr.frame();
                    vp.flush()?;
                    Ok(true)
                }
                PointerBackend::Uinput(devs) => {
                    devs.last_rel = true;
                    let Some(dev) = devs.rel.as_ref() else {
                        return Ok(false);
                    };
                    if dx != 0 && dy != 0 {
                        dev.emit_pair(EV_REL, REL_X, dx, REL_Y, dy)?;
                    } else if dx != 0 {
                        dev.emit(EV_REL, REL_X, dx)?;
                    } else if dy != 0 {
                        dev.emit(EV_REL, REL_Y, dy)?;
                    }
                    Ok(true)
                }
                PointerBackend::None => {
                    self.warn_throttled("虚拟指针未就绪，忽略相对移动");
                    Ok(false)
                }
            },
            InputEvent::Button { button, pressed } => {
                let code = mouse_button_to_evdev(button);
                if pressed {
                    if self.buttons_down.contains(&button) {
                        return Ok(true);
                    }
                } else if !self.buttons_down.contains(&button) {
                    return Ok(true);
                }
                let ok = match &mut self.pointer {
                    PointerBackend::Wayland(vp) => {
                        let t = vp.time_ms();
                        let ptr = vp.ensure_pointer(desired_display.as_deref())?;
                        ptr.button(
                            t,
                            u32::from(code),
                            if pressed {
                                wl_pointer::ButtonState::Pressed
                            } else {
                                wl_pointer::ButtonState::Released
                            },
                        );
                        ptr.frame();
                        vp.flush()?;
                        true
                    }
                    PointerBackend::Uinput(devs) => {
                        if let Some(dev) = devs.active() {
                            dev.emit(EV_KEY, code, i32::from(pressed))?;
                            true
                        } else {
                            false
                        }
                    }
                    PointerBackend::None => {
                        self.warn_throttled("虚拟指针未就绪，忽略鼠标按键");
                        false
                    }
                };
                if ok {
                    if pressed {
                        self.buttons_down.insert(button);
                    } else {
                        self.buttons_down.remove(&button);
                    }
                }
                Ok(ok)
            }
            InputEvent::Wheel { delta } => {
                if delta == 0 {
                    return Ok(true);
                }
                match &mut self.pointer {
                    PointerBackend::Wayland(vp) => {
                        let t = vp.time_ms();
                        let ptr = vp.ensure_pointer(desired_display.as_deref())?;
                        let steps = -f64::from(delta) / 120.0;
                        let discrete = {
                            let d = (-i32::from(delta)) / 120;
                            if d != 0 {
                                d
                            } else {
                                -i32::from(delta).signum()
                            }
                        };
                        ptr.axis_source(wl_pointer::AxisSource::Wheel);
                        ptr.axis_discrete(t, wl_pointer::Axis::VerticalScroll, steps * 15.0, discrete);
                        ptr.frame();
                        vp.flush()?;
                        Ok(true)
                    }
                    PointerBackend::Uinput(devs) => {
                        let clicks = {
                            let d = i32::from(delta) / 120;
                            if d != 0 {
                                d
                            } else {
                                i32::from(delta).signum()
                            }
                        };
                        if let Some(dev) = devs.active() {
                            dev.emit(EV_REL, REL_WHEEL, clicks)?;
                            Ok(true)
                        } else {
                            Ok(false)
                        }
                    }
                    PointerBackend::None => {
                        self.warn_throttled("虚拟指针未就绪，忽略滚轮");
                        Ok(false)
                    }
                }
            }
            InputEvent::Reset => {
                self.release_all();
                Ok(true)
            }
        }
    }

    fn release_all(&mut self) {
        if let Some(ref kb) = self.keyboard {
            for code in self.keys_down.drain() {
                let _ = kb.emit(EV_KEY, code, 0);
            }
        } else {
            self.keys_down.clear();
        }
        let buttons: Vec<MouseButton> = self.buttons_down.drain().collect();
        if !buttons.is_empty() {
            let desired_display = self.active_display.lock().ok().and_then(|g| g.clone());
            match &mut self.pointer {
                PointerBackend::Wayland(vp) => {
                    let t = vp.time_ms();
                    if let Ok(ptr) = vp.ensure_pointer(desired_display.as_deref()) {
                        for btn in buttons {
                            ptr.button(
                                t,
                                u32::from(mouse_button_to_evdev(btn)),
                                wl_pointer::ButtonState::Released,
                            );
                        }
                        ptr.frame();
                        let _ = vp.flush();
                    }
                }
                PointerBackend::Uinput(devs) => {
                    for btn in buttons {
                        let code = mouse_button_to_evdev(btn);
                        if let Some(dev) = devs.abs.as_ref() {
                            let _ = dev.emit(EV_KEY, code, 0);
                        }
                        if let Some(dev) = devs.rel.as_ref() {
                            let _ = dev.emit(EV_KEY, code, 0);
                        }
                    }
                }
                PointerBackend::None => {}
            }
        }
    }
}

impl Default for RemoteInput {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RemoteInput {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set1_scancodes_map_to_evdev_keycodes() {
        assert_eq!(set1_to_evdev(0x0001), Some(1)); // KEY_ESC
        assert_eq!(set1_to_evdev(0x0011), Some(17)); // KEY_W
        assert_eq!(set1_to_evdev(0x001e), Some(30)); // KEY_A
        assert_eq!(set1_to_evdev(0x001c), Some(28)); // KEY_ENTER
        assert_eq!(set1_to_evdev(0x0057), Some(87)); // KEY_F11
        assert_eq!(set1_to_evdev(0x0058), Some(88)); // KEY_F12
        assert_eq!(set1_to_evdev(0xe048), Some(103)); // KEY_UP
        assert_eq!(set1_to_evdev(0xe04b), Some(105)); // KEY_LEFT
        assert_eq!(set1_to_evdev(0xe04d), Some(106)); // KEY_RIGHT
        assert_eq!(set1_to_evdev(0xe050), Some(108)); // KEY_DOWN
        assert_eq!(set1_to_evdev(0xe01d), Some(97)); // KEY_RIGHTCTRL
        assert_eq!(set1_to_evdev(0xe05b), Some(125)); // KEY_LEFTMETA
        assert_eq!(set1_to_evdev(0x0000), None);
        assert_eq!(set1_to_evdev(0x0054), None);
    }
}

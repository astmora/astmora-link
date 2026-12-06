//! Clean platform-abstracted async `TunDevice` trait:
//! - `MemoryTun` pair for root-free deterministic integration testing
//! - Unix `FdTunDevice` adopting Linux `/dev/net/tun`, Android `VpnService` fd, or HarmonyOS `F_DUPFD_CLOEXEC` fd

use std::future::Future;
use std::pin::Pin;
use thiserror::Error;
use tokio::sync::{Mutex, mpsc};

#[derive(Debug, Error)]
pub enum TunError {
    #[error("TUN i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TUN device closed")]
    Closed,
    #[error("TUN error: {0}")]
    Other(String),
}

pub type BoxTunFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, TunError>> + Send + 'a>>;

pub trait TunDevice: Send + Sync {
    fn mtu(&self) -> u16;
    fn read_packet<'a>(&'a self, buf: &'a mut [u8]) -> BoxTunFuture<'a, usize>;
    fn write_packet<'a>(&'a self, packet: &'a [u8]) -> BoxTunFuture<'a, ()>;
}

/// In-memory TUN endpoint paired with a counterpart for deterministic testing without `CAP_NET_ADMIN`.
pub struct MemoryTun {
    mtu: u16,
    tx: mpsc::Sender<Vec<u8>>,
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
}

impl MemoryTun {
    /// Injects a packet into the peer half (simulating the OS kernel writing a packet to TUN).
    pub async fn inject(&self, packet: Vec<u8>) -> Result<(), TunError> {
        self.tx.send(packet).await.map_err(|_| TunError::Closed)
    }

    /// Reads the next packet delivered to this end (simulating the OS kernel receiving from TUN).
    pub async fn recv(&self) -> Option<Vec<u8>> {
        self.rx.lock().await.recv().await
    }
}

impl TunDevice for MemoryTun {
    fn mtu(&self) -> u16 {
        self.mtu
    }

    fn read_packet<'a>(&'a self, buf: &'a mut [u8]) -> BoxTunFuture<'a, usize> {
        Box::pin(async move {
            let mut rx = self.rx.lock().await;
            let Some(pkt) = rx.recv().await else {
                return Err(TunError::Closed);
            };
            let len = pkt.len().min(buf.len());
            buf[..len].copy_from_slice(&pkt[..len]);
            Ok(len)
        })
    }

    fn write_packet<'a>(&'a self, packet: &'a [u8]) -> BoxTunFuture<'a, ()> {
        let owned = packet.to_vec();
        Box::pin(async move {
            self.tx.send(owned).await.map_err(|_| TunError::Closed)
        })
    }
}

/// Creates a connected pair `(router_tun, kernel_harness)` of in-memory TUN handles.
pub fn memory_tun_pair(mtu: u16) -> (MemoryTun, MemoryTun) {
    let (a_tx, b_rx) = mpsc::channel(256);
    let (b_tx, a_rx) = mpsc::channel(256);
    (
        MemoryTun {
            mtu,
            tx: a_tx,
            rx: Mutex::new(a_rx),
        },
        MemoryTun {
            mtu,
            tx: b_tx,
            rx: Mutex::new(b_rx),
        },
    )
}

/// Unix file-descriptor TUN device (Linux `/dev/net/tun`, Android `VpnService` fd, HarmonyOS `OwnedFd`).
#[cfg(unix)]
pub struct FdTunDevice {
    mtu: u16,
    async_fd: tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
impl FdTunDevice {
    /// Adopts an existing non-blocking TUN file descriptor (e.g. Android `VpnService.detachFd()`
    /// or HarmonyOS `F_DUPFD_CLOEXEC` duplicated fd). Always closes cleanly on Drop!
    pub fn from_owned_fd(fd: std::os::fd::OwnedFd, mtu: u16) -> Result<Self, TunError> {
        use std::os::fd::AsRawFd;
        let raw = fd.as_raw_fd();
        unsafe {
            let flags = libc::fcntl(raw, libc::F_GETFL);
            if flags < 0 {
                return Err(TunError::Io(std::io::Error::last_os_error()));
            }
            if libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(TunError::Io(std::io::Error::last_os_error()));
            }
        }
        // SAFETY: `OwnedFd` exclusively owns the non-blocking TUN descriptor for the lifetime of `AsyncFd`.
        let async_fd = unsafe { tokio::io::unix::AsyncFd::register(fd) }
            .map_err(|e| TunError::Other(e.to_string()))?;
        Ok(Self { mtu, async_fd })
    }

    /// Opens a Linux `/dev/net/tun` interface with `IFF_TUN | IFF_NO_PI`.
    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    pub fn open_linux(if_name: &str, mtu: u16) -> Result<Self, TunError> {
        use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
        const IFF_TUN: libc::c_short = 0x0001;
        const IFF_NO_PI: libc::c_short = 0x1000;
        const TUNSETIFF: libc::c_ulong = 0x4004_54ca;

        #[repr(C)]
        struct IfReq {
            ifr_name: [u8; libc::IFNAMSIZ],
            ifr_flags: libc::c_short,
            _pad: [u8; 22],
        }

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/net/tun")?;
        let mut req = IfReq {
            ifr_name: [0u8; libc::IFNAMSIZ],
            ifr_flags: IFF_TUN | IFF_NO_PI,
            _pad: [0u8; 22],
        };
        let bytes = if_name.as_bytes();
        let copy_len = bytes.len().min(libc::IFNAMSIZ - 1);
        req.ifr_name[..copy_len].copy_from_slice(&bytes[..copy_len]);

        let ret = unsafe { libc::ioctl(file.as_raw_fd(), TUNSETIFF as _, &mut req) };
        if ret < 0 {
            return Err(TunError::Io(std::io::Error::last_os_error()));
        }
        let owned = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(file.into_raw_fd()) };
        Self::from_owned_fd(owned, mtu)
    }
}

#[cfg(unix)]
impl TunDevice for FdTunDevice {
    fn mtu(&self) -> u16 {
        self.mtu
    }

    fn read_packet<'a>(&'a self, buf: &'a mut [u8]) -> BoxTunFuture<'a, usize> {
        use std::os::fd::AsRawFd;
        Box::pin(async move {
            loop {
                let mut guard = self.async_fd.readable().await?;
                match guard.try_io(|inner| {
                    let ret = unsafe {
                        libc::read(inner.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                    };
                    if ret < 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(ret as usize)
                    }
                }) {
                    Ok(res) => return res.map_err(TunError::Io),
                    Err(_would_block) => continue,
                }
            }
        })
    }

    fn write_packet<'a>(&'a self, packet: &'a [u8]) -> BoxTunFuture<'a, ()> {
        use std::os::fd::AsRawFd;
        Box::pin(async move {
            loop {
                let mut guard = self.async_fd.writable().await?;
                match guard.try_io(|inner| {
                    let ret = unsafe {
                        libc::write(inner.as_raw_fd(), packet.as_ptr().cast(), packet.len())
                    };
                    if ret < 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                }) {
                    Ok(res) => return res.map_err(TunError::Io),
                    Err(_would_block) => continue,
                }
            }
        })
    }
}

/// Configures IPv4 address, MTU, link UP, and overlay subnet route on a Linux TUN interface.
#[cfg(all(target_os = "linux", not(target_env = "ohos")))]
pub fn configure_linux_tun(
    if_name: &str,
    vip: std::net::Ipv4Addr,
    prefix_len: u8,
    mtu: u16,
) -> Result<(), TunError> {
    let run = |args: &[&str]| -> Result<(), TunError> {
        let out = std::process::Command::new("ip").args(args).output()?;
        if !out.status.success() {
            return Err(TunError::Other(format!(
                "ip {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(())
    };
    let overlay = crate::cidr::Ipv4Cidr::new(vip, prefix_len)
        .map_err(|e| TunError::Other(format!("invalid TUN prefix {vip}/{prefix_len}: {e}")))?;
    let mtu_str = mtu.to_string();
    let cidr = format!("{vip}/{prefix_len}");
    let overlay_str = overlay.to_string();
    // Flush any stale global IPv4 addresses on this TUN interface before assigning the new VIP.
    let _ = std::process::Command::new("ip")
        .args(["-4", "addr", "flush", "dev", if_name, "scope", "global"])
        .output();
    run(&["link", "set", "dev", if_name, "mtu", &mtu_str, "up"])?;
    run(&["addr", "replace", &cidr, "dev", if_name])?;
    run(&["route", "replace", &overlay_str, "dev", if_name])?;
    Ok(())
}

/// Windows Wintun zero-crate FFI TUN device (`wintun.dll` loaded dynamically via `LoadLibraryW`).
#[cfg(target_os = "windows")]
pub struct WintunDevice {
    mtu: u16,
    state: std::sync::Arc<wintun_ffi::SharedState>,
    packets: Mutex<mpsc::Receiver<Vec<u8>>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    reader: Option<std::thread::JoinHandle<()>>,
}

#[cfg(target_os = "windows")]
mod wintun_ffi {
    use super::TunError;
    use std::ffi::{c_char, c_void};
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::sync::mpsc;

    const RING_CAPACITY: u32 = 0x80_0000; // 8 MiB ring buffer
    const WAIT_TIMEOUT: u32 = 0x0000_0102;
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_BUFFER_OVERFLOW: i32 = 111;
    const ERROR_ALREADY_EXISTS: i32 = 183;
    const ERROR_NO_MORE_ITEMS: i32 = 259;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WinGuid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    /// Deterministically derive a stable adapter GUID from the interface name so Windows
    /// reuses the same Wintun interface/firewall profile across upgrades instead of leaving
    /// ghost `moralink0 #N` adapters behind.
    fn deterministic_adapter_guid(name: &str) -> WinGuid {
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
        for (idx, b) in b"astmora-moralink-wintun:"
            .iter()
            .chain(name.as_bytes().iter())
            .enumerate()
        {
            h1 ^= u64::from(*b);
            h1 = h1.wrapping_mul(0x0000_0100_0000_01b3);
            h2 ^= u64::from(*b).wrapping_add(idx as u64);
            h2 = h2.wrapping_mul(0x0000_0100_0000_01b3).rotate_left(7);
        }
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&h1.to_le_bytes());
        bytes[8..].copy_from_slice(&h2.to_le_bytes());
        // RFC 4122 version 4 / variant 1 markers
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        WinGuid {
            data1: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            data2: u16::from_le_bytes([bytes[4], bytes[5]]),
            data3: u16::from_le_bytes([bytes[6], bytes[7]]),
            data4: [
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ],
        }
    }

    pub(super) type AdapterHandle = *mut c_void;
    pub(super) type SessionHandle = *mut c_void;
    type CreateAdapter =
        unsafe extern "system" fn(*const u16, *const u16, *const c_void) -> AdapterHandle;
    type OpenAdapter = unsafe extern "system" fn(*const u16) -> AdapterHandle;
    type CloseAdapter = unsafe extern "system" fn(AdapterHandle);
    type StartSession = unsafe extern "system" fn(AdapterHandle, u32) -> SessionHandle;
    type EndSession = unsafe extern "system" fn(SessionHandle);
    type GetReadWaitEvent = unsafe extern "system" fn(SessionHandle) -> *mut c_void;
    type ReceivePacket = unsafe extern "system" fn(SessionHandle, *mut u32) -> *mut u8;
    type ReleaseReceivePacket = unsafe extern "system" fn(SessionHandle, *const u8);
    type AllocateSendPacket = unsafe extern "system" fn(SessionHandle, u32) -> *mut u8;
    type SendPacket = unsafe extern "system" fn(SessionHandle, *const u8);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(path: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
    }

    pub(super) struct Api {
        pub(super) create_adapter: CreateAdapter,
        pub(super) open_adapter: OpenAdapter,
        pub(super) close_adapter: CloseAdapter,
        pub(super) start_session: StartSession,
        pub(super) end_session: EndSession,
        pub(super) get_read_wait_event: GetReadWaitEvent,
        pub(super) receive_packet: ReceivePacket,
        pub(super) release_receive_packet: ReleaseReceivePacket,
        pub(super) allocate_send_packet: AllocateSendPacket,
        pub(super) send_packet: SendPacket,
    }
    unsafe impl Send for Api {}
    unsafe impl Sync for Api {}

    pub(super) struct SharedState {
        pub(super) api: Arc<Api>,
        pub(super) adapter: AdapterHandle,
        pub(super) session: SessionHandle,
        pub(super) event: *mut c_void,
    }
    unsafe impl Send for SharedState {}
    unsafe impl Sync for SharedState {}

    impl Drop for SharedState {
        fn drop(&mut self) {
            unsafe {
                if !self.session.is_null() {
                    (self.api.end_session)(self.session);
                }
                if !self.adapter.is_null() {
                    (self.api.close_adapter)(self.adapter);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn find_wintun_dll() -> Result<PathBuf, TunError> {
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            for rel in [
                "wintun.dll",
                "astmora-wintun.dll",
                r"drivers\wintun.dll",
                r"drivers\wintun\amd64\wintun.dll",
            ] {
                let p = dir.join(rel);
                if p.exists() {
                    return Ok(p);
                }
            }
        }
        for fallback in [
            r"C:\Program Files\AstmoraLink\wintun.dll",
            "wintun.dll",
        ] {
            let p = PathBuf::from(fallback);
            if p.exists() {
                return Ok(p);
            }
        }
        Err(TunError::Other(
            "wintun.dll not found next to MoraLink.exe".into(),
        ))
    }

    pub(super) fn create_state(name: &str) -> Result<Arc<SharedState>, TunError> {
        let dll_path = find_wintun_dll()?;
        let module = unsafe { LoadLibraryW(wide(&dll_path.to_string_lossy()).as_ptr()) };
        if module.is_null() {
            return Err(TunError::Other(format!(
                "LoadLibraryW({}) failed: {}",
                dll_path.display(),
                std::io::Error::last_os_error()
            )));
        }
        macro_rules! proc {
            ($sym:literal, $ty:ty) => {{
                let addr = unsafe { GetProcAddress(module, concat!($sym, "\0").as_ptr().cast()) };
                if addr.is_null() {
                    return Err(TunError::Other(format!("wintun.dll missing export {}", $sym)));
                }
                unsafe { std::mem::transmute::<*mut c_void, $ty>(addr) }
            }};
        }
        let api = Arc::new(Api {
            create_adapter: proc!("WintunCreateAdapter", CreateAdapter),
            open_adapter: proc!("WintunOpenAdapter", OpenAdapter),
            close_adapter: proc!("WintunCloseAdapter", CloseAdapter),
            start_session: proc!("WintunStartSession", StartSession),
            end_session: proc!("WintunEndSession", EndSession),
            get_read_wait_event: proc!("WintunGetReadWaitEvent", GetReadWaitEvent),
            receive_packet: proc!("WintunReceivePacket", ReceivePacket),
            release_receive_packet: proc!("WintunReleaseReceivePacket", ReleaseReceivePacket),
            allocate_send_packet: proc!("WintunAllocateSendPacket", AllocateSendPacket),
            send_packet: proc!("WintunSendPacket", SendPacket),
        });

        let wname = wide(name);
        let wtype = wide("AstmoraLink");
        let guid = deterministic_adapter_guid(name);
        let mut adapter = ptr::null_mut();
        let mut last_create_err: Option<std::io::Error> = None;

        // Windows PnP / NDIS driver teardown after an in-app upgrade or forced process stop
        // can take 1.5-3.5 seconds before SetupAPI allows re-creating the Wintun adapter.
        // Always preserve the real `WintunCreateAdapter` OS error so a fallback `WintunOpenAdapter`
        // call never masks it with `ERROR_NOT_FOUND (1168)`.
        for attempt in 0..10 {
            adapter = unsafe {
                (api.create_adapter)(
                    wname.as_ptr(),
                    wtype.as_ptr(),
                    (&guid as *const WinGuid).cast::<c_void>(),
                )
            };
            if !adapter.is_null() {
                break;
            }
            let err = std::io::Error::last_os_error();
            let code = err.raw_os_error();
            if code == Some(ERROR_ACCESS_DENIED) {
                return Err(TunError::Other(format!(
                    "权限不足，请以管理员身份运行 MoraLink 以创建虚拟网卡 ({err})"
                )));
            }
            if code == Some(ERROR_ALREADY_EXISTS) {
                let opened = unsafe { (api.open_adapter)(wname.as_ptr()) };
                if !opened.is_null() {
                    adapter = opened;
                    break;
                }
            }
            last_create_err = Some(err);
            if attempt < 9 {
                let delay_ms = (200 + attempt as u64 * 50).min(500);
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
        }
        if adapter.is_null() {
            adapter = unsafe { (api.open_adapter)(wname.as_ptr()) };
        }
        if adapter.is_null() {
            let err_str = match last_create_err {
                Some(e) => e.to_string(),
                None => std::io::Error::last_os_error().to_string(),
            };
            return Err(TunError::Other(format!(
                "WintunCreateAdapter({name}) failed: {err_str}"
            )));
        }
        let session = unsafe { (api.start_session)(adapter, RING_CAPACITY) };
        if session.is_null() {
            unsafe { (api.close_adapter)(adapter) };
            return Err(TunError::Other(format!(
                "WintunStartSession failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        let event = unsafe { (api.get_read_wait_event)(session) };
        Ok(Arc::new(SharedState {
            api,
            adapter,
            session,
            event,
        }))
    }

    pub(super) fn receive_loop(
        state: Arc<SharedState>,
        tx: mpsc::Sender<Vec<u8>>,
        stop: Arc<AtomicBool>,
    ) {
        while !stop.load(Ordering::Acquire) {
            let mut size = 0u32;
            let ptr = unsafe { (state.api.receive_packet)(state.session, &mut size) };
            if !ptr.is_null() {
                let pkt = unsafe { std::slice::from_raw_parts(ptr, size as usize).to_vec() };
                unsafe { (state.api.release_receive_packet)(state.session, ptr) };
                if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(pkt) {
                    return;
                }
                continue;
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(ERROR_NO_MORE_ITEMS) => {
                    if state.event.is_null() {
                        std::thread::sleep(Duration::from_millis(10));
                    } else {
                        let w = unsafe { WaitForSingleObject(state.event, 50) };
                        if w != 0 && w != WAIT_TIMEOUT {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    pub(super) fn write_packet(state: &SharedState, pkt: &[u8]) -> Result<(), TunError> {
        if pkt.is_empty() {
            return Ok(());
        }
        let dst = unsafe { (state.api.allocate_send_packet)(state.session, pkt.len() as u32) };
        if !dst.is_null() {
            unsafe {
                ptr::copy_nonoverlapping(pkt.as_ptr(), dst, pkt.len());
                (state.api.send_packet)(state.session, dst);
            }
            return Ok(());
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(ERROR_BUFFER_OVERFLOW) {
            return Ok(());
        }
        Err(TunError::Io(std::io::Error::last_os_error()))
    }
}

#[cfg(target_os = "windows")]
impl WintunDevice {
    pub fn open_windows(if_name: &str, mtu: u16) -> Result<Self, TunError> {
        let state = wintun_ffi::create_state(if_name)?;
        let (tx, rx) = mpsc::channel(4096);
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let st = state.clone();
        let sp = stop.clone();
        let reader = std::thread::Builder::new()
            .name("astmora-wintun-rx".into())
            .spawn(move || wintun_ffi::receive_loop(st, tx, sp))?;
        Ok(Self {
            mtu,
            state,
            packets: Mutex::new(rx),
            stop,
            reader: Some(reader),
        })
    }
}

#[cfg(target_os = "windows")]
impl Drop for WintunDevice {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
    }
}

#[cfg(target_os = "windows")]
impl TunDevice for WintunDevice {
    fn mtu(&self) -> u16 {
        self.mtu
    }

    fn read_packet<'a>(&'a self, buf: &'a mut [u8]) -> BoxTunFuture<'a, usize> {
        Box::pin(async move {
            let Some(pkt) = self.packets.lock().await.recv().await else {
                return Err(TunError::Closed);
            };
            let len = pkt.len().min(buf.len());
            buf[..len].copy_from_slice(&pkt[..len]);
            Ok(len)
        })
    }

    fn write_packet<'a>(&'a self, packet: &'a [u8]) -> BoxTunFuture<'a, ()> {
        let state = self.state.clone();
        let pkt = packet.to_vec();
        Box::pin(async move { wintun_ffi::write_packet(&state, &pkt) })
    }
}

/// Configures IPv4 address (`vip/prefix_len`) and MTU on Windows Wintun.
#[cfg(target_os = "windows")]
pub fn configure_windows_tun(
    if_name: &str,
    vip: std::net::Ipv4Addr,
    prefix_len: u8,
    mtu: u16,
) -> Result<(), TunError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let vip_str = vip.to_string();
    let mask_str = crate::cidr::prefix_mask_ipv4(prefix_len).to_string();
    let name_arg = format!("name={if_name}");
    let mut last_err = String::new();
    for attempt in 0..8 {
        let out = std::process::Command::new("netsh")
            .creation_flags(CREATE_NO_WINDOW)
            .args([
                "interface",
                "ipv4",
                "set",
                "address",
                &name_arg,
                "static",
                &vip_str,
                &mask_str,
            ])
            .output()?;
        if out.status.success() {
            last_err.clear();
            break;
        }
        last_err = format!(
            "{} {}",
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        if attempt < 7 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
    }
    if !last_err.is_empty() {
        return Err(TunError::Other(format!("netsh set address failed: {last_err}")));
    }
    let mtu_arg = format!("mtu={mtu}");
    let _ = std::process::Command::new("netsh")
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "interface",
            "ipv4",
            "set",
            "subinterface",
            if_name,
            &mtu_arg,
            "store=active",
        ])
        .output();
    Ok(())
}

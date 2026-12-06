#![allow(clippy::all)]
//! 会话层。M0：传输抽象 + UDP；M1 增加免鉴权直连握手（HELLO/CONFIG/CLOSE）。
//!
//! 帧层（wire）与传输解耦：native 端走 UDP；M6 Web 壳经 ws-bridge 复用同一帧格式。

use std::io;
use std::net::UdpSocket;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wire::{Kind, Opener, Sealer};

pub mod adaptive_bitrate;
pub mod clipboard;
pub mod desktop_bridge;
pub mod feedback;
pub mod file_transfer;
pub mod host_ingress;
pub mod input_dispatch;
pub mod input_reliability;
mod udp_sender;
pub use udp_sender::UdpSender;

/// 本机稳定设备标识与轻量 SHA-256 指纹（零额外依赖）。
pub mod identity {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::{OnceLock, RwLock};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEED_HINT: OnceLock<RwLock<Option<String>>> = OnceLock::new();
    static HOSTNAME_HINT: OnceLock<RwLock<Option<String>>> = OnceLock::new();
    static PLATFORM_HINT: OnceLock<RwLock<Option<String>>> = OnceLock::new();

    /// 将多端来源的平台字符串统一归一化（未知值返回 `None`）。
    pub fn normalize_platform(raw: &str) -> Option<&'static str> {
        let low = raw.trim().to_ascii_lowercase();
        match low.as_str() {
            "windows" | "win" | "win32" | "win64" => Some("windows"),
            "linux" | "gnu/linux" => Some("linux"),
            "android" => Some("android"),
            "harmonyos" | "ohos" | "harmony" | "openharmony" => Some("harmonyos"),
            "macos" | "darwin" | "osx" | "mac" => Some("macos"),
            _ => None,
        }
    }

    /// 运行时覆写当前进程上报的平台标识（如移动端引擎设为 `"android"` / `"harmonyos"`）。
    pub fn set_platform_hint(platform: &str) {
        if let Some(norm) = normalize_platform(platform) {
            let lock = PLATFORM_HINT.get_or_init(|| RwLock::new(None));
            if let Ok(mut g) = lock.write() {
                *g = Some(norm.to_string());
            }
        }
    }

    /// 返回当前运行环境的规范平台名（`"android" | "harmonyos" | "windows" | "macos" | "linux" | "unknown"`）。
    pub fn current_platform() -> &'static str {
        if let Some(lock) = PLATFORM_HINT.get() {
            if let Ok(g) = lock.read() {
                if let Some(p) = g.as_deref() {
                    if let Some(norm) = normalize_platform(p) {
                        return norm;
                    }
                }
            }
        }
        #[cfg(target_env = "ohos")]
        {
            "harmonyos"
        }
        #[cfg(target_os = "android")]
        {
            "android"
        }
        #[cfg(target_os = "windows")]
        {
            "windows"
        }
        #[cfg(target_os = "macos")]
        {
            "macos"
        }
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        {
            "linux"
        }
        #[cfg(not(any(
            target_env = "ohos",
            target_os = "android",
            target_os = "windows",
            target_os = "macos",
            target_os = "linux"
        )))]
        {
            "unknown"
        }
    }

    /// 返回用于控制协议 `platform` 字段的可选平台名；`"unknown"` 时为 `None`。
    pub fn current_platform_opt() -> Option<String> {
        let p = current_platform();
        (p != "unknown").then(|| p.to_string())
    }

    /// 供 Android 等受限环境在运行时注入稳定的系统标识（如 `ANDROID_ID` 与设备型号），
    /// 确保普通 APK 模式与 Shell 特权引擎生成完全一致的 `device_id` 和友好主机名。
    pub fn set_identity_hint(seed: &str, hostname: &str) {
        let s = seed.trim();
        if !s.is_empty() {
            let lock = SEED_HINT.get_or_init(|| RwLock::new(None));
            if let Ok(mut g) = lock.write() {
                *g = Some(s.to_ascii_lowercase());
            }
        }
        let h = hostname.trim();
        if !h.is_empty() {
            let lock = HOSTNAME_HINT.get_or_init(|| RwLock::new(None));
            if let Ok(mut g) = lock.write() {
                *g = Some(h.to_string());
            }
        }
    }

    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    const IV: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    /// 纯 Rust FIPS 180-4 SHA-256。
    pub fn sha256(data: &[u8]) -> [u8; 32] {
        let bit_len = (data.len() as u64).wrapping_mul(8);
        let mut msg = Vec::with_capacity(data.len() + 72);
        msg.extend_from_slice(data);
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());

        let mut h = IV;
        for chunk in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for (i, word) in chunk.chunks_exact(4).enumerate() {
                w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let temp1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(temp1);
                d = c;
                c = b;
                b = a;
                a = temp1.wrapping_add(temp2);
            }
            let next = [a, b, c, d, e, f, g, hh];
            for (slot, delta) in h.iter_mut().zip(next) {
                *slot = slot.wrapping_add(delta);
            }
        }

        let mut out = [0u8; 32];
        for (i, word) in h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn fingerprint_hex(prefix: &str, data: &[u8]) -> String {
        let digest = sha256(data);
        let mut out = String::with_capacity(prefix.len() + 1 + 16);
        out.push_str(prefix);
        out.push('-');
        for byte in &digest[..8] {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    pub fn local_hostname() -> String {
        if let Some(lock) = HOSTNAME_HINT.get() {
            if let Ok(g) = lock.read() {
                if let Some(h) = g.as_deref() {
                    if !h.is_empty() {
                        return h.to_string();
                    }
                }
            }
        }
        for var in ["HOSTNAME", "COMPUTERNAME"] {
            if let Ok(val) = std::env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        if let Ok(raw) = std::fs::read_to_string("/etc/hostname") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        "host".into()
    }

    #[cfg(target_os = "windows")]
    fn windows_machine_guid() -> Option<String> {
        #[link(name = "advapi32")]
        extern "system" {
            fn RegGetValueW(
                hkey: *mut core::ffi::c_void,
                lp_sub_key: *const u16,
                lp_value: *const u16,
                dw_flags: u32,
                pdw_type: *mut u32,
                pv_data: *mut core::ffi::c_void,
                pcb_data: *mut u32,
            ) -> i32;
        }
        const HKEY_LOCAL_MACHINE: *mut core::ffi::c_void = -2147483646isize as *mut _;
        const RRF_RT_REG_SZ_WOW6464: u32 = 0x0001_0002;
        let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Cryptography\0"
            .encode_utf16()
            .collect();
        let value: Vec<u16> = "MachineGuid\0".encode_utf16().collect();
        let mut buf = [0u16; 128];
        let mut bytes = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ_WOW6464,
                core::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status != 0 || bytes < 2 {
            return None;
        }
        let u16_len = ((bytes as usize) / 2).min(buf.len());
        let raw = String::from_utf16_lossy(&buf[..u16_len]);
        let clean = raw.trim_end_matches('\0').trim().to_ascii_lowercase();
        (!clean.is_empty()).then_some(clean)
    }

    #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
    fn linux_machine_id() -> Option<String> {
        for path in [
            "/etc/machine-id",
            "/var/lib/dbus/machine-id",
            "/sys/class/dmi/id/product_uuid",
        ] {
            if let Ok(raw) = std::fs::read_to_string(path) {
                let clean = raw.trim().to_ascii_lowercase();
                if !clean.is_empty() {
                    return Some(clean);
                }
            }
        }
        None
    }

    fn fallback_seed_path() -> PathBuf {
        if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(cfg).join("moradesk").join("device_id");
        }
        if let Some(app) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(app).join("moradesk").join("device_id");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".config")
                .join("moradesk")
                .join("device_id");
        }
        std::env::temp_dir().join("moradesk-device-id")
    }

    fn generate_random_hex_16() -> String {
        let mut seed_bytes = [0u8; 32];
        #[cfg(unix)]
        let filled = {
            if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
                use std::io::Read;
                f.read_exact(&mut seed_bytes[..16]).is_ok()
            } else {
                false
            }
        };
        #[cfg(not(unix))]
        let filled = false;
        if !filled {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            seed_bytes[..16].copy_from_slice(&nanos.to_le_bytes());
        }
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        hasher.write(&seed_bytes[..16]);
        seed_bytes[16..24].copy_from_slice(&hasher.finish().to_le_bytes());
        seed_bytes[24..32].copy_from_slice(&local_hostname().as_bytes().len().to_le_bytes());
        let digest = sha256(&seed_bytes);
        let mut hex = String::with_capacity(32);
        for b in &digest[..16] {
            hex.push_str(&format!("{b:02x}"));
        }
        hex
    }

    fn fallback_persistent_seed() -> Option<String> {
        if let Ok(android_id) = std::env::var("ANDROID_ID") {
            let clean = android_id.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        let path = fallback_seed_path();
        if let Ok(raw) = std::fs::read_to_string(&path) {
            let clean = raw.trim().to_ascii_lowercase();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let seed = generate_random_hex_16();
        match std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
        {
            Ok(mut f) => {
                let _ = writeln!(f, "{seed}");
                Some(seed)
            }
            Err(_) => std::fs::read_to_string(&path)
                .ok()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty()),
        }
    }

    fn resolve_seed() -> String {
        if let Some(lock) = SEED_HINT.get() {
            if let Ok(g) = lock.read() {
                if let Some(s) = g.as_deref() {
                    if !s.is_empty() {
                        return s.to_string();
                    }
                }
            }
        }
        #[cfg(all(target_os = "linux", not(target_env = "ohos")))]
        if let Some(id) = linux_machine_id() {
            return id;
        }
        #[cfg(target_os = "windows")]
        if let Some(guid) = windows_machine_guid() {
            return guid;
        }
        fallback_persistent_seed().unwrap_or_else(|| local_hostname().to_ascii_lowercase())
    }

    /// 返回当前机器的稳定匿名指纹 ID（`md-<16位十六进制>`），不会暴露原始系统 GUID。
    pub fn local_device_id() -> &'static str {
        static DEVICE_ID: OnceLock<String> = OnceLock::new();
        DEVICE_ID.get_or_init(|| {
            let seed = resolve_seed();
            fingerprint_hex("md", format!("moradesk-device-id-v1:{seed}").as_bytes())
        })
    }

    /// 计算当前身份下的设备指纹 ID（支持在运行时注入 `set_identity_hint` 之后动态读取）。
    pub fn current_device_id() -> String {
        if SEED_HINT.get().is_some_and(|l| l.read().is_ok_and(|g| g.is_some())) {
            let seed = resolve_seed();
            return fingerprint_hex("md", format!("moradesk-device-id-v1:{seed}").as_bytes());
        }
        local_device_id().to_string()
    }
}

/// MDS2 包传输。实现负责收发原始数据报（含 MTU 约束）；加密/分片由 wire 层处理。
pub trait Transport: Send {
    /// 发送一个数据报（≤ ~1400 字节，wire 层保证）。
    fn send_packet(&mut self, buf: &[u8]) -> io::Result<()>;
    /// 接收一个数据报到 buf，返回长度。阻塞至有数据或超时（由实现配置）。
    fn recv_packet(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    /// 对端地址（已连接/learned）。
    fn peer(&self) -> Option<std::net::SocketAddr>;
}

/// 确定性丢包注入（xorshift64），验证 FEC/恢复行为用。
pub struct LossInjector {
    pub rate_per_mille: u32,
    state: u64,
}

impl LossInjector {
    pub fn new(rate_per_mille: u32, seed: u64) -> Self {
        Self {
            rate_per_mille,
            state: seed.max(1),
        }
    }
    pub fn drop(&mut self) -> bool {
        if self.rate_per_mille == 0 {
            return false;
        }
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        ((self.state % 1000) as u32) < self.rate_per_mille
    }
}

pub struct UdpTransport {
    sock: Arc<UdpSocket>,
    sender: UdpSender,
    recv_loss: LossInjector,
    counters: TransportCounters,
    measured_since: Instant,
}

/// Full measurement interval, UDP payload only (no IP/UDP headers). Successful
/// submission is not delivery. Receive counts include packets dropped by injection.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct TransportCounters {
    pub elapsed_us: u64,
    pub send_attempt_packets: u64,
    pub send_attempt_bytes: u64,
    pub send_submitted_packets: u64,
    pub send_submitted_bytes: u64,
    pub send_injected_packets: u64,
    pub send_injected_bytes: u64,
    pub send_error_packets: u64,
    pub recv_socket_packets: u64,
    pub recv_socket_bytes: u64,
    pub recv_injected_packets: u64,
    pub recv_injected_bytes: u64,
    pub recv_delivered_packets: u64,
    pub recv_delivered_bytes: u64,
    pub send_submitted_bps: Option<f64>,
    pub recv_socket_bps: Option<f64>,
}

/// Bounded headroom for 4K video AU/FEC bursts while synchronous decoding is
/// busy. This is capacity, not a wait-for-full jitter buffer.
const VIDEO_RECV_BUFFER_BYTES: usize = 8 * 1024 * 1024;
const VIDEO_SEND_BUFFER_BYTES: usize = 4 * 1024 * 1024;

fn configure_video_buffers(sock: &UdpSocket) -> io::Result<()> {
    let socket = socket2::SockRef::from(sock);
    socket.set_recv_buffer_size(VIDEO_RECV_BUFFER_BYTES)?;
    // Send buffer enlargement avoids EAGAIN/drops on 4K/120fps keyframe bursts.
    let _ = socket.set_send_buffer_size(VIDEO_SEND_BUFFER_BYTES);
    // Linux reports doubled accounting space; other platforms may clamp the
    // request. Report reality rather than silently claiming the requested size.
    eprintln!(
        "[transport] UDP buffers recv={}(req {}) send={}(req {}) bytes (OS accounting)",
        socket.recv_buffer_size()?,
        VIDEO_RECV_BUFFER_BYTES,
        socket.send_buffer_size().unwrap_or(0),
        VIDEO_SEND_BUFFER_BYTES,
    );
    Ok(())
}

/// Windows UDP 默认把 ICMP port-unreachable 报成 WSAECONNRESET，会毒化后续收发
/// （主控死亡后被控端连续"发送失败"误杀会话）。流式场景统一关闭该行为。
#[cfg(windows)]
fn disable_connreset(sock: &UdpSocket) {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{WSAIoctl, SIO_UDP_CONNRESET, SOCKET};
    unsafe {
        let mut enabled: i32 = 0; // FALSE
        let mut ret = 0u32;
        WSAIoctl(
            sock.as_raw_socket() as SOCKET,
            SIO_UDP_CONNRESET,
            &mut enabled as *mut i32 as *mut core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut ret,
            std::ptr::null_mut(),
            None,
        );
    }
}

#[cfg(not(windows))]
fn disable_connreset(_sock: &UdpSocket) {}

impl UdpTransport {
    /// host 侧：绑定（0.0.0.0:port 对外服务），等待 client 首包学习对端（免鉴权直连）。
    pub fn bind_local(addr: &str, loss_seed: u64) -> io::Result<Self> {
        let sock = UdpSocket::bind(addr)?;
        configure_video_buffers(&sock)?;
        disable_connreset(&sock);
        sock.set_read_timeout(Some(Duration::from_millis(50)))?;
        let sock = Arc::new(sock);
        Ok(Self {
            sender: UdpSender::new(sock.clone(), None, loss_seed),
            sock,
            recv_loss: LossInjector::new(0, loss_seed),
            counters: TransportCounters::default(),
            measured_since: Instant::now(),
        })
    }

    /// 连接到指定 host（client 侧）。
    pub fn connect(host: std::net::SocketAddr, loss_seed: u64) -> io::Result<Self> {
        let sock = UdpSocket::bind("0.0.0.0:0")?;
        configure_video_buffers(&sock)?;
        disable_connreset(&sock);
        sock.connect(host)?;
        sock.set_read_timeout(Some(Duration::from_millis(50)))?;
        let sock = Arc::new(sock);
        Ok(Self {
            sender: UdpSender::new(sock.clone(), Some(host), loss_seed),
            sock,
            recv_loss: LossInjector::new(0, loss_seed),
            counters: TransportCounters::default(),
            measured_since: Instant::now(),
        })
    }

    pub fn configure_loss(&mut self, send_pm: u32, recv_pm: u32) {
        self.sender.configure_loss(send_pm);
        self.recv_loss.rate_per_mille = recv_pm;
    }

    /// Start a new local measurement interval; does not reset injector state.
    pub fn reset_counters(&mut self) {
        self.counters = TransportCounters::default();
        self.sender.reset_counters();
        self.measured_since = Instant::now();
    }

    pub fn counters(&self) -> TransportCounters {
        let mut c = self.sender.counters();
        c.recv_socket_packets = self.counters.recv_socket_packets;
        c.recv_socket_bytes = self.counters.recv_socket_bytes;
        c.recv_injected_packets = self.counters.recv_injected_packets;
        c.recv_injected_bytes = self.counters.recv_injected_bytes;
        c.recv_delivered_packets = self.counters.recv_delivered_packets;
        c.recv_delivered_bytes = self.counters.recv_delivered_bytes;
        c.elapsed_us = self.measured_since.elapsed().as_micros() as u64;
        let bps = |bytes: u64| {
            (c.elapsed_us > 0).then(|| bytes as f64 * 8_000_000.0 / c.elapsed_us as f64)
        };
        c.send_submitted_bps = bps(c.send_submitted_bytes);
        c.recv_socket_bps = bps(c.recv_socket_bytes);
        c
    }

    fn receive_injected(&mut self, n: usize) -> bool {
        self.counters.recv_socket_packets += 1;
        self.counters.recv_socket_bytes += n as u64;
        if self.recv_loss.drop() {
            self.counters.recv_injected_packets += 1;
            self.counters.recv_injected_bytes += n as u64;
            true
        } else {
            self.counters.recv_delivered_packets += 1;
            self.counters.recv_delivered_bytes += n as u64;
            false
        }
    }

    /// Send-only handle sharing socket, peer, loss injector and counters.
    /// Blocking receives and decoding do not acquire the send lock.
    pub fn sender(&self) -> UdpSender {
        self.sender.clone()
    }

    /// 显式指定对端（回环/测试布线用；运行时首包学习仍然生效）。
    pub fn learn_peer(&mut self, addr: std::net::SocketAddr) {
        self.sender.learn_peer(addr);
    }

    pub fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.sock.local_addr()
    }

    /// 流媒体期间的短超时：流循环里每帧先排空控制包，长超时会把帧周期拉满。
    pub fn set_read_timeout(&self, d: Duration) -> io::Result<()> {
        self.sock.set_read_timeout(Some(d))
    }
}

impl UdpTransport {
    /// 带源地址的接收（不学习对端）。
    pub fn recv_packet_from(
        &mut self,
        buf: &mut [u8],
    ) -> io::Result<(usize, std::net::SocketAddr)> {
        loop {
            match self.sock.recv_from(buf) {
                Ok((n, from)) => {
                    if self.receive_injected(n) {
                        continue;
                    }
                    return Ok((n, from));
                }
                Err(e) => {
                    if matches!(e.raw_os_error(), Some(10060) | Some(10054)) {
                        return Err(io::Error::new(io::ErrorKind::WouldBlock, "udp transient"));
                    }
                    return Err(e);
                }
            }
        }
    }

    /// 定向发送（探测/握手回包用；不依赖会话对端）。
    pub fn send_packet_to(&mut self, buf: &[u8], to: std::net::SocketAddr) -> io::Result<()> {
        // Directed discovery/handshake sends retain their injection-free semantics.
        self.sender.send_packet_to(buf, to)
    }
}

impl Transport for UdpTransport {
    fn send_packet(&mut self, buf: &[u8]) -> io::Result<()> {
        self.sender.send_packet(buf)
    }

    fn recv_packet(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.sock.recv_from(buf) {
                Ok((n, _from)) => {
                    // 注意：不再自动学习对端——由 host_handshake 在收到 Hello 时显式
                    // learn_peer（否则探测 socket 会抢占会话对端，回包进黑洞）
                    if self.receive_injected(n) {
                        continue;
                    }
                    return Ok(n);
                }
                Err(e) => {
                    // Windows 陷阱：读超时=WSAETIMEDOUT(10060)；UDP socket 被 ICMP
                    // port-unreachable 毒化后持续报 WSAECONNRESET(10054)——都归一为
                    // WouldBlock 语义，忽略即可（未 connect socket 不该因 ICMP 终止）
                    if matches!(e.raw_os_error(), Some(10060) | Some(10054)) {
                        return Err(io::Error::new(io::ErrorKind::WouldBlock, "udp transient"));
                    }
                    return Err(e);
                }
            }
        }
    }

    fn peer(&self) -> Option<std::net::SocketAddr> {
        self.sender.peer()
    }
}

/// 控制面消息（Kind::Control 携带，JSON 编码——控制面可以宽松，媒体面保持二进制）。
pub mod control {
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum CursorShape {
        #[default]
        Default,
        Hidden,
        ContextMenu,
        Help,
        Pointer,
        Progress,
        Wait,
        Cell,
        Crosshair,
        Text,
        Move,
        NotAllowed,
        Grab,
        Grabbing,
        EwResize,
        NsResize,
        NeswResize,
        NwseResize,
    }

    #[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum AudioMode {
        #[default]
        Viewer,
        Host,
        Both,
    }

    impl AudioMode {
        pub fn parse_cli(s: &str) -> Result<Self, String> {
            match s.trim().to_ascii_lowercase().as_str() {
                "viewer" | "controller" | "local" => Ok(Self::Viewer),
                "host" | "remote" => Ok(Self::Host),
                "both" => Ok(Self::Both),
                other => Err(format!(
                    "未知声音模式 {other}，可选值: viewer（控制机发声）| host（主机发声）| both（同时发声）"
                )),
            }
        }

        pub fn as_str(self) -> &'static str {
            match self {
                Self::Viewer => "viewer",
                Self::Host => "host",
                Self::Both => "both",
            }
        }

        pub fn label_zh(self) -> &'static str {
            match self {
                Self::Viewer => "控制机发声",
                Self::Host => "主机发声",
                Self::Both => "同时发声",
            }
        }

        pub fn next(self) -> Self {
            match self {
                Self::Viewer => Self::Host,
                Self::Host => Self::Both,
                Self::Both => Self::Viewer,
            }
        }

        pub fn streams_to_viewer(self) -> bool {
            matches!(self, Self::Viewer | Self::Both)
        }
    }

    #[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
    pub struct DisplayInfo {
        pub name: String,
        pub width: u32,
        pub height: u32,
        pub hz: Option<u32>,
        pub primary: bool,
    }

    /// Return displays in canonical slot order: `@1` is the primary display
    /// (or index 0), followed by remaining non-virtual outputs, then `Virtual-*`.
    pub fn ordered_displays(displays: &[DisplayInfo]) -> Vec<&DisplayInfo> {
        if displays.is_empty() {
            return Vec::new();
        }
        let primary_idx = displays.iter().position(|d| d.primary).unwrap_or(0);
        let mut out = Vec::with_capacity(displays.len());
        out.push(&displays[primary_idx]);
        for (i, d) in displays.iter().enumerate() {
            if i != primary_idx && !d.name.starts_with("Virtual-") {
                out.push(d);
            }
        }
        for (i, d) in displays.iter().enumerate() {
            if i != primary_idx && d.name.starts_with("Virtual-") {
                out.push(d);
            }
        }
        out
    }

    /// Resolve a symbolic slot (`"@1"`/`"primary"`, `"@2"`/`"secondary"`) or
    /// case-insensitive display name against active `DisplayInfo` entries.
    pub fn resolve_display_slot(displays: &[DisplayInfo], spec: &str) -> Option<String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        let ordered = ordered_displays(displays);
        match trimmed.to_ascii_lowercase().as_str() {
            "@1" | "primary" => return ordered.first().map(|d| d.name.clone()),
            "@2" | "secondary" => return ordered.get(1).map(|d| d.name.clone()),
            _ => {}
        }
        if let Some(rest) = trimmed.strip_prefix('@') {
            if let Ok(slot) = rest.parse::<usize>() {
                if slot >= 1 {
                    return ordered.get(slot - 1).map(|d| d.name.clone());
                }
            }
        }
        displays
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(trimmed))
            .map(|d| d.name.clone())
    }

    /// Map normalized viewer pointer `(x, y)` in `0..=65535` within a target
    /// monitor rectangle `(dx, dy, dw, dh)` into Windows
    /// `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` `0..=65535` coordinates
    /// across virtual desktop bounds `(vx, vy, vw, vh)`.
    pub fn map_pointer_to_virtual_desktop(
        x: u16,
        y: u16,
        display: (i32, i32, u32, u32),
        vdesk: (i32, i32, i32, i32),
    ) -> (i32, i32) {
        let (dx, dy, dw, dh) = display;
        let (vx, vy, vw, vh) = vdesk;
        let span_x = i64::from(dw.saturating_sub(1));
        let span_y = i64::from(dh.saturating_sub(1));
        let px = i64::from(dx) + (i64::from(x) * span_x + 32767) / 65535;
        let py = i64::from(dy) + (i64::from(y) * span_y + 32767) / 65535;
        let vw = i64::from(vw.max(1));
        let vh = i64::from(vh.max(1));
        // Add +32768 rounding bias so Win32's truncation `(abs * vw) / 65536` lands
        // cleanly back on pixel center `px` even at monitor edges.
        let abs_x = (((px - i64::from(vx)) * 65536 + 32768) / vw).clamp(0, 65535) as i32;
        let abs_y = (((py - i64::from(vy)) * 65536 + 32768) / vh).clamp(0, 65535) as i32;
        (abs_x, abs_y)
    }

    #[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum VirtualDisplayMode {
        #[default]
        Off,
        Extend,
        Exclusive,
    }

    impl VirtualDisplayMode {
        pub fn parse_cli(s: &str) -> Result<Self, String> {
            match s.trim().to_ascii_lowercase().as_str() {
                "off" | "keep" | "none" => Ok(Self::Off),
                "extend" | "extend_virtual" => Ok(Self::Extend),
                "exclusive" | "exclusive_virtual" | "privacy" => Ok(Self::Exclusive),
                other => Err(format!(
                    "无效 virtual-display-mode '{other}'，可选: off | extend | exclusive"
                )),
            }
        }

        pub fn as_str(self) -> &'static str {
            match self {
                Self::Off => "off",
                Self::Extend => "extend",
                Self::Exclusive => "exclusive",
            }
        }

        pub fn label_zh(self) -> &'static str {
            match self {
                Self::Off => "沿用现有屏幕",
                Self::Extend => "扩展虚拟屏",
                Self::Exclusive => "专属虚拟屏（关物理屏）",
            }
        }

        pub fn is_enabled(self) -> bool {
            !matches!(self, Self::Off)
        }
    }

    #[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum ScalePolicy {
        #[default]
        Auto,
        Keep,
        Fixed(u16),
    }

    impl ScalePolicy {
        pub fn parse_cli(raw: &str) -> Result<Self, String> {
            let trimmed = raw.trim().trim_end_matches('%').trim();
            match trimmed.to_ascii_lowercase().as_str() {
                "auto" => Ok(Self::Auto),
                "keep" | "off" | "preserve" => Ok(Self::Keep),
                other => {
                    if let Ok(pct) = other.parse::<u16>() {
                        if (100..=350).contains(&pct) {
                            return Ok(Self::Fixed(pct));
                        }
                    }
                    Err(format!(
                        "无效的缩放策略 {raw:?}（可选 auto | keep | 100..=350）"
                    ))
                }
            }
        }

        pub fn to_config_str(self) -> String {
            match self {
                Self::Auto => "auto".to_string(),
                Self::Keep => "keep".to_string(),
                Self::Fixed(pct) => pct.to_string(),
            }
        }

        pub fn resolve_scale(self, window_scale: Option<u16>) -> Option<u16> {
            match self {
                Self::Auto => window_scale,
                Self::Keep => None,
                Self::Fixed(pct) => Some(pct),
            }
        }
    }

    #[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    pub enum PhoneAction {
        Back,
        Home,
        Recents,
        Notifications,
        QuickSettings,
        ToggleScreenPower,
        ScreenOff,
        ScreenOn,
        Rotate,
        VolumeUp,
        VolumeDown,
        Power,
    }

    #[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum VideoCodec {
        #[default]
        H264,
        Hevc,
    }

    impl VideoCodec {
        pub fn as_str(self) -> &'static str {
            match self {
                Self::H264 => "h264",
                Self::Hevc => "hevc",
            }
        }

        pub fn is_hevc(self) -> bool {
            matches!(self, Self::Hevc)
        }
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct HelloPrefs {
        pub fps: Option<u32>,
        pub bitrate: Option<u32>,
        pub parity: Option<u8>,
        pub display: Option<String>,
        pub width: Option<u16>,
        pub height: Option<u16>,
        pub audio_mode: Option<AudioMode>,
        pub virtual_display_mode: Option<VirtualDisplayMode>,
        pub virtual_displays: Option<u8>,
        pub codecs: Option<Vec<VideoCodec>>,
        pub input_only: bool,
    }

    /// 控制面消息。`t` 标签必带：无标签 JSON 时 Refresh/Ping{v} 会把
    /// Hello{v,fps,…} 误解析掉（serde 忽略多余字段），新主控 Hello 被吞 → 抢占失效。
    #[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
    #[serde(tag = "t", rename_all = "snake_case")]
    pub enum Msg {
        /// client → host：请求会话
        Hello {
            v: u8,
            fps: u32,
            bitrate: u32,
            parity: u8,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            display: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            width: Option<u16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            height: Option<u16>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            audio_mode: Option<AudioMode>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            virtual_display_mode: Option<VirtualDisplayMode>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            virtual_displays: Option<u8>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            codecs: Option<Vec<VideoCodec>>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            input_only: Option<bool>,
        },
        /// host → client：实际采用的会话配置（几何以 host 实际采集为准）
        Config {
            v: u8,
            w: u16,
            h: u16,
            fps: u32,
            bitrate: u32,
            parity: u8,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            platform: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            codec: Option<VideoCodec>,
        },
        Close {
            reason: String,
        },
        /// client → host：请求 IDR（接收侧检测到不可恢复丢失时发送；调用方负责 100ms 节流）
        Refresh {
            v: u8,
        },
        /// client → host：分片级 NACK 重传请求（仅补发缺失数据片，避免整帧丢弃与 IDR 冻结）
        Nack {
            v: u8,
            frame_id: u32,
            shards: Vec<u16>,
        },
        /// client → host：存在探测（mDNS 不可用网络的单播发现；不建会话）
        Ping {
            v: u8,
        },
        /// host → client：探测响应（含被控能力、机器匿名 ID / 主机名 / 平台类型）
        Pong {
            v: u8,
            w: u16,
            h: u16,
            fps: u32,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            device_id: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            hostname: Option<String>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            platform: Option<String>,
        },
        /// host → client：当前远端光标形状
        Cursor {
            v: u8,
            shape: CursorShape,
        },
        /// host → client：被控端可用显示输出列表及当前激活源
        Displays {
            v: u8,
            displays: Vec<DisplayInfo>,
            active: String,
        },
        /// client → host：切换采集显示源（或 "next" 顺切）
        SelectDisplay {
            v: u8,
            name: String,
        },
        /// client → host：请求切换当前显示源分辨率（可选附带 DPI 缩放百分比，如 175）
        SetResolution {
            v: u8,
            w: u16,
            h: u16,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            scale: Option<u16>,
        },
        /// client → host：切换声音输出模式（控制机发声 / 主机发声 / 同时发声）
        SetAudioMode {
            v: u8,
            mode: AudioMode,
        },
        /// client → host：会话内实时调整串流参数（帧率 / 码率上限 / FEC 冗余），免重连热生效
        SetStreamParams {
            v: u8,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            fps: Option<u32>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            bitrate: Option<u32>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            parity: Option<u8>,
        },
        /// 双向：UTF-8 文本剪贴板分片
        ClipboardChunk {
            v: u8,
            id: u32,
            idx: u16,
            total: u16,
            data: String,
        },
        /// 双向：文本剪贴板完整接收确认
        ClipboardAck {
            v: u8,
            id: u32,
        },
        /// client → host：移动端专属控制指令（返回/桌面/多任务/息屏控机/旋转/音量等）
        PhoneControl {
            v: u8,
            action: PhoneAction,
        },
        /// client → host：动态开关画面内光标采集（相对鼠标锁定时开启，退出时关闭以避免双光标）
        SetCaptureCursor {
            v: u8,
            enabled: bool,
        },
    }

    impl Msg {
        pub fn config(w: u16, h: u16, fps: u32, bitrate: u32, parity: u8) -> Self {
            Self::config_with_codec(w, h, fps, bitrate, parity, None)
        }

        pub fn config_with_codec(
            w: u16,
            h: u16,
            fps: u32,
            bitrate: u32,
            parity: u8,
            codec: Option<VideoCodec>,
        ) -> Self {
            Self::Config {
                v: 1,
                w,
                h,
                fps,
                bitrate,
                parity,
                platform: crate::identity::current_platform_opt(),
                codec,
            }
        }

        pub fn pong(w: u16, h: u16, fps: u32) -> Self {
            Self::pong_with_platform(w, h, fps, None)
        }

        pub fn pong_with_platform(w: u16, h: u16, fps: u32, platform: Option<&str>) -> Self {
            let plat = platform
                .and_then(crate::identity::normalize_platform)
                .map(ToString::to_string)
                .or_else(crate::identity::current_platform_opt);
            Self::Pong {
                v: 1,
                w,
                h,
                fps,
                device_id: Some(crate::identity::current_device_id()),
                hostname: Some(crate::identity::local_hostname()),
                platform: plat,
            }
        }
    }

    pub fn encode(m: &Msg) -> Vec<u8> {
        serde_json::to_vec(m).expect("控制消息序列化不失败")
    }

    pub fn decode(body: &[u8]) -> Option<Msg> {
        serde_json::from_slice(body).ok()
    }
}

/// 接收端分片级 NACK 节流器：按 `(frame_id, shard_idx)` 限制单分片重传冷却（默认 25ms）
/// 与最多重试次数（默认 2 次），避免弱网丢包放大成控制面风暴。
pub struct NackTracker {
    entries: std::collections::HashMap<(u32, u16), (Instant, u8)>,
    cooldown: Duration,
    max_retries: u8,
}

impl Default for NackTracker {
    fn default() -> Self {
        Self::new(Duration::from_millis(25), 2)
    }
}

impl NackTracker {
    pub fn new(cooldown: Duration, max_retries: u8) -> Self {
        Self {
            entries: std::collections::HashMap::with_capacity(64),
            cooldown,
            max_retries,
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// 过滤出本次允许发送 NACK 的缺失分片并更新重试计数。
    pub fn collect_nacks(
        &mut self,
        missing: &[(u32, Vec<u16>)],
        now: Instant,
    ) -> Vec<control::Msg> {
        if self.entries.len() > 256 {
            let expire = self.cooldown.saturating_mul(16).max(Duration::from_secs(1));
            self.entries
                .retain(|_, (last, _)| now.saturating_duration_since(*last) < expire);
        }
        let mut msgs = Vec::new();
        for (frame_id, shards) in missing {
            let mut due = Vec::new();
            for &idx in shards {
                let entry = self
                    .entries
                    .entry((*frame_id, idx))
                    .or_insert((now - self.cooldown, 0));
                if entry.1 < self.max_retries
                    && now.saturating_duration_since(entry.0) >= self.cooldown
                {
                    entry.0 = now;
                    entry.1 = entry.1.saturating_add(1);
                    due.push(idx);
                }
            }
            if !due.is_empty() {
                msgs.push(control::Msg::Nack {
                    v: 1,
                    frame_id: *frame_id,
                    shards: due,
                });
            }
        }
        msgs
    }
}

/// 采集还没起来时也回答发现 Ping。不学习对端，不接受 Hello。
pub fn answer_discovery_pings(
    tp: &mut UdpTransport,
    opener: &mut Opener,
    sealer: &mut Sealer,
    fps: u32,
    dims: (u16, u16),
    timeout: Duration,
) -> io::Result<()> {
    answer_discovery_pings_with_platform(tp, opener, sealer, fps, dims, timeout, None)
}

/// 同 `answer_discovery_pings`，允许显式覆写回报的平台标识。
pub fn answer_discovery_pings_with_platform(
    tp: &mut UdpTransport,
    opener: &mut Opener,
    sealer: &mut Sealer,
    fps: u32,
    dims: (u16, u16),
    timeout: Duration,
    platform: Option<&str>,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut rbuf = vec![0u8; 2048];
    while Instant::now() < deadline {
        match tp.recv_packet_from(&mut rbuf) {
            Ok((n, from)) => {
                let Ok((kind, body)) = opener.open(&rbuf[..n]) else {
                    continue;
                };
                if kind != Kind::Control {
                    continue;
                }
                if matches!(control::decode(&body), Some(control::Msg::Ping { .. })) {
                    let pong = control::Msg::pong_with_platform(dims.0, dims.1, fps, platform);
                    let mut pkt = Vec::with_capacity(256);
                    sealer.seal(Kind::Control, &control::encode(&pong), &mut pkt);
                    let _ = tp.send_packet_to(&pkt, from);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// host 侧握手：等待 HELLO（期间忽略一切非控制包），并回 CONFIG。
pub fn host_handshake(
    tp: &mut UdpTransport,
    opener: &mut Opener,
    sealer: &mut Sealer,
    fps: u32,
    bitrate: u32,
    parity: u8,
    dims: (u16, u16),
    timeout: Duration,
) -> io::Result<control::Msg> {
    let (from, prefs) = wait_host_hello(tp, opener, sealer, fps, dims, timeout)?;
    let _ = prefs;
    let cfg = control::Msg::config(dims.0, dims.1, fps, bitrate, parity);
    let mut pkt = Vec::with_capacity(256);
    sealer.seal(Kind::Control, &control::encode(&cfg), &mut pkt);
    tp.send_packet_to(&pkt, from)?;
    Ok(cfg)
}

/// host 侧等待 HELLO（学对端地址、回答 Ping 探测，返回对端地址及请求偏好）。
pub fn wait_host_hello(
    tp: &mut UdpTransport,
    opener: &mut Opener,
    sealer: &mut Sealer,
    fps: u32,
    dims: (u16, u16),
    timeout: Duration,
) -> io::Result<(std::net::SocketAddr, control::HelloPrefs)> {
    wait_host_hello_with_platform(tp, opener, sealer, fps, dims, timeout, None)
}

/// 同 `wait_host_hello`，允许显式覆写 Ping 探测响应的平台标识。
pub fn wait_host_hello_with_platform(
    tp: &mut UdpTransport,
    opener: &mut Opener,
    sealer: &mut Sealer,
    fps: u32,
    dims: (u16, u16),
    timeout: Duration,
    platform: Option<&str>,
) -> io::Result<(std::net::SocketAddr, control::HelloPrefs)> {
    let deadline = std::time::Instant::now() + timeout;
    let mut rbuf = vec![0u8; 2048];
    loop {
        if std::time::Instant::now() > deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "等待 HELLO 超时"));
        }
        match tp.recv_packet_from(&mut rbuf) {
            Ok((n, from)) => {
                let Ok((kind, body)) = opener.open(&rbuf[..n]) else {
                    continue;
                };
                match kind {
                    Kind::Control => {
                        match control::decode(&body) {
                            // Hello 才切换会话对端（探测 Ping 不得抢占）
                            Some(control::Msg::Hello {
                                fps,
                                bitrate,
                                parity,
                                display,
                                width,
                                height,
                                audio_mode,
                                virtual_display_mode,
                                virtual_displays,
                                codecs,
                                input_only,
                                ..
                            }) => {
                                tp.learn_peer(from);
                                return Ok((
                                    from,
                                    control::HelloPrefs {
                                        fps: (fps > 0).then_some(fps),
                                        bitrate: (bitrate > 0).then_some(bitrate),
                                        parity: Some(parity),
                                        display,
                                        width,
                                        height,
                                        audio_mode,
                                        virtual_display_mode,
                                        virtual_displays,
                                        codecs,
                                        input_only: input_only.unwrap_or(false),
                                    },
                                ));
                            }
                            // 单播发现探测：原路回 Pong，不建会话、不动对端
                            Some(control::Msg::Ping { .. }) => {
                                let pong = control::Msg::pong_with_platform(
                                    dims.0, dims.1, fps, platform,
                                );
                                let mut pkt = Vec::with_capacity(256);
                                sealer.seal(Kind::Control, &control::encode(&pong), &mut pkt);
                                let _ = tp.send_packet_to(&pkt, from);
                            }
                            _ => {}
                        }
                    }
                    _ => continue, // 握手期忽略媒体包
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
    }
}

/// client 侧握手：重发 HELLO 直到收到 CONFIG（host 可能丢包，幂等重试）。
pub fn client_handshake(
    tp: &mut UdpTransport,
    sealer: &mut Sealer,
    opener: &mut Opener,
    hello: &control::Msg,
    timeout: Duration,
) -> io::Result<control::Msg> {
    let deadline = std::time::Instant::now() + timeout;
    let mut rbuf = vec![0u8; 2048];
    let mut pkt = Vec::with_capacity(256);
    let mut last_send = std::time::Instant::now() - Duration::from_secs(1);
    loop {
        if std::time::Instant::now() > deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "等待 CONFIG 超时"));
        }
        if last_send.elapsed() >= Duration::from_millis(200) {
            last_send = std::time::Instant::now();
            pkt.clear();
            sealer.seal(Kind::Control, &control::encode(hello), &mut pkt);
            tp.send_packet(&pkt)?;
        }
        match tp.recv_packet(&mut rbuf) {
            Ok(n) => {
                let Ok((kind, body)) = opener.open(&rbuf[..n]) else {
                    continue;
                };
                if kind == Kind::Control {
                    match control::decode(&body) {
                        Some(cfg @ control::Msg::Config { .. }) => return Ok(cfg),
                        Some(control::Msg::Close { reason }) => {
                            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, reason));
                        }
                        _ => {}
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::control::{map_pointer_to_virtual_desktop, resolve_display_slot, DisplayInfo};

    fn disp(name: &str, w: u32, h: u32, primary: bool) -> DisplayInfo {
        DisplayInfo {
            name: name.into(),
            width: w,
            height: h,
            hz: Some(60),
            primary,
        }
    }

    #[test]
    fn maps_pointer_across_side_by_side_monitors() {
        let vdesk = (0, 0, 3840, 1080);
        let left = (0, 0, 1920, 1080);
        let right = (1920, 0, 1920, 1080);

        let (ax0, ay0) = map_pointer_to_virtual_desktop(0, 0, left, vdesk);
        assert_eq!((ax0 * 3840) / 65536, 0);
        assert_eq!((ay0 * 1080) / 65536, 0);

        let (ax1, ay1) = map_pointer_to_virtual_desktop(u16::MAX, u16::MAX, left, vdesk);
        assert_eq!((ax1 * 3840) / 65536, 1919);
        assert_eq!((ay1 * 1080) / 65536, 1079);

        let (bx0, _) = map_pointer_to_virtual_desktop(0, 0, right, vdesk);
        assert_eq!((bx0 * 3840) / 65536, 1920);
        let (bx1, _) = map_pointer_to_virtual_desktop(u16::MAX, u16::MAX, right, vdesk);
        assert_eq!((bx1 * 3840) / 65536, 3839);
    }

    #[test]
    fn maps_pointer_with_negative_secondary_origin() {
        let vdesk = (-1920, 0, 4480, 1440);
        let left_secondary = (-1920, 0, 1920, 1080);
        let main_monitor = (0, 0, 2560, 1440);

        let (lx, _) = map_pointer_to_virtual_desktop(0, 0, left_secondary, vdesk);
        assert_eq!(-1920 + (lx * 4480) / 65536, -1920);
        let (rx, _) = map_pointer_to_virtual_desktop(u16::MAX, 0, left_secondary, vdesk);
        assert_eq!(-1920 + (rx * 4480) / 65536, -1);

        let (mx, my) = map_pointer_to_virtual_desktop(0, u16::MAX, main_monitor, vdesk);
        assert_eq!(-1920 + (mx * 4480) / 65536, 0);
        assert_eq!((my * 1440) / 65536, 1439);
    }

    #[test]
    fn resolves_symbolic_slots_and_deprioritizes_virtual_outputs() {
        let displays = vec![
            disp("DP-3", 3840, 2160, false),
            disp("Virtual-1", 1024, 768, false),
            disp("DP-4", 3840, 2160, true),
        ];
        assert_eq!(
            resolve_display_slot(&displays, "@1").as_deref(),
            Some("DP-4")
        );
        assert_eq!(
            resolve_display_slot(&displays, "primary").as_deref(),
            Some("DP-4")
        );
        assert_eq!(
            resolve_display_slot(&displays, "@2").as_deref(),
            Some("DP-3")
        );
        assert_eq!(
            resolve_display_slot(&displays, "secondary").as_deref(),
            Some("DP-3")
        );
        assert_eq!(
            resolve_display_slot(&displays, "@3").as_deref(),
            Some("Virtual-1")
        );
        assert_eq!(
            resolve_display_slot(&displays, "dp-3").as_deref(),
            Some("DP-3")
        );

        let single = vec![disp(r"\\.\DISPLAY1", 1920, 1080, true)];
        assert_eq!(
            resolve_display_slot(&single, "@1").as_deref(),
            Some(r"\\.\DISPLAY1")
        );
        assert_eq!(resolve_display_slot(&single, "@2"), None);
        assert_eq!(resolve_display_slot(&single, "   "), None);
    }

    #[test]
    fn scale_policy_parses_formats_and_resolves() {
        use super::control::ScalePolicy;

        assert_eq!(ScalePolicy::parse_cli(" auto "), Ok(ScalePolicy::Auto));
        assert_eq!(ScalePolicy::parse_cli("KEEP"), Ok(ScalePolicy::Keep));
        assert_eq!(ScalePolicy::parse_cli("150"), Ok(ScalePolicy::Fixed(150)));
        assert_eq!(ScalePolicy::parse_cli("175%"), Ok(ScalePolicy::Fixed(175)));
        assert!(ScalePolicy::parse_cli("50").is_err());
        assert!(ScalePolicy::parse_cli("400").is_err());
        assert!(ScalePolicy::parse_cli("abc").is_err());

        assert_eq!(ScalePolicy::Auto.to_config_str(), "auto");
        assert_eq!(ScalePolicy::Keep.to_config_str(), "keep");
        assert_eq!(ScalePolicy::Fixed(200).to_config_str(), "200");

        assert_eq!(ScalePolicy::Auto.resolve_scale(Some(175)), Some(175));
        assert_eq!(ScalePolicy::Auto.resolve_scale(None), None);
        assert_eq!(ScalePolicy::Keep.resolve_scale(Some(175)), None);
        assert_eq!(ScalePolicy::Fixed(150).resolve_scale(Some(175)), Some(150));
    }

    #[test]
    fn sha256_and_device_identity_and_pong_backcompat() {
        use super::{control, identity};

        let hex_of = |bytes: &[u8]| -> String {
            identity::sha256(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        assert_eq!(
            hex_of(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_of(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let id1 = identity::local_device_id();
        let id2 = identity::local_device_id();
        assert_eq!(id1, id2);
        assert!(id1.starts_with("md-"));
        assert_eq!(id1.len(), 19);

        let legacy = br#"{"t":"pong","v":1,"w":1920,"h":1080,"fps":60}"#;
        let decoded_legacy = control::decode(legacy).expect("legacy pong decodes");
        assert_eq!(
            decoded_legacy,
            control::Msg::Pong {
                v: 1,
                w: 1920,
                h: 1080,
                fps: 60,
                device_id: None,
                hostname: None,
                platform: None,
            }
        );

        let modern = control::Msg::pong(2560, 1440, 120);
        let encoded = control::encode(&modern);
        let decoded_modern = control::decode(&encoded).expect("modern pong roundtrips");
        assert_eq!(decoded_modern, modern);

        assert_eq!(identity::normalize_platform("Win64"), Some("windows"));
        assert_eq!(identity::normalize_platform("LINUX"), Some("linux"));
        assert_eq!(identity::normalize_platform("Android"), Some("android"));
        assert_eq!(identity::normalize_platform("HarmonyOS"), Some("harmonyos"));
        assert_eq!(identity::normalize_platform("ohos"), Some("harmonyos"));
        assert_eq!(identity::normalize_platform("OpenHarmony"), Some("harmonyos"));
        assert_eq!(identity::normalize_platform("darwin"), Some("macos"));
        assert_eq!(identity::normalize_platform("unknown"), None);

        let legacy_cfg = br#"{"t":"config","v":1,"w":1920,"h":1080,"fps":60,"bitrate":32000000,"parity":8}"#;
        assert_eq!(
            control::decode(legacy_cfg).expect("legacy config decodes"),
            control::Msg::Config {
                v: 1,
                w: 1920,
                h: 1080,
                fps: 60,
                bitrate: 32_000_000,
                parity: 8,
                platform: None,
                codec: None,
            }
        );

        let custom_pong = control::Msg::pong_with_platform(1088, 2400, 60, Some("Android"));
        let decoded_custom = control::decode(&control::encode(&custom_pong)).unwrap();
        assert!(matches!(
            decoded_custom,
            control::Msg::Pong {
                platform: Some(ref p),
                ..
            } if p == "android"
        ));

        let set_params = control::Msg::SetStreamParams {
            v: 1,
            fps: Some(90),
            bitrate: Some(24_000_000),
            parity: Some(4),
        };
        let decoded_params = control::decode(&control::encode(&set_params)).expect("set_stream_params roundtrips");
        assert_eq!(decoded_params, set_params);
    }
}

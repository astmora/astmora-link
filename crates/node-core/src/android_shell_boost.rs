//! Automatic desktop-side ADB booster for Android `ShellHostMain` (UID 2000).
//!
//! Ported and enhanced from `astmora-desk`: before opening a native/Web stream to an Android
//! phone or invoking `android.*` virtual-display app actions, opportunistically checks local
//! USB / wireless (`:5555`) ADB and silently launches `ai.astmora.moralink.ShellHostMain` if
//! stopped — preventing fallback to Android's `MediaProjection` screen-recording dialog.

use serde::Serialize;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};

const POSITIVE_CACHE_TTL: Duration = Duration::from_secs(8);
const UNAUTHORIZED_CACHE_TTL: Duration = Duration::from_secs(600);
const SHELL_RPC_PORT: u16 = 5556;
const SHELL_RPC_PROBE_TIMEOUT: Duration = Duration::from_millis(320);
const ADB_PACKAGES: &[&str] = &["ai.astmora.moralink", "ai.astmora.moralink.node"];

#[derive(Debug, Clone, Serialize)]
pub struct AndroidBoostReport {
    pub adb_found: bool,
    pub serial: Option<String>,
    pub already_running: bool,
    pub boosted: bool,
    pub cached: bool,
    pub detail: String,
}

impl AndroidBoostReport {
    pub fn is_ready(&self) -> bool {
        self.already_running || self.boosted
    }
}

fn positive_cache() -> &'static Mutex<HashMap<String, Instant>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn unauthorized_cache() -> &'static Mutex<HashMap<String, Instant>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn unauthorized_keys(cache_key: &str, hosts: &[String]) -> Vec<String> {
    let mut keys = Vec::with_capacity(hosts.len() + 1);
    let ck = cache_key.trim();
    if !ck.is_empty() {
        keys.push(format!("key:{}", ck.to_ascii_lowercase()));
    }
    for h in hosts {
        let ht = h.trim();
        if !ht.is_empty() {
            keys.push(format!("host:{}", ht.to_ascii_lowercase()));
        }
    }
    keys
}

fn is_unauthorized_cached(cache_key: &str, hosts: &[String]) -> bool {
    let keys = unauthorized_keys(cache_key, hosts);
    if keys.is_empty() {
        return false;
    }
    let mut guard = unauthorized_cache().lock().unwrap();
    guard.retain(|_, ts| ts.elapsed() < UNAUTHORIZED_CACHE_TTL);
    keys.iter().any(|k| guard.contains_key(k))
}

fn record_unauthorized(cache_key: &str, hosts: &[String]) {
    let now = Instant::now();
    let mut guard = unauthorized_cache().lock().unwrap();
    for k in unauthorized_keys(cache_key, hosts) {
        guard.insert(k, now);
    }
}

fn clear_unauthorized(cache_key: &str, hosts: &[String]) {
    let mut guard = unauthorized_cache().lock().unwrap();
    for k in unauthorized_keys(cache_key, hosts) {
        guard.remove(&k);
    }
}

fn is_shell_status_privileged(raw: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    v.get("ok").and_then(|b| b.as_bool()) == Some(true)
        && v.get("shellPrivileged").and_then(|b| b.as_bool()) == Some(true)
}

/// Fast non-invasive check via `ShellHostMain`'s `:5556` RPC (`shell.status`).
/// When the privileged shell engine is already running on the phone, avoid invoking
/// `adb connect` altogether so unauthorized PCs never pop up ADB dialogs on the phone.
fn probe_shell_host_rpc_alive(hosts: &[String]) -> Option<String> {
    for h in hosts.iter().take(4) {
        if ip_route_tier(h) > 1 {
            continue;
        }
        let Ok(ip) = h.trim().parse::<IpAddr>() else {
            continue;
        };
        if ip.is_loopback() || ip.is_unspecified() {
            continue;
        }
        let peer = SocketAddr::new(ip, SHELL_RPC_PORT);
        if let Ok(raw) = session::file_transfer::send_rpc_blocking(
            peer,
            r#"{"cmd":"shell.status"}"#,
            SHELL_RPC_PROBE_TIMEOUT,
        ) && is_shell_status_privileged(&raw)
        {
            return Some(h.clone());
        }
    }
    None
}

fn hidden_command(program: impl AsRef<OsStr>) -> std::process::Command {
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut cmd = std::process::Command::new(program);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn find_adb_executable() -> Option<OsString> {
    if hidden_command("adb")
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Some(OsString::from("adb"));
    }

    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    for env_key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Ok(base) = std::env::var(env_key) {
            let exe_name = if cfg!(target_os = "windows") {
                "adb.exe"
            } else {
                "adb"
            };
            candidates.push(
                std::path::PathBuf::from(base)
                    .join("platform-tools")
                    .join(exe_name),
            );
        }
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                std::path::PathBuf::from(local)
                    .join("Android")
                    .join("Sdk")
                    .join("platform-tools")
                    .join("adb.exe"),
            );
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let base = std::path::PathBuf::from(profile);
            candidates.push(
                base.join("Android")
                    .join("Sdk")
                    .join("platform-tools")
                    .join("adb.exe"),
            );
            candidates.push(base.join("scoop").join("shims").join("adb.exe"));
            candidates.push(base.join("platform-tools").join("adb.exe"));
        }
        candidates.push(std::path::PathBuf::from(r"C:\platform-tools\adb.exe"));
        candidates.push(std::path::PathBuf::from(
            r"C:\Android\platform-tools\adb.exe",
        ));
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let base = std::path::PathBuf::from(home);
            candidates.push(base.join("android-sdk/platform-tools/adb"));
            candidates.push(base.join("Android/Sdk/platform-tools/adb"));
            candidates.push(base.join("Library/Android/sdk/platform-tools/adb"));
        }
        candidates.push(std::path::PathBuf::from("/usr/bin/adb"));
        candidates.push(std::path::PathBuf::from("/usr/local/bin/adb"));
    }

    for cand in candidates {
        if cand.is_file() {
            return Some(cand.into_os_string());
        }
    }
    None
}

fn ip_route_tier(host: &str) -> u8 {
    let Ok(ip) = host.trim().parse::<IpAddr>() else {
        return 4;
    };
    match ip {
        IpAddr::V4(v4) => {
            if astmora_p2p::link::is_overlay_virtual_ip(IpAddr::V4(v4)) {
                // MoraLink overlay virtual IP (active CIDR e.g. 10.123.45.x or legacy 100.64.x.x)
                1
            } else if v4.is_private() {
                // Physical RFC1918 LAN IPs (192.168.x.x / 10.x.x.x / 172.16-31.x.x)
                0
            } else if v4.is_loopback() || v4.is_unspecified() {
                5
            } else {
                2
            }
        }
        IpAddr::V6(_) => 3,
    }
}

fn tcp_port_open(host: &str, port: u16, timeout: Duration) -> bool {
    let Ok(ip) = host.trim().parse::<IpAddr>() else {
        return false;
    };
    if ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    let addr = SocketAddr::new(ip, port);
    TcpStream::connect_timeout(&addr, timeout).is_ok()
}

fn normalize_name_token(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn device_prop_matches_name(prop_dump: &str, name_hint: &str) -> bool {
    let hint_norm = normalize_name_token(name_hint);
    if hint_norm.len() < 3 {
        return false;
    }
    for line in prop_dump.lines() {
        let val = line.trim();
        if val.is_empty() {
            continue;
        }
        let val_norm = normalize_name_token(val);
        if val_norm.len() >= 3 && (val_norm == hint_norm || hint_norm.contains(&val_norm) || val_norm.contains(&hint_norm)) {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AdbDeviceEntry {
    serial: String,
    status: String,
}

fn parse_adb_devices_output(stdout: &str) -> Vec<AdbDeviceEntry> {
    let mut out = Vec::new();
    for line in stdout.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let Some(serial) = cols.next() else { continue };
        let Some(status) = cols.next() else { continue };
        out.push(AdbDeviceEntry {
            serial: serial.to_string(),
            status: status.to_string(),
        });
    }
    out
}

fn list_adb_device_entries(adb: &OsStr) -> Vec<AdbDeviceEntry> {
    let Ok(out) = hidden_command(adb).arg("devices").output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_adb_devices_output(&String::from_utf8_lossy(&out.stdout))
}

fn serial_matches_host(serial: &str, host: &str) -> bool {
    let s = serial.trim();
    let h = host.trim();
    if s.is_empty() || h.is_empty() {
        return false;
    }
    if s.eq_ignore_ascii_case(h) {
        return true;
    }
    s.len() > h.len()
        && s.as_bytes()[h.len()] == b':'
        && s[..h.len()].eq_ignore_ascii_case(h)
}

fn disconnect_adb_target(adb: &OsStr, target: &str) {
    let _ = hidden_command(adb).args(["disconnect", target]).output();
}

/// Disconnects pre-existing `unauthorized` or `offline` wireless transports matching any candidate
/// host so `adb` daemon does not keep auto-reconnecting and popping authorization dialogs forever.
/// Returns `true` if any matching entry was in `unauthorized` state.
fn cleanup_stale_wireless_entries(
    adb: &OsStr,
    entries: &[AdbDeviceEntry],
    hosts: &[String],
) -> bool {
    let mut saw_unauthorized = false;
    for entry in entries {
        if entry.status == "device" {
            continue;
        }
        if !hosts.iter().any(|h| serial_matches_host(&entry.serial, h)) {
            continue;
        }
        if entry.status == "unauthorized" {
            saw_unauthorized = true;
        }
        if entry.status == "unauthorized" || entry.status == "offline" {
            warn!(
                serial = %entry.serial,
                status = %entry.status,
                "Disconnecting stale non-authorized wireless ADB transport to stop repeated auth popups"
            );
            disconnect_adb_target(adb, &entry.serial);
        }
    }
    saw_unauthorized
}

fn match_adb_serial_from_entries(
    adb: &OsStr,
    entries: &[AdbDeviceEntry],
    hosts: &[String],
    name_hint: Option<&str>,
) -> Option<String> {
    let serials: Vec<&str> = entries
        .iter()
        .filter(|e| e.status == "device")
        .map(|e| e.serial.as_str())
        .collect();
    if serials.is_empty() {
        return None;
    }

    // 1. Direct wireless serial match (`<ip>:5555` or `<ip>`)
    for &serial in &serials {
        if hosts.iter().any(|h| serial_matches_host(serial, h)) {
            return Some(serial.to_string());
        }
    }

    // 2. USB/wireless IP match via `ip -4 addr show`
    if !hosts.is_empty() {
        for &serial in &serials {
            let Ok(ip_out) = hidden_command(adb)
                .args(["-s", serial, "shell", "ip", "-4", "addr", "show"])
                .output()
            else {
                continue;
            };
            if !ip_out.status.success() {
                continue;
            }
            let body = String::from_utf8_lossy(&ip_out.stdout);
            if hosts.iter().any(|h| body.contains(&format!(" {h}/"))) {
                return Some(serial.to_string());
            }
        }
    }

    // 3. Device model / marketname match (handles USB-only or NAT-only Android phones)
    if let Some(hint) = name_hint.map(str::trim).filter(|s| !s.is_empty()) {
        for &serial in &serials {
            let Ok(prop_out) = hidden_command(adb)
                .args([
                    "-s",
                    serial,
                    "shell",
                    "getprop ro.product.model; getprop ro.product.marketname; getprop ro.product.vendor.marketname; getprop ro.product.device; getprop ro.product.odm.marketname",
                ])
                .output()
            else {
                continue;
            };
            if !prop_out.status.success() {
                continue;
            }
            let dump = String::from_utf8_lossy(&prop_out.stdout);
            if device_prop_matches_name(&dump, hint) {
                return Some(serial.to_string());
            }
        }
    }

    None
}

fn match_adb_serial(
    adb: &OsStr,
    hosts: &[String],
    name_hint: Option<&str>,
) -> Option<String> {
    let entries = list_adb_device_entries(adb);
    match_adb_serial_from_entries(adb, &entries, hosts, name_hint)
}

fn query_shell_pkg_and_apk(adb: &OsStr, serial: &str) -> Option<(String, String)> {
    for pkg in ADB_PACKAGES {
        let Ok(pm_out) = hidden_command(adb)
            .args(["-s", serial, "shell", "pm", "path", pkg])
            .output()
        else {
            continue;
        };
        if !pm_out.status.success() {
            continue;
        }
        let pm_str = String::from_utf8_lossy(&pm_out.stdout);
        if let Some(apk) = pm_str
            .lines()
            .filter_map(|l| l.trim().strip_prefix("package:"))
            .find(|p| !p.is_empty())
        {
            return Some(((*pkg).to_string(), apk.to_string()));
        }
    }
    None
}

fn check_shell_status(adb: &OsStr, serial: &str, apk: &str) -> bool {
    let cmd = format!(
        "CLASSPATH='{apk}' /system/bin/app_process64 /system/bin ai.astmora.moralink.ShellHostMain --status"
    );
    hidden_command(adb)
        .args(["-s", serial, "shell", &cmd])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "RUNNING")
}

/// Synchronously checks local USB/wireless ADB and starts `ShellHostMain` (UID 2000) if stopped.
pub fn maybe_boost_android_shell_host(
    cache_key: &str,
    hosts: &[String],
    name_hint: Option<&str>,
    force: bool,
) -> AndroidBoostReport {
    if !force && !cache_key.is_empty() {
        let guard = positive_cache().lock().unwrap();
        if let Some(ts) = guard.get(cache_key)
            && ts.elapsed() < POSITIVE_CACHE_TTL
        {
            return AndroidBoostReport {
                adb_found: true,
                serial: None,
                already_running: true,
                boosted: false,
                cached: true,
                detail: "最近已确认特权引擎在线（缓存命中）".into(),
            };
        }
    }

    let mut normalized: Vec<String> = Vec::new();
    for h in hosts {
        let trimmed = h.trim();
        if trimmed.is_empty() || trimmed == "127.0.0.1" || trimmed == "::1" {
            continue;
        }
        if !normalized.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
            normalized.push(trimmed.to_string());
        }
    }
    normalized.sort_by_key(|h| ip_route_tier(h));

    // Check `ShellHostMain`'s `:5556` RPC directly first: if the privileged engine is already
    // running (started via Shizuku, Root, or another authorized PC), never touch ADB at all.
    if let Some(alive_host) = probe_shell_host_rpc_alive(&normalized) {
        if !cache_key.is_empty() {
            positive_cache()
                .lock()
                .unwrap()
                .insert(cache_key.to_string(), Instant::now());
        }
        debug!(host = %alive_host, "Android ShellHostMain already running (RPC :5556 alive); skipping ADB");
        return AndroidBoostReport {
            adb_found: true,
            serial: None,
            already_running: true,
            boosted: false,
            cached: false,
            detail: "手机免弹窗特权引擎已在运行中（RPC :5556 在线）".into(),
        };
    }

    let Some(adb) = find_adb_executable() else {
        return AndroidBoostReport {
            adb_found: false,
            serial: None,
            already_running: false,
            boosted: false,
            cached: false,
            detail: "本机未找到 adb 可执行文件".into(),
        };
    };

    let initial_entries = list_adb_device_entries(&adb);
    let saw_preexisting_unauthorized =
        cleanup_stale_wireless_entries(&adb, &initial_entries, &normalized);
    if saw_preexisting_unauthorized {
        record_unauthorized(cache_key, &normalized);
    }

    let mut serial = match_adb_serial_from_entries(&adb, &initial_entries, &normalized, name_hint);
    if serial.is_some() {
        clear_unauthorized(cache_key, &normalized);
    } else if !force && (saw_preexisting_unauthorized || is_unauthorized_cached(cache_key, &normalized)) {
        return AndroidBoostReport {
            adb_found: true,
            serial: None,
            already_running: false,
            boosted: false,
            cached: !saw_preexisting_unauthorized,
            detail: "本机无线 ADB 尚未在手机上授权，已跳过自动连接并清理残留（避免手机反复弹授权框）".into(),
        };
    } else {
        // Fast wireless ADB auto-connect ONLY for candidate IPs whose TCP :5555 is already open.
        // Never leave `unauthorized` or `offline` wireless transports behind in the `adb` server.
        for h in normalized.iter().take(3) {
            if ip_route_tier(h) > 1 {
                continue;
            }
            if !tcp_port_open(h, 5555, Duration::from_millis(240)) {
                continue;
            }
            let target = format!("{h}:5555");
            let _ = hidden_command(&adb).args(["connect", &target]).output();

            // Wait briefly in case a trusted RSA handshake transitions `authorizing`/`offline` -> `device`.
            let mut target_status: Option<String> = None;
            for attempt in 0..3 {
                let entries = list_adb_device_entries(&adb);
                if let Some(entry) = entries.iter().find(|e| e.serial.eq_ignore_ascii_case(&target)) {
                    target_status = Some(entry.status.clone());
                    if entry.status == "device" {
                        serial = Some(entry.serial.clone());
                        clear_unauthorized(cache_key, &normalized);
                        break;
                    }
                }
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(160));
                }
            }

            if serial.is_some() {
                break;
            }

            if matches!(
                target_status.as_deref(),
                Some("unauthorized" | "authorizing")
            ) {
                warn!(
                    target = %target,
                    status = ?target_status,
                    "Wireless ADB target is unauthorized; disconnecting immediately to prevent repeated auth popups"
                );
                disconnect_adb_target(&adb, &target);
                record_unauthorized(cache_key, &normalized);
                return AndroidBoostReport {
                    adb_found: true,
                    serial: None,
                    already_running: false,
                    boosted: false,
                    cached: false,
                    detail: "无线 ADB 连接未被手机授权，已自动断开以避免反复弹授权框（如需此电脑唤醒，请先在手机勾选“一律允许”授权）".into(),
                };
            }

            // Clean up any offline/failed transport so `adb` daemon does not keep retrying in background.
            if target_status.is_some() {
                disconnect_adb_target(&adb, &target);
            }

            if let Some(found) = match_adb_serial(&adb, &normalized, name_hint) {
                clear_unauthorized(cache_key, &normalized);
                serial = Some(found);
                break;
            }
        }
    }

    let Some(serial) = serial else {
        return AndroidBoostReport {
            adb_found: true,
            serial: None,
            already_running: false,
            boosted: false,
            cached: false,
            detail: "未在本机 ADB 设备列表中匹配到该手机（请确认 USB 或无线 ADB :5555 已连接）".into(),
        };
    };

    if !force {
        let running_fast = hidden_command(&adb)
            .args(["-s", &serial, "shell", "pidof", "moralink_shell"])
            .output()
            .is_ok_and(|o| o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty());
        if running_fast {
            if !cache_key.is_empty() {
                positive_cache()
                    .lock()
                    .unwrap()
                    .insert(cache_key.to_string(), Instant::now());
            }
            debug!(serial = %serial, "Android ShellHostMain already running (pidof)");
            return AndroidBoostReport {
                adb_found: true,
                serial: Some(serial),
                already_running: true,
                boosted: false,
                cached: false,
                detail: "手机免弹窗特权引擎已在运行中".into(),
            };
        }
    }

    let Some((pkg, apk_path)) = query_shell_pkg_and_apk(&adb, &serial) else {
        return AndroidBoostReport {
            adb_found: true,
            serial: Some(serial),
            already_running: false,
            boosted: false,
            cached: false,
            detail: "手机未安装 ai.astmora.moralink APK".into(),
        };
    };

    if check_shell_status(&adb, &serial, &apk_path) {
        if !cache_key.is_empty() {
            positive_cache()
                .lock()
                .unwrap()
                .insert(cache_key.to_string(), Instant::now());
        }
        return AndroidBoostReport {
            adb_found: true,
            serial: Some(serial),
            already_running: true,
            boosted: false,
            cached: false,
            detail: "手机免弹窗特权引擎已在运行中".into(),
        };
    }

    info!(serial = %serial, pkg = %pkg, "Auto-boosting Android ShellHostMain (UID 2000) via ADB");
    let cmd_str = format!(
        "cmd deviceidle whitelist +{pkg} >/dev/null 2>&1 || true; cmd activity stop-service {pkg}/.HostForegroundService >/dev/null 2>&1 || true; sh -c 'CLASSPATH=\"{apk_path}\" setsid /system/bin/app_process64 /system/bin --nice-name=moralink_shell ai.astmora.moralink.ShellHostMain </dev/null >/data/local/tmp/moralink-shell.log 2>&1 &'"
    );
    let _ = hidden_command(&adb)
        .args(["-s", &serial, "shell", &cmd_str])
        .output();

    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(150));
        if check_shell_status(&adb, &serial, &apk_path) {
            if !cache_key.is_empty() {
                positive_cache()
                    .lock()
                    .unwrap()
                    .insert(cache_key.to_string(), Instant::now());
            }
            info!(serial = %serial, "Android ShellHostMain auto-boost succeeded");
            return AndroidBoostReport {
                adb_found: true,
                serial: Some(serial),
                already_running: false,
                boosted: true,
                cached: false,
                detail: "已通过本机 ADB 自动唤醒免弹窗特权引擎".into(),
            };
        }
    }

    AndroidBoostReport {
        adb_found: true,
        serial: Some(serial),
        already_running: false,
        boosted: false,
        cached: false,
        detail: "已通过 ADB 下发启动指令，但等待特权引擎就绪超时（请检查 /data/local/tmp/moralink-shell.log）".into(),
    }
}

pub async fn maybe_boost_android_shell_host_async(
    cache_key: String,
    hosts: Vec<String>,
    name_hint: Option<String>,
    force: bool,
    timeout: Duration,
) -> AndroidBoostReport {
    match tokio::time::timeout(
        timeout,
        tokio::task::spawn_blocking(move || {
            maybe_boost_android_shell_host(&cache_key, &hosts, name_hint.as_deref(), force)
        }),
    )
    .await
    {
        Ok(Ok(report)) => report,
        Ok(Err(e)) => AndroidBoostReport {
            adb_found: false,
            serial: None,
            already_running: false,
            boosted: false,
            cached: false,
            detail: format!("ADB 自动唤醒任务异常: {e}"),
        },
        Err(_) => AndroidBoostReport {
            adb_found: true,
            serial: None,
            already_running: false,
            boosted: false,
            cached: false,
            detail: "ADB 自动唤醒超时".into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_tier_prefers_lan_then_cgnat_then_public() {
        assert_eq!(ip_route_tier("192.168.10.60"), 0);
        assert_eq!(ip_route_tier("10.0.0.5"), 0);
        assert_eq!(ip_route_tier("10.123.45.6"), 1);
        assert_eq!(ip_route_tier("100.64.0.6"), 1);
        assert_eq!(ip_route_tier("198.51.100.18"), 2);
        assert_eq!(ip_route_tier("127.0.0.1"), 5);
    }

    #[test]
    fn prop_matching_recognizes_model_and_marketname() {
        let dump = "2206122SC\nTestPhone Pro\nunicorn\n";
        assert!(device_prop_matches_name(dump, "TestPhone Pro"));
        assert!(device_prop_matches_name(dump, "testphone-pro"));
        assert!(device_prop_matches_name(dump, "2206122SC"));
        assert!(!device_prop_matches_name(dump, "OTHER-MODEL"));
    }

    #[test]
    fn parse_adb_devices_and_host_matching_distinguish_unauthorized_and_prefix() {
        let raw = "List of devices attached\n\
                   10.123.45.5:5555\tunauthorized\n\
                   10.123.45.50:5555\tdevice\n\
                   192.168.66.224:5555\toffline\n";
        let entries = parse_adb_devices_output(raw);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].serial, "10.123.45.5:5555");
        assert_eq!(entries[0].status, "unauthorized");
        assert_eq!(entries[1].status, "device");
        assert_eq!(entries[2].status, "offline");

        assert!(serial_matches_host("10.123.45.5:5555", "10.123.45.5"));
        assert!(serial_matches_host("10.123.45.5", "10.123.45.5"));
        assert!(!serial_matches_host("10.123.45.50:5555", "10.123.45.5"));
    }

    #[test]
    fn shell_status_probe_and_unauthorized_cooldown_work_as_expected() {
        assert!(is_shell_status_privileged(
            r#"{"ok":true,"shellPrivileged":true,"screenBlanked":false}"#
        ));
        assert!(!is_shell_status_privileged(
            r#"{"ok":true,"shellPrivileged":false}"#
        ));
        assert!(!is_shell_status_privileged(r#"{"ok":false}"#));
        assert!(!is_shell_status_privileged("not json"));

        let hosts = vec!["10.123.45.99".to_string()];
        let key = "test-asset-unauth-cooldown";
        clear_unauthorized(key, &hosts);
        assert!(!is_unauthorized_cached(key, &hosts));
        record_unauthorized(key, &hosts);
        assert!(is_unauthorized_cached(key, &hosts));
        assert!(is_unauthorized_cached("", &hosts));
        clear_unauthorized(key, &hosts);
        assert!(!is_unauthorized_cached(key, &hosts));
    }
}

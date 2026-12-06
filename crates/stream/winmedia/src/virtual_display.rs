//! 会话级动态虚拟屏幕与物理屏拓扑管理（Windows / ZakoVDD + DisplayConfig + 崩溃守护）。

use crate::display::{
    capture_displays, ensure_second_display, query_active_display_paths, query_all_display_paths,
    same_luid, to_wide_z, SecondDisplayGuard,
};
use anyhow::{anyhow, Context, Result};
use session::control::VirtualDisplayMode;
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiSetDeviceRegistryPropertyW, DIGCF_ALLCLASSES,
    DIGCF_PRESENT, SPDRP_SECURITY_SDS, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{CloseHandle, LUID, POINTL, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const IOCTL_ZAKO_PING: u32 = 0x0022_6004;
const IOCTL_ZAKO_COMMAND: u32 = 0x0022_a000;
const ZAKO_PIPE_PATH: &str = r"\\.\pipe\ZakoVDDPipe";
const ZAKO_INTERFACE_GUID: &str = "{da9f8c2b-7e4f-49a1-9d4e-6f2b0e1a0c4d}";
const ZAKO_DISPLAY_CLASS_GUID: &str = "4D36E968-E325-11CE-BFC1-08002BE10318";
const ZAKO_HARDWARE_ID: &str = r"Root\ZakoVDD";
const ZAKO_INTERACTIVE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;IU)";
const BUNDLED_ZAKO_CONFIG_DIR: &str = r"C:\ProgramData\MoraDesk\zakovdd";
const WATCHDOG_FILE_PREFIX: &str = "moradesk-display-watchdog-";

#[derive(Clone, Debug)]
pub struct VirtualDisplayDriverStatus {
    pub installed: bool,
    pub ready: bool,
    pub needs_acl_repair: bool,
    pub bundled: bool,
    pub driver_name: String,
    pub detail: String,
}

extern "system" {
    fn DeviceIoControl(
        h_device: *mut c_void,
        dw_io_control_code: u32,
        lp_in_buffer: *const c_void,
        n_in_buffer_size: u32,
        lp_out_buffer: *mut c_void,
        n_out_buffer_size: u32,
        lp_bytes_returned: *mut u32,
        lp_overlapped: *mut c_void,
    ) -> i32;
}

#[derive(Default)]
pub struct VirtualDisplaySession {
    /// 按连接顺序排列的可用目标显示设备名（`\\.\DISPLAYx`）。
    pub assigned_displays: Vec<String>,
    /// 本次会话新创建/接入的虚拟显示设备名（断开或分辨率恢复守卫时识别用）。
    pub created_virtual_displays: Vec<String>,
    pub guard: Option<VirtualTopologyGuard>,
}

pub struct VirtualTopologyGuard {
    active_paths_before: Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)>,
    zako_used: bool,
    watchdog_flag: Option<PathBuf>,
    watchdog_child: Option<Child>,
    fallback_second: Option<SecondDisplayGuard>,
    restored: bool,
}

impl VirtualTopologyGuard {
    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;

        drop(self.fallback_second.take());

        if let Some((ref paths, ref modes)) = self.active_paths_before {
            restore_display_config(paths, modes);
            if !paths.is_empty() {
                let deadline = Instant::now() + Duration::from_millis(2000);
                while Instant::now() < deadline {
                    let active_non_zako = query_active_display_paths().is_some_and(|(active, _)| {
                        let zako_prefixes = find_zako_instance_prefixes();
                        active
                            .iter()
                            .any(|p| !is_zako_target(p.targetInfo.adapterId, p.targetInfo.id, &zako_prefixes))
                    });
                    if active_non_zako || capture_displays().is_ok_and(|d| !d.is_empty()) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }

        if self.zako_used {
            std::thread::sleep(Duration::from_millis(100));
            if let Err(e) = zako_send_command("DESTROYMONITOR") {
                eprintln!("[virtual-display] DESTROYMONITOR 失败: {e:#}");
            }
        }

        if let Some(ref flag) = self.watchdog_flag {
            let _ = std::fs::remove_file(flag);
        }
        if let Some(mut child) = self.watchdog_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for VirtualTopologyGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    bytes
}

fn utf16_z_bytes(s: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity((s.len() + 1) * 2);
    for u in s.encode_utf16().chain(std::iter::once(0u16)) {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    bytes
}

fn zako_pipe_send_sync(cmd: &str) -> std::io::Result<()> {
    let payload = utf16_bytes(cmd);
    let deadline = Instant::now() + Duration::from_millis(800);
    let mut file = loop {
        match OpenOptions::new().read(true).write(true).open(ZAKO_PIPE_PATH) {
            Ok(f) => break f,
            Err(e) => {
                // ERROR_PIPE_BUSY = 231
                if (e.raw_os_error() == Some(231) || e.kind() == std::io::ErrorKind::NotFound)
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                return Err(e);
            }
        }
    };
    file.write_all(&payload)?;
    file.flush()?;
    let mut buf = [0u8; 256];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(e)
                if e.kind() == std::io::ErrorKind::BrokenPipe
                    || e.kind() == std::io::ErrorKind::UnexpectedEof
                    || matches!(e.raw_os_error(), Some(109 | 233)) =>
            {
                break
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn zako_pipe_send(cmd: &str) -> std::io::Result<()> {
    let owned = cmd.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .name("zako-pipe".into())
        .spawn(move || {
            let _ = tx.send(zako_pipe_send_sync(&owned));
        })
        .is_err()
    {
        return zako_pipe_send_sync(cmd);
    }
    match rx.recv_timeout(Duration::from_secs(4)) {
        Ok(res) => res,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "ZakoVDDPipe 操作超时",
        )),
    }
}

fn zako_interface_candidates() -> Vec<String> {
    let mut candidates = Vec::new();
    for prefix in find_zako_instance_prefixes() {
        if prefix.starts_with("root#display#") {
            candidates.push(format!(
                r"\\?\{}#{ZAKO_INTERFACE_GUID}",
                prefix.to_ascii_uppercase()
            ));
        }
    }
    for idx in 0..=15 {
        let p = format!(r"\\?\ROOT#DISPLAY#{idx:04}#{ZAKO_INTERFACE_GUID}");
        if !candidates.iter().any(|c| c.eq_ignore_ascii_case(&p)) {
            candidates.push(p);
        }
    }
    candidates
}

fn zako_ioctl_send_detailed(cmd: &str) -> (Result<()>, bool) {
    let candidates = zako_interface_candidates();
    let is_ping = cmd.eq_ignore_ascii_case("PING");
    let payload = utf16_z_bytes(cmd);
    let mut last_err = None;
    let mut saw_access_denied = false;

    for path in candidates {
        let opened = OpenOptions::new().read(true).write(true).open(&path).or_else(|e| {
            if is_ping {
                OpenOptions::new().read(true).open(&path)
            } else {
                Err(e)
            }
        });
        match opened {
            Ok(file) => {
                let handle = file.as_raw_handle();
                let mut returned = 0u32;
                if is_ping {
                    let ok_ping = unsafe {
                        DeviceIoControl(
                            handle,
                            IOCTL_ZAKO_PING,
                            std::ptr::null(),
                            0,
                            std::ptr::null_mut(),
                            0,
                            &mut returned,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok_ping != 0 {
                        return (Ok(()), false);
                    }
                    let ok_cmd = unsafe {
                        DeviceIoControl(
                            handle,
                            IOCTL_ZAKO_COMMAND,
                            payload.as_ptr() as *const c_void,
                            payload.len() as u32,
                            std::ptr::null_mut(),
                            0,
                            &mut returned,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok_cmd != 0 {
                        return (Ok(()), false);
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(5)
                    {
                        saw_access_denied = true;
                    }
                    last_err = Some(anyhow!("DeviceIoControl({path}, PING) 失败: {err}"));
                } else {
                    let ok = unsafe {
                        DeviceIoControl(
                            handle,
                            IOCTL_ZAKO_COMMAND,
                            payload.as_ptr() as *const c_void,
                            payload.len() as u32,
                            std::ptr::null_mut(),
                            0,
                            &mut returned,
                            std::ptr::null_mut(),
                        )
                    };
                    if ok != 0 {
                        return (Ok(()), false);
                    }
                    let err = std::io::Error::last_os_error();
                    if err.kind() == std::io::ErrorKind::PermissionDenied
                        || err.raw_os_error() == Some(5)
                    {
                        saw_access_denied = true;
                    }
                    last_err = Some(anyhow!("DeviceIoControl({path}) 失败: {err}"));
                }
            }
            Err(e) => {
                if e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(5) {
                    saw_access_denied = true;
                }
                last_err = Some(anyhow!("打开 ZakoVDD 设备接口 {path} 失败: {e}"));
            }
        }
    }
    (
        Err(last_err.unwrap_or_else(|| anyhow!("未找到 ZakoVDD 设备接口"))),
        saw_access_denied,
    )
}

fn zako_ioctl_send(cmd: &str) -> Result<()> {
    zako_ioctl_send_detailed(cmd).0
}

fn zako_send_command(cmd: &str) -> Result<()> {
    match zako_ioctl_send(cmd) {
        Ok(()) => Ok(()),
        Err(ioctl_err) => zako_pipe_send(cmd).with_context(|| {
            format!("ZakoVDD IOCTL 执行 {cmd:?} 失败 ({ioctl_err})，命名管道回退亦失败")
        }),
    }
}

fn zako_is_available() -> bool {
    zako_send_command("PING").is_ok()
}

fn wait_for_zako_ready(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if zako_is_available() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    zako_is_available()
}

pub(crate) fn parse_zako_vdd_count_xml(xml: &str) -> Option<u32> {
    let section = if let (Some(s), Some(e)) = (xml.find("<monitors>"), xml.find("</monitors>")) {
        if s < e {
            &xml[s..e]
        } else {
            xml
        }
    } else {
        xml
    };
    let start_tag = "<count>";
    let end_tag = "</count>";
    let s = section.find(start_tag)? + start_tag.len();
    let e = s + section[s..].find(end_tag)?;
    section[s..e].trim().parse::<u32>().ok()
}

pub(crate) fn replace_zako_vdd_count_xml(xml: &str, new_count: u32) -> Option<String> {
    let (base, scope) =
        if let (Some(s), Some(e)) = (xml.find("<monitors>"), xml.find("</monitors>")) {
            if s < e {
                (s, &xml[s..e])
            } else {
                (0, xml)
            }
        } else {
            (0, xml)
        };
    let start_tag = "<count>";
    let end_tag = "</count>";
    let rel_s = scope.find(start_tag)? + start_tag.len();
    let rel_e = rel_s + scope[rel_s..].find(end_tag)?;
    let abs_s = base + rel_s;
    let abs_e = base + rel_e;
    let mut out = String::with_capacity(xml.len() + 4);
    out.push_str(&xml[..abs_s]);
    out.push_str(&new_count.to_string());
    out.push_str(&xml[abs_e..]);
    Some(out)
}

fn query_zako_reg_vdd_path() -> Option<PathBuf> {
    let out = Command::new("reg.exe")
        .args([
            "query",
            r"HKLM\SOFTWARE\ZakoTech\ZakoDisplayAdapter",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        for key in ["ZAKOVDDPATH", "VDDPATH"] {
            if let Some(rest) = trimmed.strip_prefix(key) {
                if let Some(idx) = rest.find("REG_SZ") {
                    let val = rest[idx + "REG_SZ".len()..].trim();
                    if !val.is_empty() {
                        return Some(PathBuf::from(val));
                    }
                }
            }
        }
    }
    None
}

fn find_zako_vdd_xml_path() -> Option<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = query_zako_reg_vdd_path() {
        paths.push(dir.join("vdd_settings.xml"));
    }
    paths.push(PathBuf::from(BUNDLED_ZAKO_CONFIG_DIR).join("vdd_settings.xml"));
    paths.push(PathBuf::from(r"C:\VirtualDisplayDriver\vdd_settings.xml"));
    paths.into_iter().find(|p| p.exists())
}

fn read_zako_vdd_count() -> Option<u32> {
    let p = find_zako_vdd_xml_path()?;
    let raw = std::fs::read_to_string(&p).ok()?;
    parse_zako_vdd_count_xml(&raw)
}

fn run_pnputil_bounded(args: &[&str], timeout: Duration) -> bool {
    let Ok(mut child) = Command::new("pnputil.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn zako_pnp_instance_id(zako_prefixes: &[String]) -> String {
    zako_prefixes
        .first()
        .map(|p| p.replace('#', "\\").to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| r"ROOT\DISPLAY\0000".to_string())
}

fn restart_zako_pnp_adapter(zako_prefixes: &[String]) -> Result<()> {
    let inst = zako_pnp_instance_id(zako_prefixes);
    let _ = run_pnputil_bounded(&["/disable-device", &inst], Duration::from_secs(12));
    std::thread::sleep(Duration::from_millis(300));
    let enabled = run_pnputil_bounded(&["/enable-device", &inst], Duration::from_secs(12));
    anyhow::ensure!(enabled, "pnputil /enable-device {inst} 失败或超时");
    Ok(())
}

fn drain_zako_monitors_for_reload() {
    if !has_available_zako_targets() {
        return;
    }
    let _ = zako_send_command("DESTROYMONITOR");
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if !has_available_zako_targets() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(1200));
}

fn apply_zako_display_count(target_count: u32, zako_prefixes: &[String]) -> Result<()> {
    drain_zako_monitors_for_reload();
    let mut wrote_xml = false;
    if let Some(xml_path) = find_zako_vdd_xml_path() {
        if let Ok(raw) = std::fs::read_to_string(&xml_path) {
            if parse_zako_vdd_count_xml(&raw) == Some(target_count) {
                wrote_xml = true;
            } else if let Some(updated) = replace_zako_vdd_count_xml(&raw, target_count) {
                if std::fs::write(&xml_path, updated).is_ok() {
                    wrote_xml = true;
                }
            }
        }
    }
    if !wrote_xml {
        zako_send_command(&format!("SETDISPLAYCOUNT {target_count}"))
            .context("设置 ZakoVDD 虚拟屏数量")?;
    }
    if restart_zako_pnp_adapter(zako_prefixes).is_err() {
        std::thread::sleep(Duration::from_millis(500));
        restart_zako_pnp_adapter(zako_prefixes)?;
    }
    if !wait_for_zako_ready(Duration::from_secs(7)) {
        anyhow::bail!("ZakoVDD 重启后管道未就绪");
    }
    Ok(())
}

fn decode_utf16_buf(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

fn adapter_device_path(adapter_id: LUID) -> Option<String> {
    let mut info = DISPLAYCONFIG_ADAPTER_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32,
            adapterId: adapter_id,
            id: 0,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } == 0 {
        Some(decode_utf16_buf(&info.adapterDevicePath))
    } else {
        None
    }
}

fn target_device_info(
    adapter_id: LUID,
    target_id: u32,
) -> Option<(String, String, DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY)> {
    let mut info = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
            adapterId: adapter_id,
            id: target_id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } == 0 {
        Some((
            decode_utf16_buf(&info.monitorFriendlyDeviceName),
            decode_utf16_buf(&info.monitorDevicePath),
            info.outputTechnology,
        ))
    } else {
        None
    }
}

fn source_gdi_name(adapter_id: LUID, source_id: u32) -> Option<String> {
    let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: adapter_id,
            id: source_id,
        },
        ..Default::default()
    };
    if unsafe { DisplayConfigGetDeviceInfo(&mut info.header) } == 0 {
        let name = decode_utf16_buf(&info.viewGdiDeviceName);
        (!name.is_empty()).then_some(name)
    } else {
        None
    }
}

fn find_zako_instance_prefixes() -> Vec<String> {
    let mut prefixes = Vec::new();
    if let Ok(out) = Command::new("reg.exe")
        .args(["query", r"HKLM\SYSTEM\CurrentControlSet\Enum\ROOT\DISPLAY", "/s"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut cur_instance: Option<String> = None;
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix(r"HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Enum\ROOT\DISPLAY\") {
                    let sub = rest.split('\\').next().unwrap_or("");
                    cur_instance = (!sub.is_empty()).then(|| format!("root#display#{}", sub.to_ascii_lowercase()));
                    continue;
                }
                let lower = trimmed.to_ascii_lowercase();
                if lower.contains("zakovdd") || lower.contains("zako display") || lower.contains("zakotech") {
                    if let Some(ref inst) = cur_instance {
                        if !prefixes.contains(inst) {
                            prefixes.push(inst.clone());
                        }
                    }
                }
            }
        }
    }
    prefixes
}

fn is_zako_target(adapter_id: LUID, target_id: u32, zako_prefixes: &[String]) -> bool {
    if let Some(path) = adapter_device_path(adapter_id) {
        let lower = path.to_ascii_lowercase();
        if lower.contains("zakovdd") || zako_prefixes.iter().any(|p| lower.contains(p)) {
            return true;
        }
    }
    if let Some((friendly, dev_path, _)) = target_device_info(adapter_id, target_id) {
        let fl = friendly.to_ascii_lowercase();
        let dl = dev_path.to_ascii_lowercase();
        if fl.contains("zako") || dl.contains("zako") {
            return true;
        }
    }
    false
}

fn is_virtual_adapter_target(adapter_id: LUID, target_id: u32) -> bool {
    if let Some(path) = adapter_device_path(adapter_id) {
        let lower = path.to_ascii_lowercase();
        if lower.contains("root#display#")
            || lower.contains("zakovdd")
            || lower.contains("gameviewer")
            || lower.contains("indirectdisplay")
            || lower.contains("rdpidd")
        {
            return true;
        }
    }
    if let Some((friendly, dev_path, tech)) = target_device_info(adapter_id, target_id) {
        if tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_VIRTUAL
            || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INDIRECT_WIRED
        {
            return true;
        }
        let fl = friendly.to_ascii_lowercase();
        let dl = dev_path.to_ascii_lowercase();
        if fl.contains("zako")
            || fl.contains("gameviewer")
            || fl.contains("virtual")
            || dl.contains("root#display#")
        {
            return true;
        }
    }
    false
}

fn has_available_zako_targets() -> bool {
    let zako_prefixes = find_zako_instance_prefixes();
    query_all_display_paths().is_some_and(|(paths, _)| {
        paths.iter().any(|p| {
            p.targetInfo.targetAvailable.as_bool()
                && is_zako_target(p.targetInfo.adapterId, p.targetInfo.id, &zako_prefixes)
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LuidIdKey {
    pub low: u32,
    pub high: i32,
    pub id: u32,
}

impl LuidIdKey {
    fn from_luid(luid: LUID, id: u32) -> Self {
        Self {
            low: luid.LowPart,
            high: luid.HighPart,
            id,
        }
    }
}

pub(crate) fn pick_disjoint_paths(
    candidates: &[(LuidIdKey, LuidIdKey, usize)],
    desired_targets: &[LuidIdKey],
    used_sources: &HashSet<LuidIdKey>,
) -> Option<Vec<usize>> {
    fn dfs(
        step: usize,
        desired_targets: &[LuidIdKey],
        candidates: &[(LuidIdKey, LuidIdKey, usize)],
        used_sources: &mut HashSet<LuidIdKey>,
        picked: &mut Vec<usize>,
    ) -> bool {
        if step == desired_targets.len() {
            return true;
        }
        let target = desired_targets[step];
        for &(src, tgt, idx) in candidates {
            if tgt != target || used_sources.contains(&src) {
                continue;
            }
            used_sources.insert(src);
            picked.push(idx);
            if dfs(step + 1, desired_targets, candidates, used_sources, picked) {
                return true;
            }
            picked.pop();
            used_sources.remove(&src);
        }
        false
    }

    let mut used = used_sources.clone();
    let mut picked = Vec::with_capacity(desired_targets.len());
    dfs(0, desired_targets, candidates, &mut used, &mut picked).then_some(picked)
}

fn select_paths_for_targets(
    all_paths: &[DISPLAYCONFIG_PATH_INFO],
    desired_targets: &[LuidIdKey],
    used_sources: &HashSet<LuidIdKey>,
) -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
    let candidates: Vec<(LuidIdKey, LuidIdKey, usize)> = all_paths
        .iter()
        .enumerate()
        .filter(|(_, p)| p.targetInfo.targetAvailable.as_bool())
        .map(|(i, p)| {
            (
                LuidIdKey::from_luid(p.sourceInfo.adapterId, p.sourceInfo.id),
                LuidIdKey::from_luid(p.targetInfo.adapterId, p.targetInfo.id),
                i,
            )
        })
        .collect();
    let indices = pick_disjoint_paths(&candidates, desired_targets, used_sources)?;
    Some(indices.into_iter().map(|i| all_paths[i]).collect())
}

fn collect_available_zako_targets(
    all_paths: &[DISPLAYCONFIG_PATH_INFO],
    zako_prefixes: &[String],
    before_non_zako: Option<&HashSet<LuidIdKey>>,
) -> Vec<LuidIdKey> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in all_paths {
        if !p.targetInfo.targetAvailable.as_bool() {
            continue;
        }
        let tkey = LuidIdKey::from_luid(p.targetInfo.adapterId, p.targetInfo.id);
        if !seen.insert(tkey) {
            continue;
        }
        if is_zako_target(p.targetInfo.adapterId, p.targetInfo.id, zako_prefixes) {
            out.push(tkey);
        } else if let Some(prev) = before_non_zako {
            if !prev.contains(&tkey) && is_virtual_adapter_target(p.targetInfo.adapterId, p.targetInfo.id) {
                out.push(tkey);
            }
        }
    }
    out.sort_by_key(|k| (k.high, k.low, k.id));
    out
}

fn restore_display_config(
    paths: &[DISPLAYCONFIG_PATH_INFO],
    modes: &[DISPLAYCONFIG_MODE_INFO],
) {
    if paths.is_empty() {
        let _ = emergency_restore_physical_paths();
        return;
    }
    let status = unsafe {
        SetDisplayConfig(
            Some(paths),
            Some(modes),
            SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
        )
    };
    if status == 0 {
        return;
    }
    let mut relaxed = paths.to_vec();
    for p in &mut relaxed {
        p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    }
    let retry = unsafe {
        SetDisplayConfig(
            Some(&relaxed),
            None,
            SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
        )
    };
    if retry != 0 {
        eprintln!(
            "[virtual-display] SetDisplayConfig 恢复原拓扑失败 (status={status}, retry={retry})，回退物理屏恢复"
        );
        let _ = emergency_restore_physical_paths();
    }
}

fn emergency_restore_physical_paths() -> Result<()> {
    if let Some((all_paths, _)) = query_all_display_paths() {
        let mut physical_targets = Vec::new();
        let mut seen = HashSet::new();
        for p in &all_paths {
            if !p.targetInfo.targetAvailable.as_bool() {
                continue;
            }
            if is_virtual_adapter_target(p.targetInfo.adapterId, p.targetInfo.id) {
                continue;
            }
            let tkey = LuidIdKey::from_luid(p.targetInfo.adapterId, p.targetInfo.id);
            if seen.insert(tkey) {
                physical_targets.push(tkey);
            }
        }
        if !physical_targets.is_empty() {
            if let Some(mut selected) =
                select_paths_for_targets(&all_paths, &physical_targets, &HashSet::new())
            {
                for p in &mut selected {
                    p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
                    p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                    p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                }
                let rc = unsafe {
                    SetDisplayConfig(
                        Some(&selected),
                        None,
                        SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
                    )
                };
                if rc == 0 {
                    return Ok(());
                }
            }
        }
    }
    for flag in [SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_INTERNAL, SDC_TOPOLOGY_EXTERNAL] {
        let rc = unsafe { SetDisplayConfig(None, None, flag | SDC_APPLY) };
        if rc == 0 {
            return Ok(());
        }
    }
    anyhow::bail!("无法恢复物理显示器拓扑")
}

fn ensure_reasonable_virtual_display_modes(virtual_names: &[String]) {
    for name in virtual_names {
        let wide = to_wide_z(name);
        let mut cur = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe {
            EnumDisplaySettingsW(PCWSTR(wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut cur).as_bool()
        } {
            continue;
        }
        if cur.dmPelsWidth >= 1920 && cur.dmPelsHeight >= 1080 {
            continue;
        }
        if let Err(e) = crate::display::set_display_resolution(Some(name), 1920, 1080) {
            eprintln!("[virtual-display] 初始化虚拟屏 {name} 为 1920x1080 失败: {e:#}");
        }
    }
}

fn has_pairwise_display_overlap(displays: &[crate::CaptureDisplay]) -> bool {
    displays.iter().enumerate().any(|(i, a)| {
        displays[i + 1..].iter().any(|b| {
            let ax2 = i64::from(a.left) + i64::from(a.width);
            let ay2 = i64::from(a.top) + i64::from(a.height);
            let bx2 = i64::from(b.left) + i64::from(b.width);
            let by2 = i64::from(b.top) + i64::from(b.height);
            i64::from(a.left) < bx2
                && ax2 > i64::from(b.left)
                && i64::from(a.top) < by2
                && ay2 > i64::from(b.top)
        })
    })
}

fn arrange_virtual_displays_horizontally(
    virtual_names: &[String],
    exclusive: bool,
) -> Result<()> {
    if virtual_names.is_empty() {
        return Ok(());
    }
    let displays = capture_displays()?;
    let virt_set: HashSet<String> = virtual_names
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let virt_displays: Vec<_> = displays
        .iter()
        .filter(|d| virt_set.contains(&d.device_name.to_ascii_lowercase()))
        .cloned()
        .collect();
    if virt_displays.is_empty() {
        return Ok(());
    }
    let has_any_overlap = has_pairwise_display_overlap(&displays);
    let already_laid_out = if exclusive {
        let mut sorted = virt_displays.clone();
        sorted.sort_by_key(|d| (d.left, d.top));
        let mut expected_x = 0i32;
        displays.len() == virt_displays.len()
            && sorted.iter().all(|d| {
                let ok = d.left == expected_x && d.top == 0;
                expected_x = expected_x.saturating_add(d.width as i32);
                ok
            })
    } else {
        virt_displays.len() <= 1
    };
    if !has_any_overlap && already_laid_out {
        return Ok(());
    }

    let (mut paths, mut modes) =
        query_active_display_paths().context("读取当前活动显示路径失败")?;
    if exclusive {
        paths.retain(|p| {
            source_gdi_name(p.sourceInfo.adapterId, p.sourceInfo.id)
                .is_some_and(|n| virt_set.contains(&n.to_ascii_lowercase()))
        });
        for p in &mut paths {
            p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
        }
    }

    let mut next_x: i32 = if exclusive {
        0
    } else {
        displays
            .iter()
            .filter(|d| !virt_set.contains(&d.device_name.to_ascii_lowercase()))
            .map(|d| d.left.saturating_add(d.width as i32))
            .max()
            .unwrap_or(0)
    };

    let path_names: Vec<Option<String>> = paths
        .iter()
        .map(|p| source_gdi_name(p.sourceInfo.adapterId, p.sourceInfo.id))
        .collect();

    for name in virtual_names {
        let Some(pi) = path_names
            .iter()
            .position(|pn| pn.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        else {
            continue;
        };
        let src_idx = unsafe { paths[pi].sourceInfo.Anonymous.modeInfoIdx } as usize;
        let fallback_w = virt_displays
            .iter()
            .find(|d| d.device_name.eq_ignore_ascii_case(name))
            .map_or(1920, |d| d.width);
        if src_idx < modes.len() && modes[src_idx].infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
            let mode_w = unsafe { modes[src_idx].Anonymous.sourceMode.width };
            let w = if mode_w > 0 { mode_w } else { fallback_w };
            modes[src_idx].Anonymous.sourceMode.position = POINTL { x: next_x, y: 0 };
            next_x = next_x.saturating_add(w as i32);
        }
    }

    let rc = unsafe {
        SetDisplayConfig(
            Some(&paths),
            Some(&modes),
            SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
        )
    };
    if rc != 0 {
        let mut relaxed = paths.clone();
        for p in &mut relaxed {
            p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        }
        let retry = unsafe {
            SetDisplayConfig(
                Some(&relaxed),
                Some(&modes),
                SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
            )
        };
        if retry != 0 {
            eprintln!(
                "[virtual-display] 应用虚拟屏水平扩展布局失败 (rc={rc}, retry={retry})"
            );
        }
    }

    let settle_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < settle_deadline {
        if let Ok(caps) = capture_displays() {
            let exclusive_ok = !exclusive || caps.len() == virtual_names.len();
            if exclusive_ok && !has_pairwise_display_overlap(&caps) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Ok(())
}

fn spawn_display_watchdog(
    exclusive: bool,
    destroy_zako: bool,
) -> Option<(PathBuf, Child)> {
    let exe = std::env::current_exe().ok()?;
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let flag_path = std::env::temp_dir().join(format!("{WATCHDOG_FILE_PREFIX}{pid}-{ts}.flag"));
    let body = format!(
        "exclusive={}\ndestroy_zako={}\n",
        u8::from(exclusive),
        u8::from(destroy_zako),
    );
    if std::fs::write(&flag_path, body).is_err() {
        return None;
    }
    let child = Command::new(exe)
        .arg("--internal-display-watchdog")
        .arg(pid.to_string())
        .arg(&flag_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok();
    let Some(child) = child else {
        let _ = std::fs::remove_file(&flag_path);
        return None;
    };
    Some((flag_path, child))
}

#[derive(Default)]
struct WatchdogFlag {
    exclusive: bool,
    destroy_zako: bool,
}

fn parse_watchdog_flag(path: &Path) -> WatchdogFlag {
    let mut out = WatchdogFlag::default();
    let Ok(raw) = std::fs::read_to_string(path) else {
        return out;
    };
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "exclusive" => out.exclusive = v.trim() == "1",
                "destroy_zako" => out.destroy_zako = v.trim() == "1",
                _ => {}
            }
        }
    }
    out
}

fn restore_from_watchdog_flag(flag_path: &Path) {
    let cfg = parse_watchdog_flag(flag_path);
    if cfg.exclusive {
        if let Err(e) = emergency_restore_physical_paths() {
            eprintln!("[display-watchdog] 恢复物理屏幕失败: {e:#}");
        } else {
            let zako_prefixes = find_zako_instance_prefixes();
            let deadline = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < deadline {
                let active_non_zako = query_active_display_paths().is_some_and(|(active, _)| {
                    active.iter().any(|p| {
                        !is_zako_target(p.targetInfo.adapterId, p.targetInfo.id, &zako_prefixes)
                    })
                });
                if active_non_zako {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    if cfg.destroy_zako {
        std::thread::sleep(Duration::from_millis(100));
        let _ = zako_send_command("DESTROYMONITOR");
    }
    let _ = std::fs::remove_file(flag_path);
}

/// 隐藏守护子进程入口：等待父进程退出，若父进程未正常清理标记文件则立即恢复物理屏并卸载虚拟屏。
pub fn run_display_watchdog(parent_pid: u32, flag_path: &Path) -> Result<()> {
    if let Ok(handle) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) } {
        let _ = unsafe { WaitForSingleObject(handle, INFINITE) };
        let _ = unsafe { CloseHandle(handle) };
    }
    if flag_path.exists() {
        restore_from_watchdog_flag(flag_path);
    }
    Ok(())
}

/// 启动被控服务时自检清理上次异常退出遗留的显示守护标记。
pub fn recover_stale_display_watchdogs() {
    let dir = std::env::temp_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(WATCHDOG_FILE_PREFIX) || !name_str.ends_with(".flag") {
            continue;
        }
        let rest = &name_str[WATCHDOG_FILE_PREFIX.len()..name_str.len() - 5];
        let Some(pid) = rest.split('-').next().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let alive = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }
            .map(|h| unsafe {
                let wait = WaitForSingleObject(h, 0);
                let _ = CloseHandle(h);
                wait != WAIT_OBJECT_0
            })
            .unwrap_or(false);
        if !alive {
            eprintln!("[display-watchdog] 检测到残留守护标记 {:?}，执行恢复", entry.path());
            restore_from_watchdog_flag(&entry.path());
        }
    }
}

fn is_valid_bundled_driver_dir(dir: &Path) -> bool {
    const REQUIRED: &[&str] = &[
        "ZakoVDD.inf",
        "ZakoVDD.cat",
        "ZakoVDD.dll",
        "ZakoVDD.cer",
        "nefconc.exe",
    ];
    REQUIRED.iter().all(|name| dir.join(name).is_file())
}

/// 查找随 MoraLink / MoraDesk 安装的内置 ZakoVDD 驱动目录（`<exe_dir>\drivers\zakovdd`）。
pub fn default_bundled_driver_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let candidates = [
        exe_dir.join("drivers").join("zakovdd"),
        exe_dir
            .join("..")
            .join("..")
            .join("apps")
            .join("node")
            .join("drivers")
            .join("zakovdd"),
        exe_dir
            .join("..")
            .join("..")
            .join("apps")
            .join("app")
            .join("installer")
            .join("drivers")
            .join("zakovdd"),
    ];
    candidates.into_iter().find(|d| is_valid_bundled_driver_dir(d))
}

/// 查询当前 Windows 主机上 ZakoVDD 虚拟显示驱动的安装与访问就绪状态。
pub fn virtual_display_driver_status() -> VirtualDisplayDriverStatus {
    let bundled = default_bundled_driver_dir().is_some();
    let prefixes = find_zako_instance_prefixes();
    let installed = !prefixes.is_empty();
    let (ioctl_res, saw_access_denied) = zako_ioctl_send_detailed("PING");
    let ready = ioctl_res.is_ok() || zako_pipe_send("PING").is_ok();
    let needs_acl_repair = installed && !ready && saw_access_denied;
    let detail = if ready {
        "ZakoVDD 虚拟显示驱动已就绪".to_string()
    } else if needs_acl_repair {
        "已检测到 ZakoVDD 驱动，但普通用户无权访问控制接口，请点击修复驱动权限".to_string()
    } else if installed {
        "已检测到 ZakoVDD 驱动，但设备未启动或不可访问，请尝试重新安装驱动".to_string()
    } else if bundled {
        "尚未安装虚拟显示驱动，可一键安装内置 ZakoVDD 驱动".to_string()
    } else {
        "尚未安装虚拟显示驱动（且当前运行目录未附带驱动包）".to_string()
    };
    VirtualDisplayDriverStatus {
        installed: installed || ready,
        ready,
        needs_acl_repair,
        bundled,
        driver_name: "ZakoVDD".to_string(),
        detail,
    }
}

fn run_command_checked(program: &Path, args: &[&str], label: &str) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("启动 {label} 失败"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        anyhow::bail!(
            "{label} 失败（退出码 {:?}）：{}{}",
            out.status.code(),
            stdout,
            if stderr.is_empty() {
                String::new()
            } else {
                format!(" | {stderr}")
            }
        );
    }
    Ok(stdout)
}

fn grant_zako_device_interactive_access(zako_prefixes: &[String]) -> Result<usize> {
    if zako_prefixes.is_empty() {
        return Ok(0);
    }
    let targets: HashSet<String> = zako_prefixes
        .iter()
        .map(|p| p.replace('#', "\\").to_ascii_uppercase())
        .collect();
    let sddl = utf16_z_bytes(ZAKO_INTERACTIVE_SDDL);
    let hdev = unsafe { SetupDiGetClassDevsW(None, PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_ALLCLASSES) }
        .context("SetupDiGetClassDevsW 失败")?;
    let mut updated = 0usize;
    let mut idx = 0u32;
    loop {
        let mut dev_info = SP_DEVINFO_DATA {
            cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInfo(hdev, idx, &mut dev_info) }.is_err() {
            break;
        }
        idx += 1;
        let mut id_buf = [0u16; 512];
        let mut req_len = 0u32;
        if unsafe {
            SetupDiGetDeviceInstanceIdW(hdev, &dev_info, Some(&mut id_buf), Some(&mut req_len))
        }
        .is_err()
        {
            continue;
        }
        let inst_id = decode_utf16_buf(&id_buf).to_ascii_uppercase();
        if targets.contains(&inst_id) {
            if let Err(e) = unsafe {
                SetupDiSetDeviceRegistryPropertyW(
                    hdev,
                    &mut dev_info,
                    SPDRP_SECURITY_SDS,
                    Some(&sddl),
                )
            } {
                let _ = unsafe { SetupDiDestroyDeviceInfoList(hdev) };
                return Err(anyhow!("设置 {inst_id} 设备交互访问 ACL 失败: {e}"));
            }
            updated += 1;
        }
    }
    let _ = unsafe { SetupDiDestroyDeviceInfoList(hdev) };
    if updated > 0 {
        for inst in &targets {
            if !run_pnputil_bounded(&["/restart-device", inst], Duration::from_secs(12)) {
                let _ = run_pnputil_bounded(&["/disable-device", inst], Duration::from_secs(12));
                std::thread::sleep(Duration::from_millis(300));
                let _ = run_pnputil_bounded(&["/enable-device", inst], Duration::from_secs(12));
            }
        }
    }
    Ok(updated)
}

fn ensure_zako_config_dir(driver_dir: &Path) -> Result<()> {
    let cfg_dir = Path::new(BUNDLED_ZAKO_CONFIG_DIR);
    std::fs::create_dir_all(cfg_dir)
        .with_context(|| format!("创建配置目录 {} 失败", cfg_dir.display()))?;
    let dst_xml = cfg_dir.join("vdd_settings.xml");
    let src_xml = driver_dir.join("vdd_settings.xml");
    if !dst_xml.exists() && src_xml.is_file() {
        std::fs::copy(&src_xml, &dst_xml).context("复制 vdd_settings.xml 失败")?;
    } else if dst_xml.exists() {
        if let Ok(raw) = std::fs::read_to_string(&dst_xml) {
            if parse_zako_vdd_count_xml(&raw).is_some_and(|c| c < 2) {
                if let Some(updated) = replace_zako_vdd_count_xml(&raw, 2) {
                    let _ = std::fs::write(&dst_xml, updated);
                }
            }
        }
    }
    // 授予 LOCAL SERVICE 只读（WUDFHost 读取 XML）及普通 Users 修改权限
    let _ = Command::new("icacls.exe")
        .args([
            BUNDLED_ZAKO_CONFIG_DIR,
            "/grant",
            "*S-1-5-19:(OI)(CI)(RX)",
            "/grant",
            "*S-1-5-32-545:(OI)(CI)(M)",
            "/T",
            "/C",
            "/Q",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    run_command_checked(
        Path::new("reg.exe"),
        &[
            "add",
            r"HKLM\SOFTWARE\ZakoTech\ZakoDisplayAdapter",
            "/v",
            "VDDPATH",
            "/t",
            "REG_SZ",
            "/d",
            BUNDLED_ZAKO_CONFIG_DIR,
            "/f",
        ],
        "写入 ZakoVDD VDDPATH 注册表",
    )?;
    let _ = Command::new("reg.exe")
        .args([
            "add",
            r"HKLM\SOFTWARE\ZakoTech\ZakoDisplayAdapter",
            "/v",
            "ZAKOVDDPATH",
            "/t",
            "REG_SZ",
            "/d",
            BUNDLED_ZAKO_CONFIG_DIR,
            "/f",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    Ok(())
}

/// 管理员权限下安装内置 ZakoVDD 驱动、配置目录及普通用户交互访问权限。
pub fn install_bundled_virtual_display_driver(driver_dir: &Path) -> Result<()> {
    anyhow::ensure!(
        is_valid_bundled_driver_dir(driver_dir),
        "内置虚拟屏驱动目录不完整：{}",
        driver_dir.display()
    );
    ensure_zako_config_dir(driver_dir)?;

    let cer = driver_dir.join("ZakoVDD.cer");
    let inf = driver_dir.join("ZakoVDD.inf");
    let nefconc = driver_dir.join("nefconc.exe");
    let cer_s = cer.to_string_lossy().to_string();
    let inf_s = inf.to_string_lossy().to_string();

    run_command_checked(
        Path::new("certutil.exe"),
        &["-addstore", "-f", "Root", &cer_s],
        "导入 ZakoVDD 根证书",
    )?;
    run_command_checked(
        Path::new("certutil.exe"),
        &["-addstore", "-f", "TrustedPublisher", &cer_s],
        "导入 ZakoVDD 受信任发布者证书",
    )?;

    // 若之前已存在旧设备节点则先清理再重建，确保干净绑定最新 INF
    let _ = Command::new(&nefconc)
        .args([
            "--remove-device-node",
            "--hardware-id",
            ZAKO_HARDWARE_ID,
            "--class-guid",
            ZAKO_DISPLAY_CLASS_GUID,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    run_command_checked(
        &nefconc,
        &[
            "--create-device-node",
            "--class-name",
            "Display",
            "--class-guid",
            ZAKO_DISPLAY_CLASS_GUID,
            "--hardware-id",
            ZAKO_HARDWARE_ID,
        ],
        "创建 ZakoVDD 虚拟显示设备节点",
    )?;
    run_command_checked(
        &nefconc,
        &["--install-driver", "--inf-path", &inf_s],
        "安装 ZakoVDD 驱动程序",
    )?;

    let mut prefixes = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        prefixes = find_zako_instance_prefixes();
        if !prefixes.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    if !prefixes.is_empty() {
        let _ = grant_zako_device_interactive_access(&prefixes)?;
    }

    if !wait_for_zako_ready(Duration::from_secs(8)) {
        anyhow::bail!("ZakoVDD 驱动已写入，但控制接口未就绪（请确认未受安全策略拦截或尝试重启系统）");
    }
    // 清理安装时可能自动拉起的空闲虚拟屏，避免桌面多出未使用的占位显示器
    std::thread::sleep(Duration::from_millis(250));
    let _ = zako_send_command("DESTROYMONITOR");
    Ok(())
}

/// 管理员权限下卸载 ZakoVDD 虚拟显示驱动及 MoraDesk 写入的配置。
pub fn uninstall_virtual_display_driver(driver_dir: Option<&Path>) -> Result<()> {
    let _ = zako_send_command("DESTROYMONITOR");
    std::thread::sleep(Duration::from_millis(150));

    let nefconc = driver_dir
        .map(|d| d.join("nefconc.exe"))
        .filter(|p| p.is_file())
        .or_else(|| default_bundled_driver_dir().map(|d| d.join("nefconc.exe")));
    if let Some(ref tool) = nefconc {
        let _ = Command::new(tool)
            .args([
                "--remove-device-node",
                "--hardware-id",
                ZAKO_HARDWARE_ID,
                "--class-guid",
                ZAKO_DISPLAY_CLASS_GUID,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    for prefix in find_zako_instance_prefixes() {
        let inst = prefix.replace('#', "\\").to_ascii_uppercase();
        let _ = run_pnputil_bounded(&["/remove-device", &inst], Duration::from_secs(12));
    }
    if let Ok(out) = Command::new("pnputil.exe")
        .args(["/enum-drivers"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let mut current_oem: Option<String> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(pos) = trimmed.to_ascii_lowercase().find("oem") {
                if trimmed.to_ascii_lowercase().ends_with(".inf") {
                    current_oem = Some(trimmed[pos..].trim().to_string());
                    continue;
                }
            }
            if trimmed.to_ascii_lowercase().contains("zakovdd.inf") {
                if let Some(oem) = current_oem.take() {
                    let _ = run_pnputil_bounded(
                        &["/delete-driver", &oem, "/uninstall", "/force"],
                        Duration::from_secs(15),
                    );
                }
            }
        }
    }
    if query_zako_reg_vdd_path().is_some_and(|p| {
        p.to_string_lossy()
            .eq_ignore_ascii_case(BUNDLED_ZAKO_CONFIG_DIR)
    }) {
        let _ = Command::new("reg.exe")
            .args(["delete", r"HKLM\SOFTWARE\ZakoTech\ZakoDisplayAdapter", "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let _ = std::fs::remove_dir_all(BUNDLED_ZAKO_CONFIG_DIR);
    Ok(())
}

/// 弹出一次 UAC 提权执行当前可执行文件的驱动维护子命令（如 `--install-vdd-driver`）并等待结束。
pub fn launch_elevated_vdd_action(action_arg: &str) -> Result<()> {
    let exe = std::env::current_exe().context("定位 MoraDesk 可执行文件失败")?;
    let verb_w = to_wide_z("runas");
    let file_w = to_wide_z(&exe.to_string_lossy());
    let params_w = to_wide_z(action_arg);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        let code = std::io::Error::last_os_error().raw_os_error();
        if code == Some(1223) {
            anyhow::bail!("已取消管理员授权");
        }
        return Err(anyhow!("拉起管理员安装进程失败: {e}"));
    }
    if sei.hProcess.is_invalid() {
        anyhow::bail!("未能获取管理员安装进程句柄");
    }
    let wait = unsafe { WaitForSingleObject(sei.hProcess, 90_000) };
    let mut exit_code = 1u32;
    let got_code = unsafe { GetExitCodeProcess(sei.hProcess, &mut exit_code) }.is_ok();
    let _ = unsafe { CloseHandle(sei.hProcess) };
    if wait != WAIT_OBJECT_0 {
        anyhow::bail!("虚拟显示驱动操作超时");
    }
    if !got_code || exit_code != 0 {
        anyhow::bail!("虚拟显示驱动操作失败（退出码 {exit_code}）");
    }
    Ok(())
}

/// 启动期无句柄状态下预检与扩容虚拟显示驱动容量（预置至少 2 块虚拟屏槽位），保证会话期零 PnP 重启。
pub fn prepare_virtual_display_driver() {
    recover_stale_display_watchdogs();
    let zako_prefixes = find_zako_instance_prefixes();
    if zako_prefixes.is_empty() {
        return;
    }
    if !zako_is_available() {
        let _ = restart_zako_pnp_adapter(&zako_prefixes);
        let _ = wait_for_zako_ready(Duration::from_secs(6));
    }
    if read_zako_vdd_count().is_some_and(|c| c < 2) {
        if let Err(e) = apply_zako_display_count(2, &zako_prefixes) {
            eprintln!("[virtual-display] 启动期预置 ZakoVDD 双屏容量失败: {e:#}");
        }
    }
    let has_active_zako = query_active_display_paths().is_some_and(|(active, _)| {
        active
            .iter()
            .any(|p| is_zako_target(p.targetInfo.adapterId, p.targetInfo.id, &zako_prefixes))
    });
    if !has_active_zako && has_available_zako_targets() {
        let _ = zako_send_command("DESTROYMONITOR");
    }
}

fn order_display_names(displays: &[crate::CaptureDisplay]) -> Vec<String> {
    let info: Vec<session::control::DisplayInfo> = displays
        .iter()
        .map(|d| session::control::DisplayInfo {
            name: d.device_name.clone(),
            width: d.width,
            height: d.height,
            hz: d.reported_integer_hz,
            primary: d.primary,
        })
        .collect();
    session::control::ordered_displays(&info)
        .into_iter()
        .map(|d| d.name.clone())
        .collect()
}

/// 根据远程连接配置创建会话级虚拟屏幕，并在专属模式下临时关闭物理显示器。
pub fn setup_virtual_display_session(
    mode: VirtualDisplayMode,
    requested_count: u8,
) -> Result<VirtualDisplaySession> {
    if mode == VirtualDisplayMode::Off {
        return Ok(VirtualDisplaySession::default());
    }
    let req = usize::from(requested_count.clamp(1, 4));
    let _ = crate::ensure_console_session();
    let existing = capture_displays()?;

    let (active_paths_before, modes_before) =
        query_active_display_paths().context("读取当前活动显示拓扑失败")?;
    let zako_prefixes = find_zako_instance_prefixes();
    let existing_zako_count = active_paths_before
        .iter()
        .filter(|p| is_zako_target(p.targetInfo.adapterId, p.targetInfo.id, &zako_prefixes))
        .count();

    let need_new_virtual = req;
    let desired_zako_total = match mode {
        VirtualDisplayMode::Off => unreachable!(),
        VirtualDisplayMode::Extend => existing_zako_count + need_new_virtual,
        VirtualDisplayMode::Exclusive => req,
    };

    if !zako_is_available() && !zako_prefixes.is_empty() {
        let _ = restart_zako_pnp_adapter(&zako_prefixes);
        let _ = wait_for_zako_ready(Duration::from_secs(6));
    }

    if !zako_is_available() {
        if mode == VirtualDisplayMode::Extend && existing.len() == 1 && need_new_virtual == 1 {
            if let Some(fallback_guard) = ensure_second_display()? {
                let after = capture_displays()?;
                let prev_names: HashSet<String> = existing
                    .iter()
                    .map(|d| d.device_name.to_ascii_lowercase())
                    .collect();
                let created: Vec<String> = after
                    .iter()
                    .filter(|d| !prev_names.contains(&d.device_name.to_ascii_lowercase()))
                    .map(|d| d.device_name.clone())
                    .collect();
                let assigned = if created.is_empty() {
                    order_display_names(&after).into_iter().take(req).collect()
                } else {
                    created.clone()
                };
                return Ok(VirtualDisplaySession {
                    assigned_displays: assigned,
                    created_virtual_displays: created,
                    guard: Some(VirtualTopologyGuard {
                        active_paths_before: Some((active_paths_before, modes_before)),
                        zako_used: false,
                        watchdog_flag: None,
                        watchdog_child: None,
                        fallback_second: Some(fallback_guard),
                        restored: false,
                    }),
                });
            }
        }
        let status = virtual_display_driver_status();
        if status.needs_acl_repair {
            anyhow::bail!("已检测到 ZakoVDD 驱动但普通用户无权访问，请在宿主机 MoraDesk「配置」中点击修复虚拟屏驱动权限");
        }
        anyhow::bail!("未检测到可用的 ZakoVDD 虚拟显示驱动，请在宿主机 MoraDesk「配置」中一键安装内置虚拟屏驱动");
    }

    let orig_vdd_count = read_zako_vdd_count();
    let watchdog = spawn_display_watchdog(
        mode == VirtualDisplayMode::Exclusive,
        true,
    );

    let mut guard = VirtualTopologyGuard {
        active_paths_before: Some((active_paths_before.clone(), modes_before.clone())),
        zako_used: true,
        watchdog_flag: watchdog.as_ref().map(|(p, _)| p.clone()),
        watchdog_child: watchdog.map(|(_, c)| c),
        fallback_second: None,
        restored: false,
    };

    let res = (|| -> Result<VirtualDisplaySession> {
        let all_before = query_all_display_paths().context("枚举显示路径失败")?.0;
        let before_non_zako: HashSet<LuidIdKey> = all_before
            .iter()
            .filter(|p| {
                p.targetInfo.targetAvailable.as_bool()
                    && !is_zako_target(p.targetInfo.adapterId, p.targetInfo.id, &zako_prefixes)
            })
            .map(|p| LuidIdKey::from_luid(p.targetInfo.adapterId, p.targetInfo.id))
            .collect();

        let existing_avail_zako =
            collect_available_zako_targets(&all_before, &zako_prefixes, None);

        let need_reload_count = orig_vdd_count.is_some_and(|c| (c as usize) < desired_zako_total)
            || (orig_vdd_count.is_none()
                && desired_zako_total > 1
                && existing_avail_zako.len() < desired_zako_total);

        if need_reload_count {
            apply_zako_display_count(desired_zako_total as u32, &zako_prefixes)?;
        }

        let current_zako = query_all_display_paths()
            .map(|(paths, _)| {
                collect_available_zako_targets(&paths, &zako_prefixes, Some(&before_non_zako))
            })
            .unwrap_or_default();

        if current_zako.len() < desired_zako_total {
            zako_send_command("CREATEMONITOR").context("ZakoVDD 创建虚拟显示器")?;
        }

        let poll_deadline = Instant::now() + Duration::from_secs(7);
        let mut all_after = Vec::new();
        let mut zako_targets = Vec::new();
        let mut last_found_count = 0usize;
        while Instant::now() < poll_deadline {
            if let Some((paths, _)) = query_all_display_paths() {
                let found =
                    collect_available_zako_targets(&paths, &zako_prefixes, Some(&before_non_zako));
                last_found_count = found.len();
                if found.len() >= desired_zako_total {
                    all_after = paths;
                    zako_targets = found;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if zako_targets.len() < desired_zako_total {
            anyhow::bail!(
                "ZakoVDD 创建虚拟屏后仅检测到 {last_found_count} 个可用虚拟输出（需要 {desired_zako_total} 个）"
            );
        }

        let used_sources: HashSet<LuidIdKey> = if mode == VirtualDisplayMode::Extend {
            active_paths_before
                .iter()
                .map(|p| LuidIdKey::from_luid(p.sourceInfo.adapterId, p.sourceInfo.id))
                .collect()
        } else {
            HashSet::new()
        };

        let pick_targets: Vec<LuidIdKey> = if mode == VirtualDisplayMode::Extend {
            let active_zako: HashSet<LuidIdKey> = active_paths_before
                .iter()
                .map(|p| LuidIdKey::from_luid(p.targetInfo.adapterId, p.targetInfo.id))
                .collect();
            zako_targets
                .iter()
                .copied()
                .filter(|t| !active_zako.contains(t))
                .take(need_new_virtual)
                .collect()
        } else {
            zako_targets.iter().copied().take(req).collect()
        };
        if pick_targets.len() < need_new_virtual {
            anyhow::bail!(
                "可用 ZakoVDD 新增虚拟目标不足：得到 {}，需要 {need_new_virtual}",
                pick_targets.len()
            );
        }

        let mut new_virt_paths =
            select_paths_for_targets(&all_after, &pick_targets, &used_sources).ok_or_else(
                || anyhow!("无法为虚拟屏分配互不冲突的 DisplayConfig 源通道"),
            )?;
        for p in &mut new_virt_paths {
            p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
            p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
            p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        }

        let mut apply_paths = if mode == VirtualDisplayMode::Extend {
            let mut base = active_paths_before.clone();
            for p in &mut base {
                p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
                p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
                p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
            }
            base
        } else {
            Vec::new()
        };
        apply_paths.extend(new_virt_paths);

        let validate = unsafe {
            SetDisplayConfig(
                Some(&apply_paths),
                None,
                SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_VALIDATE,
            )
        };
        anyhow::ensure!(
            validate == 0,
            "SetDisplayConfig 校验虚拟屏拓扑失败 (status={validate})"
        );
        let apply = unsafe {
            SetDisplayConfig(
                Some(&apply_paths),
                None,
                SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
            )
        };
        anyhow::ensure!(
            apply == 0,
            "SetDisplayConfig 应用虚拟屏拓扑失败 (status={apply})"
        );

        let expected_total = if mode == VirtualDisplayMode::Exclusive {
            req
        } else {
            existing.len() + need_new_virtual
        };
        let active_deadline = Instant::now() + Duration::from_secs(4);
        let mut active_virt_names = Vec::new();
        while Instant::now() < active_deadline {
            if let (Some((active, _)), Ok(caps)) = (query_active_display_paths(), capture_displays()) {
                let mut virt_names = Vec::new();
                for t in &pick_targets {
                    if let Some(path) = active.iter().find(|p| {
                        same_luid(
                            p.targetInfo.adapterId,
                            LUID {
                                LowPart: t.low,
                                HighPart: t.high,
                            },
                        ) && p.targetInfo.id == t.id
                    }) {
                        if let Some(gdi) = source_gdi_name(path.sourceInfo.adapterId, path.sourceInfo.id) {
                            if caps.iter().any(|c| c.device_name.eq_ignore_ascii_case(&gdi)) {
                                virt_names.push(gdi);
                            }
                        }
                    }
                }
                let exact_match = if mode == VirtualDisplayMode::Exclusive {
                    caps.len() == expected_total && virt_names.len() == req
                } else {
                    caps.len() >= expected_total && virt_names.len() == need_new_virtual
                };
                if exact_match {
                    active_virt_names = virt_names;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(80));
        }

        if active_virt_names.len() < pick_targets.len() {
            anyhow::bail!(
                "虚拟屏拓扑已应用但未检测到全部活动显示输出（预期 {}, 实际 {:?}）",
                pick_targets.len(),
                active_virt_names
            );
        }

        ensure_reasonable_virtual_display_modes(&active_virt_names);
        arrange_virtual_displays_horizontally(
            &active_virt_names,
            mode == VirtualDisplayMode::Exclusive,
        )?;

        let final_caps = capture_displays()?;
        let mut sorted_virt: Vec<_> = active_virt_names
            .iter()
            .filter_map(|name| {
                final_caps
                    .iter()
                    .find(|d| d.device_name.eq_ignore_ascii_case(name))
                    .map(|d| (d.left, d.top, d.device_name.clone()))
            })
            .collect();
        sorted_virt.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
        let created_virtual_displays: Vec<String> =
            sorted_virt.into_iter().map(|(_, _, n)| n).collect();

        let assigned_displays = created_virtual_displays.clone();

        Ok(VirtualDisplaySession {
            assigned_displays,
            created_virtual_displays,
            guard: None,
        })
    })();

    match res {
        Ok(mut session) => {
            session.guard = Some(guard);
            Ok(session)
        }
        Err(err) => {
            guard.restore();
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_zako_vdd_settings_count() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<vdd_settings>
  <monitors>
    <count>2</count>
  </monitors>
</vdd_settings>"#;
        assert_eq!(parse_zako_vdd_count_xml(xml), Some(2));
        assert_eq!(parse_zako_vdd_count_xml("<count> 1 </count>"), Some(1));
        assert_eq!(parse_zako_vdd_count_xml("<vdd_settings/>"), None);
        let updated = replace_zako_vdd_count_xml(xml, 3).unwrap();
        assert_eq!(parse_zako_vdd_count_xml(&updated), Some(3));
        assert!(updated.contains("<monitors>"));
        let restored = replace_zako_vdd_count_xml(&updated, 1).unwrap();
        assert_eq!(parse_zako_vdd_count_xml(&restored), Some(1));
    }

    #[test]
    fn picks_disjoint_source_and_target_paths() {
        let s0 = LuidIdKey { low: 1, high: 0, id: 0 };
        let s1 = LuidIdKey { low: 1, high: 0, id: 1 };
        let t0 = LuidIdKey { low: 1, high: 0, id: 100 };
        let t1 = LuidIdKey { low: 1, high: 0, id: 101 };
        // Both targets list s0 before s1; naive greedy would pick s0 twice.
        let candidates = vec![
            (s0, t0, 0),
            (s1, t0, 1),
            (s0, t1, 2),
            (s1, t1, 3),
        ];
        let picked = pick_disjoint_paths(&candidates, &[t0, t1], &HashSet::new()).unwrap();
        assert_eq!(picked, vec![0, 3]);

        // If s0 is already used by physical monitor, only s1 remains for one target.
        let used = HashSet::from([s0]);
        assert!(pick_disjoint_paths(&candidates, &[t0, t1], &used).is_none());
        assert_eq!(
            pick_disjoint_paths(&candidates, &[t1], &used).unwrap(),
            vec![3]
        );
    }
}

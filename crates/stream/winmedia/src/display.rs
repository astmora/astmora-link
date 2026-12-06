//! Enumerate active sources in the calling Windows desktop session and adjust temporary display modes.
use crate::display_selection::{
    select_display_mode, select_dpi_relative_step, select_indices, CaptureDisplay,
};
use anyhow::{anyhow, ensure, Result};
use windows::{
    core::{BOOL, PCWSTR},
    Win32::{
        Devices::Display::*,
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LPARAM, LUID, RECT},
        Graphics::Gdi::*,
    },
};

const DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(-3);
const DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE: DISPLAYCONFIG_DEVICE_INFO_TYPE =
    DISPLAYCONFIG_DEVICE_INFO_TYPE(-4);

#[repr(C)]
struct DisplayConfigGetDpiScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_scale_rel: i32,
    cur_scale_rel: i32,
    max_scale_rel: i32,
}

#[repr(C)]
struct DisplayConfigSetDpiScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    scale_rel: i32,
}

const _: () = {
    assert!(std::mem::size_of::<DisplayConfigGetDpiScale>() == 32);
    assert!(std::mem::size_of::<DisplayConfigSetDpiScale>() == 24);
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalDisplayMode {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub bits_per_pel: u32,
    pub hz: u32,
    /// `(adapter_low, adapter_high, source_id, orig_scale_rel)`
    pub dpi_restore: Option<(u32, i32, u32, i32)>,
}

fn find_display_source(device_name: &str) -> Option<(LUID, u32)> {
    unsafe {
        for _ in 0..4 {
            let mut path_count = 0u32;
            let mut mode_count = 0u32;
            if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count)
                != ERROR_SUCCESS
            {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let err = QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            );
            if err == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if err != ERROR_SUCCESS {
                return None;
            }
            paths.truncate(path_count as usize);
            for p in &paths {
                let mut src_name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: p.sourceInfo.adapterId,
                        id: p.sourceInfo.id,
                    },
                    ..Default::default()
                };
                if DisplayConfigGetDeviceInfo(&mut src_name.header) == 0 {
                    let len = src_name
                        .viewGdiDeviceName
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(src_name.viewGdiDeviceName.len());
                    let name = String::from_utf16_lossy(&src_name.viewGdiDeviceName[..len]);
                    if name.eq_ignore_ascii_case(device_name) {
                        return Some((p.sourceInfo.adapterId, p.sourceInfo.id));
                    }
                }
            }
            return None;
        }
        None
    }
}

fn apply_display_dpi_scale(device_name: &str, scale_percent: u16) -> Option<(u32, i32, u32, i32)> {
    let (adapter_id, source_id) = find_display_source(device_name)?;
    unsafe {
        let mut get = DisplayConfigGetDpiScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE,
                size: std::mem::size_of::<DisplayConfigGetDpiScale>() as u32,
                adapterId: adapter_id,
                id: source_id,
            },
            min_scale_rel: 0,
            cur_scale_rel: 0,
            max_scale_rel: 0,
        };
        if DisplayConfigGetDeviceInfo(&mut get.header) != 0 {
            return None;
        }
        let target_rel =
            select_dpi_relative_step(scale_percent, get.min_scale_rel, get.max_scale_rel)?;
        if target_rel == get.cur_scale_rel {
            return None;
        }
        let set = DisplayConfigSetDpiScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE,
                size: std::mem::size_of::<DisplayConfigSetDpiScale>() as u32,
                adapterId: adapter_id,
                id: source_id,
            },
            scale_rel: target_rel,
        };
        if DisplayConfigSetDeviceInfo(&set.header) == 0 {
            Some((
                adapter_id.LowPart,
                adapter_id.HighPart,
                source_id,
                get.cur_scale_rel,
            ))
        } else {
            None
        }
    }
}

fn restore_display_dpi_scale(dpi_restore: Option<(u32, i32, u32, i32)>) {
    let Some((low, high, source_id, orig_rel)) = dpi_restore else {
        return;
    };
    let set = DisplayConfigSetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE,
            size: std::mem::size_of::<DisplayConfigSetDpiScale>() as u32,
            adapterId: LUID {
                LowPart: low,
                HighPart: high,
            },
            id: source_id,
        },
        scale_rel: orig_rel,
    };
    unsafe {
        let _ = DisplayConfigSetDeviceInfo(&set.header);
    }
}

pub fn capture_displays() -> Result<Vec<CaptureDisplay>> {
    Ok(capture_targets()?
        .into_iter()
        .map(|(_, info)| info)
        .collect())
}

pub(crate) fn to_wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn set_display_resolution(
    device_name: Option<&str>,
    target_w: u16,
    target_h: u16,
) -> Result<(CaptureDisplay, OriginalDisplayMode)> {
    set_display_resolution_and_scale(device_name, target_w, target_h, None)
}

pub fn set_display_resolution_and_scale(
    device_name: Option<&str>,
    target_w: u16,
    target_h: u16,
    scale_percent: Option<u16>,
) -> Result<(CaptureDisplay, OriginalDisplayMode)> {
    let displays = capture_displays()?;
    ensure!(!displays.is_empty(), "没有可用 Windows 显示器");
    let indices = select_indices(&displays, device_name)?;
    let chosen = &displays[indices[0]];
    let wide = to_wide_z(&chosen.device_name);
    let mut current = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    unsafe {
        ensure!(
            EnumDisplaySettingsW(PCWSTR(wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut current)
                .as_bool(),
            "EnumDisplaySettingsW(ENUM_CURRENT_SETTINGS) 失败"
        );
    }
    let mut orig = OriginalDisplayMode {
        device_name: chosen.device_name.clone(),
        width: current.dmPelsWidth,
        height: current.dmPelsHeight,
        bits_per_pel: current.dmBitsPerPel,
        hz: current.dmDisplayFrequency,
        dpi_restore: None,
    };

    let mut raw_modes = Vec::new();
    let mut dev_modes = Vec::new();
    for idx in 0u32.. {
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe {
            EnumDisplaySettingsW(
                PCWSTR(wide.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(idx),
                &mut mode,
            )
            .as_bool()
        } {
            break;
        }
        raw_modes.push((
            mode.dmPelsWidth,
            mode.dmPelsHeight,
            mode.dmBitsPerPel,
            mode.dmDisplayFrequency,
        ));
        dev_modes.push(mode);
    }
    let mode_idx = select_display_mode(&raw_modes, target_w, target_h, orig.hz)
        .ok_or_else(|| anyhow!("显示器 {} 没有可用模式", chosen.device_name))?;
    let mut target_mode = dev_modes[mode_idx];
    if target_mode.dmPelsWidth == orig.width && target_mode.dmPelsHeight == orig.height {
        orig.dpi_restore =
            scale_percent.and_then(|s| apply_display_dpi_scale(&chosen.device_name, s));
        return Ok((chosen.clone(), orig));
    }
    target_mode.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
    let status = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            Some(&target_mode),
            None,
            CDS_FULLSCREEN,
            None,
        )
    };
    ensure!(
        status == DISP_CHANGE_SUCCESSFUL,
        "ChangeDisplaySettingsExW 失败 (status={})",
        status.0
    );
    orig.dpi_restore = scale_percent.and_then(|s| apply_display_dpi_scale(&chosen.device_name, s));
    let updated = capture_displays()?
        .into_iter()
        .find(|d| d.device_name.eq_ignore_ascii_case(&chosen.device_name))
        .unwrap_or_else(|| {
            let mut d = chosen.clone();
            d.width = target_mode.dmPelsWidth;
            d.height = target_mode.dmPelsHeight;
            d
        });
    Ok((updated, orig))
}

pub fn restore_display_resolution(orig: &OriginalDisplayMode) -> Result<()> {
    let wide = to_wide_z(&orig.device_name);
    let status =
        unsafe { ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), None, None, CDS_TYPE(0), None) };
    if status == DISP_CHANGE_SUCCESSFUL {
        restore_display_dpi_scale(orig.dpi_restore);
        return Ok(());
    }
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        dmPelsWidth: orig.width,
        dmPelsHeight: orig.height,
        dmFields: DM_PELSWIDTH | DM_PELSHEIGHT,
        ..Default::default()
    };
    if orig.bits_per_pel >= 24 {
        mode.dmBitsPerPel = orig.bits_per_pel;
        mode.dmFields |= DM_BITSPERPEL;
    }
    let retry = unsafe {
        ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), Some(&mode), None, CDS_TYPE(0), None)
    };
    restore_display_dpi_scale(orig.dpi_restore);
    ensure!(
        retry == DISP_CHANGE_SUCCESSFUL,
        "恢复显示器分辨率失败 (status={})",
        retry.0
    );
    Ok(())
}

use std::os::windows::process::CommandExt;

pub enum SecondDisplayGuard {
    Topology {
        active_paths_before: Vec<DISPLAYCONFIG_PATH_INFO>,
        modes_before: Vec<DISPLAYCONFIG_MODE_INFO>,
    },
    Controller(std::process::Child),
}

impl Drop for SecondDisplayGuard {
    fn drop(&mut self) {
        match self {
            SecondDisplayGuard::Topology {
                active_paths_before,
                modes_before,
            } => unsafe {
                let _ = SetDisplayConfig(
                    Some(active_paths_before),
                    Some(modes_before),
                    SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
                );
            },
            SecondDisplayGuard::Controller(child) => {
                extern "system" {
                    fn GenerateConsoleCtrlEvent(
                        dw_ctrl_event: u32,
                        dw_process_group_id: u32,
                    ) -> i32;
                }
                let pid = child.id();
                if unsafe { GenerateConsoleCtrlEvent(1, pid) } != 0 {
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(500);
                    while std::time::Instant::now() < deadline {
                        if matches!(child.try_wait(), Ok(Some(_))) {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

pub(crate) fn query_display_paths(
    flags: QUERY_DISPLAY_CONFIG_FLAGS,
) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    unsafe {
        for _ in 0..4 {
            let mut path_count = 0u32;
            let mut mode_count = 0u32;
            if GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count)
                != ERROR_SUCCESS
            {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
            let err = QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            );
            if err == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if err != ERROR_SUCCESS {
                return None;
            }
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);
            return Some((paths, modes));
        }
        None
    }
}

pub(crate) fn query_all_display_paths(
) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    query_display_paths(QDC_ALL_PATHS)
}

pub(crate) fn query_active_display_paths(
) -> Option<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    query_display_paths(QDC_ONLY_ACTIVE_PATHS)
}

pub(crate) fn same_luid(a: LUID, b: LUID) -> bool {
    a.LowPart == b.LowPart && a.HighPart == b.HighPart
}

fn poll_for_second_display(timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if capture_displays().is_ok_and(|d| d.len() >= 2) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    capture_displays().is_ok_and(|d| d.len() >= 2)
}

fn find_idd_controller_exe() -> Option<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        let p = std::path::PathBuf::from(home);
        dirs.push(p.join("MoraDesk"));
        dirs.push(p);
    }
    dirs.push(std::path::PathBuf::from(
        r"C:\ProgramData\MoraLink-Portable",
    ));

    for dir in dirs {
        for name in ["MoraLinkIddControl.exe", "MoraLinkIddControl-v174.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 当当前桌面仅有 1 块活动显示器时，尝试按需扩展第 2 块显示器并返回守卫以在会话结束时还原。
pub fn ensure_second_display() -> Result<Option<SecondDisplayGuard>> {
    if capture_displays()?.len() >= 2 {
        return Ok(None);
    }

    if let Some((all_paths, modes_before)) = query_all_display_paths() {
        let active_paths: Vec<_> = all_paths
            .iter()
            .copied()
            .filter(|p| (p.flags & DISPLAYCONFIG_PATH_ACTIVE) != 0)
            .collect();
        if active_paths.len() >= 2 {
            return Ok(None);
        }
        let primary_adapter = active_paths.first().map(|p| p.sourceInfo.adapterId);
        let mut candidates: Vec<DISPLAYCONFIG_PATH_INFO> = all_paths
            .iter()
            .copied()
            .filter(|p| {
                (p.flags & DISPLAYCONFIG_PATH_ACTIVE) == 0
                    && p.targetInfo.targetAvailable.as_bool()
                    && !active_paths.iter().any(|a| {
                        (same_luid(a.targetInfo.adapterId, p.targetInfo.adapterId)
                            && a.targetInfo.id == p.targetInfo.id)
                            || (same_luid(a.sourceInfo.adapterId, p.sourceInfo.adapterId)
                                && a.sourceInfo.id == p.sourceInfo.id)
                    })
            })
            .collect();
        candidates.sort_by_key(|p| {
            let same_adapter =
                primary_adapter.is_some_and(|a| same_luid(a, p.sourceInfo.adapterId));
            u8::from(!same_adapter)
        });

        let mut seen_targets: Vec<(LUID, u32)> = Vec::new();
        for mut cand in candidates {
            if seen_targets.iter().any(|(l, id)| {
                same_luid(*l, cand.targetInfo.adapterId) && *id == cand.targetInfo.id
            }) {
                continue;
            }
            seen_targets.push((cand.targetInfo.adapterId, cand.targetInfo.id));
            cand.flags |= DISPLAYCONFIG_PATH_ACTIVE;
            cand.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
            cand.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;

            let mut try_paths = active_paths.clone();
            try_paths.push(cand);
            let validate = unsafe {
                SetDisplayConfig(
                    Some(&try_paths),
                    Some(&modes_before),
                    SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_VALIDATE,
                )
            };
            if validate != 0 {
                continue;
            }
            let apply = unsafe {
                SetDisplayConfig(
                    Some(&try_paths),
                    Some(&modes_before),
                    SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_APPLY,
                )
            };
            if apply == 0 && poll_for_second_display(std::time::Duration::from_millis(1500)) {
                return Ok(Some(SecondDisplayGuard::Topology {
                    active_paths_before: active_paths,
                    modes_before,
                }));
            }
        }
    }

    if let Some(ctrl_exe) = find_idd_controller_exe() {
        const CREATE_NO_WINDOW_AND_GROUP: u32 = 0x0800_0200;
        if let Ok(mut child) = std::process::Command::new(&ctrl_exe)
            .args(["--seconds", "86400"])
            .creation_flags(CREATE_NO_WINDOW_AND_GROUP)
            .spawn()
        {
            if poll_for_second_display(std::time::Duration::from_millis(3000)) {
                return Ok(Some(SecondDisplayGuard::Controller(child)));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    Ok(None)
}

pub(crate) fn capture_targets() -> Result<Vec<(HMONITOR, CaptureDisplay)>> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        if !list.contains(&monitor) {
            list.push(monitor);
        }
        true.into()
    }
    let mut monitors = Vec::new();
    unsafe {
        ensure!(
            EnumDisplayMonitors(
                None,
                None,
                Some(collect),
                LPARAM((&mut monitors as *mut Vec<HMONITOR>) as isize)
            )
            .as_bool(),
            "EnumDisplayMonitors failed"
        );
    }
    let mut targets = Vec::new();
    for monitor in monitors {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        unsafe {
            ensure!(
                GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool(),
                "GetMonitorInfoW failed"
            );
        }
        let rect = info.monitorInfo.rcMonitor;
        let width = i64::from(rect.right) - i64::from(rect.left);
        let height = i64::from(rect.bottom) - i64::from(rect.top);
        ensure!(width > 0 && height > 0, "invalid active display bounds");
        let name_len = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let device_name = String::from_utf16_lossy(&info.szDevice[..name_len]);
        let mut mode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let hz = unsafe {
            EnumDisplaySettingsW(
                PCWSTR(info.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            )
            .as_bool()
        }
        .then_some(mode.dmDisplayFrequency)
        .filter(|&hz| hz > 1);
        targets.push((
            monitor,
            CaptureDisplay {
                device_name,
                left: rect.left,
                top: rect.top,
                width: width.try_into()?,
                height: height.try_into()?,
                primary: info.monitorInfo.dwFlags & 1 != 0,
                reported_integer_hz: hz,
            },
        ));
    }
    Ok(targets)
}

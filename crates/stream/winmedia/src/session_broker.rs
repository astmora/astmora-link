//! Windows Session-0 → Active Console Session broker & `Winlogon` ↔ `Default` desktop switcher.
//!
//! Enables true zero-attendance, one-click remote desktop on Windows (including KVM VMs booted to
//! the Lock Screen `LogonUI` and UAC elevation prompts):
//! - When `astmora-node.exe run` starts as `NT AUTHORITY\SYSTEM` in Session 0 (boot service / task),
//!   [`maybe_run_session0_broker`] duplicates the `SYSTEM` token with `TokenSessionId` set to
//!   `WTSGetActiveConsoleSessionId()` and launches the worker process directly inside the active
//!   console session (`Session 1+`) on `winsta0\default`.
//! - Inside the active session, [`sync_thread_to_input_desktop`] keeps capture and `SendInput`
//!   threads attached to whichever desktop currently owns input (`Default` or `Winlogon`).

use anyhow::{anyhow, Context, Result};
use std::cell::RefCell;
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::time::Duration;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT, LUID, WAIT_OBJECT_0,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, DuplicateTokenEx, LookupPrivilegeValueW, SecurityIdentification,
    SetTokenInformation, TokenPrimary, TokenSessionId, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_ALL_ACCESS, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
    OpenProcessToken, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

const DESKTOP_ALL_ACCESS: u32 = 0x01FF;
const DESKTOP_READOBJECTS: u32 = 0x0001;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const SESSION_WORKER_ENV: &str = "ASTMORA_SESSION_WORKER";

thread_local! {
    static OWNED_THREAD_DESKTOP: RefCell<Option<HDESK>> = const { RefCell::new(None) };
}

fn to_wide_null(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn desktop_name(hdesk: HDESK) -> Option<String> {
    if hdesk.is_invalid() {
        return None;
    }
    let mut buf = [0u16; 128];
    let mut needed = 0u32;
    let ok = unsafe {
        GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Returns the name of the active input desktop in this session (typically `"Default"` or `"Winlogon"`).
pub fn current_input_desktop_name() -> Option<String> {
    unsafe {
        let Ok(hdesk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS),
        ) else {
            return None;
        };
        let name = desktop_name(hdesk);
        let _ = CloseDesktop(hdesk);
        name
    }
}

/// Returns `true` when the active input desktop is a secure/non-default desktop (`Winlogon` lock
/// screen, UAC consent prompt, or screen saver) where WinRT WGC cannot capture directly.
pub fn is_input_desktop_secure() -> bool {
    current_input_desktop_name()
        .is_some_and(|name| !name.is_empty() && !name.eq_ignore_ascii_case("Default"))
}

/// Attaches the calling thread to whichever Windows desktop currently owns user input (`Default`
/// or `Winlogon`). Returns `true` if a desktop switch occurred.
pub fn sync_thread_to_input_desktop() -> bool {
    unsafe {
        let Ok(input_desk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_ALL_ACCESS),
        ) else {
            return false;
        };
        let cur_name = GetThreadDesktop(GetCurrentThreadId())
            .ok()
            .and_then(desktop_name);
        let input_name = desktop_name(input_desk);
        if cur_name.is_some()
            && input_name.is_some()
            && cur_name
                .as_deref()
                .zip(input_name.as_deref())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            let _ = CloseDesktop(input_desk);
            return false;
        }
        if SetThreadDesktop(input_desk).is_ok() {
            OWNED_THREAD_DESKTOP.with(|slot| {
                if let Some(prev) = slot.borrow_mut().replace(input_desk) {
                    let _ = CloseDesktop(prev);
                }
            });
            true
        } else {
            let _ = CloseDesktop(input_desk);
            false
        }
    }
}

/// If the current process is `astmora-node.exe run` running in Windows Session 0 (boot service /
/// SYSTEM Scheduled Task), runs a lightweight supervisor that spawns and maintains the real worker
/// inside the active interactive console session (`Session 1+`) as `SYSTEM`.
///
/// Returns `None` when already in an interactive session, when invoked as the spawned worker,
/// or for non-`run` subcommands (`join`, `viewer`, `--help`).
pub fn maybe_run_session0_broker() -> Option<Result<()>> {
    if std::env::var_os(SESSION_WORKER_ENV).is_some() {
        return None;
    }
    let is_run_cmd = std::env::args_os()
        .skip(1)
        .any(|a| a.to_string_lossy().eq_ignore_ascii_case("run"));
    if !is_run_cmd {
        return None;
    }
    let mut sid = 0u32;
    let ok = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut sid).is_ok() };
    if !ok || sid != 0 {
        return None;
    }
    Some(run_session0_broker_loop())
}

fn enable_privilege(token: HANDLE, name: &str) {
    let wide = to_wide_null(OsStr::new(name));
    let mut luid = LUID::default();
    unsafe {
        if LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(wide.as_ptr()), &mut luid).is_err() {
            return;
        }
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
    }
}

fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

fn build_worker_command_line(exe: &std::path::Path) -> Vec<u16> {
    let mut parts = Vec::new();
    parts.push(quote_windows_arg(&exe.to_string_lossy()));
    for arg in std::env::args_os().skip(1) {
        parts.push(quote_windows_arg(&arg.to_string_lossy()));
    }
    to_wide_null(OsStr::new(&parts.join(" ")))
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn spawn_worker_in_session(target_sid: u32) -> Result<PROCESS_INFORMATION> {
    let exe = std::env::current_exe().context("resolve current_exe")?;
    let exe_w = to_wide_null(exe.as_os_str());
    let mut cmd_w = build_worker_command_line(&exe);
    let mut desktop_w = to_wide_null(OsStr::new("winsta0\\default"));

    // Mark child environment so the spawned worker runs directly instead of re-entering broker mode.
    unsafe {
        std::env::set_var(SESSION_WORKER_ENV, "1");
    }

    unsafe {
        let mut cur_token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ALL_ACCESS | TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut cur_token,
        )
        .context("OpenProcessToken(SYSTEM)")?;
        let _cur_guard = HandleGuard(cur_token);

        enable_privilege(cur_token, "SeTcbPrivilege");
        enable_privilege(cur_token, "SeAssignPrimaryTokenPrivilege");
        enable_privilege(cur_token, "SeIncreaseQuotaPrivilege");

        let mut dup_token = HANDLE::default();
        DuplicateTokenEx(
            cur_token,
            windows::Win32::Security::TOKEN_ACCESS_MASK(MAXIMUM_ALLOWED),
            None,
            SecurityIdentification,
            TokenPrimary,
            &mut dup_token,
        )
        .context("DuplicateTokenEx(TokenPrimary)")?;
        let _dup_guard = HandleGuard(dup_token);

        SetTokenInformation(
            dup_token,
            TokenSessionId,
            &target_sid as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .with_context(|| format!("SetTokenInformation(TokenSessionId={target_sid})"))?;

        let log_file = exe.parent().and_then(|dir| {
            let path = dir.join("worker.log");
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)
                .ok()
        });
        let mut si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop_w.as_mut_ptr()),
            ..Default::default()
        };
        let mut inherit_handles = false;
        if let Some(ref f) = log_file {
            let h = HANDLE(f.as_raw_handle() as *mut c_void);
            if SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT).is_ok() {
                si.dwFlags = STARTF_USESTDHANDLES;
                si.hStdOutput = h;
                si.hStdError = h;
                inherit_handles = true;
            }
        }
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(
            Some(dup_token),
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(cmd_w.as_mut_ptr())),
            None,
            None,
            inherit_handles,
            CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
        .with_context(|| format!("CreateProcessAsUserW(session={target_sid})"))?;

        Ok(pi)
    }
}

fn run_session0_broker_loop() -> Result<()> {
    eprintln!("[session-broker] running in Session 0; watching active console session...");
    loop {
        let target_sid = unsafe { WTSGetActiveConsoleSessionId() };
        if target_sid == 0 || target_sid == u32::MAX {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        match spawn_worker_in_session(target_sid) {
            Ok(pi) => {
                let proc_guard = HandleGuard(pi.hProcess);
                let _thread_guard = HandleGuard(pi.hThread);
                eprintln!(
                    "[session-broker] spawned astmora-node worker pid={} in console session {}",
                    pi.dwProcessId, target_sid
                );
                loop {
                    let wait = unsafe { WaitForSingleObject(proc_guard.0, 500) };
                    if wait == WAIT_OBJECT_0 {
                        eprintln!(
                            "[session-broker] worker pid={} in session {} exited; restarting in 2s",
                            pi.dwProcessId, target_sid
                        );
                        break;
                    }
                    let current_sid = unsafe { WTSGetActiveConsoleSessionId() };
                    if current_sid != 0 && current_sid != u32::MAX && current_sid != target_sid {
                        eprintln!(
                            "[session-broker] console session changed {} -> {}; migrating worker",
                            target_sid, current_sid
                        );
                        unsafe {
                            let _ = TerminateProcess(proc_guard.0, 0);
                            let _ = WaitForSingleObject(proc_guard.0, 2000);
                        }
                        break;
                    }
                }
                std::thread::sleep(Duration::from_secs(2));
            }
            Err(e) => {
                eprintln!(
                    "[session-broker] failed to spawn worker in session {target_sid}: {e:#}; retrying in 3s"
                );
                // If launching in console session fails persistently (e.g. non-SYSTEM user in Session 0),
                // fall back to running directly rather than looping forever with no connectivity.
                let msg = format!("{e:#}");
                if msg.contains("0x80070522") || msg.contains("1314") {
                    return Err(anyhow!("insufficient privilege for Session-0 broker: {e:#}"));
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    }
}

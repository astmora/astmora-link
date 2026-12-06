//! Desktop UX integration for the unified all-in-one MoraLink app (`ctl` + `node`):
//! - Windows: hides auto-created orphan CMD window on double-click, launches Edge/Chrome `--app`
//!   native window, runs pure Win32 `Shell_NotifyIconW` System Tray with live status & menu,
//!   shows native `MessageBoxW` fatal error dialogs when running console-less, enforces an
//!   OS-level `CreateMutexW` single-instance lock, and manages
//!   `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` autostart.
//! - macOS: launches Chrome/Edge/Brave `--app` standalone window (falling back to `open`),
//!   enforces `flock` single-instance locking, and manages `~/Library/LaunchAgents/ai.astmora.moralink.plist`.
//! - Linux: launches standalone `--app` browser window, enforces `flock` single-instance locking,
//!   and manages XDG autostart.

use astmora_node_core::UnifiedDesktopState;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicIsize;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{info, warn};

static ORPHAN_CONSOLE_HIDDEN: AtomicBool = AtomicBool::new(false);

/// RAII handle holding the OS-level single-instance lock (`CreateMutexW` on Windows,
/// `flock(LOCK_EX | LOCK_NB)` on Unix) until the unified desktop app exits.
pub struct SingleInstanceGuard {
    #[cfg(target_os = "windows")]
    mutex_handle: Option<isize>,
    #[cfg(unix)]
    _lock_file: Option<std::fs::File>,
}

impl SingleInstanceGuard {
    fn noop() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            mutex_handle: None,
            #[cfg(unix)]
            _lock_file: None,
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if let Some(raw) = self.mutex_handle.take() {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(
                    windows::Win32::Foundation::HANDLE(raw as *mut std::ffi::c_void),
                );
            }
        }
    }
}

/// Outcome of attempting to acquire the OS-level single-instance lock for a desktop app port.
pub enum SingleInstanceAcquire {
    Acquired(SingleInstanceGuard),
    AlreadyRunning,
}

/// Acquires an OS-level single-instance lock scoped to `local_api.port()`.
/// - Windows: named kernel mutex `Local\ai.astmora.moralink.desktop.<port>`.
/// - Unix: non-blocking exclusive `flock` on `<state_dir>/desktop-app-<port>.lock`.
pub fn acquire_single_instance_lock(
    state_dir: &Path,
    local_api: SocketAddr,
) -> SingleInstanceAcquire {
    let port = local_api.port();
    if port == 0 {
        return SingleInstanceAcquire::Acquired(SingleInstanceGuard::noop());
    }

    #[cfg(target_os = "windows")]
    {
        let _ = state_dir;
        use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows_core::PCWSTR;

        let name = format!("Local\\ai.astmora.moralink.desktop.{port}");
        let wide = to_wide_null(&name);
        unsafe {
            match CreateMutexW(None, false, PCWSTR(wide.as_ptr())) {
                Ok(handle) => {
                    let last_err = GetLastError();
                    if last_err == ERROR_ALREADY_EXISTS {
                        let _ = CloseHandle(handle);
                        SingleInstanceAcquire::AlreadyRunning
                    } else {
                        SingleInstanceAcquire::Acquired(SingleInstanceGuard {
                            mutex_handle: Some(handle.0 as isize),
                        })
                    }
                }
                Err(e) => {
                    warn!(mutex = %name, "CreateMutexW failed; continuing with HTTP/TCP fallback: {e}");
                    SingleInstanceAcquire::Acquired(SingleInstanceGuard::noop())
                }
            }
        }
    }

    #[cfg(unix)]
    {
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::os::unix::io::AsRawFd;

        let _ = std::fs::create_dir_all(state_dir);
        let lock_path = state_dir.join(format!("desktop-app-{port}.lock"));
        let mut file = match OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
        {
            Ok(f) => f,
            Err(e) => {
                warn!(path = %lock_path.display(), "failed to open single-instance lock file: {e}");
                return SingleInstanceAcquire::Acquired(SingleInstanceGuard::noop());
            }
        };
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            let _ = file.set_len(0);
            let _ = writeln!(file, "{}", std::process::id());
            return SingleInstanceAcquire::Acquired(SingleInstanceGuard {
                _lock_file: Some(file),
            });
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock
            || err.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            return SingleInstanceAcquire::AlreadyRunning;
        }
        warn!(path = %lock_path.display(), "flock failed; continuing with HTTP/TCP fallback: {err}");
        SingleInstanceAcquire::Acquired(SingleInstanceGuard::noop())
    }

    #[cfg(not(any(target_os = "windows", unix)))]
    {
        let _ = state_dir;
        SingleInstanceAcquire::Acquired(SingleInstanceGuard::noop())
    }
}

/// Configures Windows console attachment for a `#![windows_subsystem = "windows"]` dual GUI/CLI binary:
/// - Pure GUI / background launches (`app`, double-click, autostart, `viewer`, watchdog, VDD install)
///   NEVER create a CMD or Windows 11 Windows Terminal window.
/// - CLI subcommands invoked from an existing interactive terminal (`wants_console = true`) attach
///   cleanly to the caller's console via `AttachConsole(ATTACH_PARENT_PROCESS)` unless stdio is
///   already inherited via pipes / SSH / file redirection.
pub fn init_console_for_launch(wants_console: bool) {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        };

        let has_inherited_stdio = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .into_iter()
            .any(|id| GetStdHandle(id).is_ok_and(|h| !h.is_invalid() && !h.0.is_null()));
        if has_inherited_stdio {
            return;
        }
        if wants_console {
            if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
                ORPHAN_CONSOLE_HIDDEN.store(true, Ordering::Relaxed);
            }
        } else {
            ORPHAN_CONSOLE_HIDDEN.store(true, Ordering::Relaxed);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = wants_console;
    }
}

/// Returns `true` when running console-less on Windows (double-click / autostart launch,
/// meaning stderr is invisible to the user and fatal errors should show a native dialog).
pub fn is_orphan_console_hidden() -> bool {
    ORPHAN_CONSOLE_HIDDEN.load(Ordering::Relaxed)
}

/// Displays a native Win32 fatal error dialog (`MB_OK | MB_ICONERROR`) so a double-clicked
/// Windows desktop launch never exits silently on startup errors.
pub fn show_fatal_error_dialog(title: &str, message: &str) {
    #[cfg(target_os = "windows")]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
        };
        use windows_core::PCWSTR;

        let title_w = to_wide_null(title);
        let msg_w = to_wide_null(message);
        let _ = MessageBoxW(
            None,
            PCWSTR(msg_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (title, message);
    }
}

/// Opens the local unified console UI in a native frameless desktop window (`moralink-console window`)
/// on Windows, falling back to Edge/Chrome `--app` or the OS default browser.
pub fn open_console_window(url: &str, state_dir: &Path) {
    let profile_dir = state_dir.join("web-profile");
    let _ = std::fs::create_dir_all(&profile_dir);

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        if let Some(console_exe) = astmora_node_core::find_native_viewer_executable(false) {
            let mut cmd = Command::new(&console_exe);
            cmd.arg("window")
                .arg("--url")
                .arg(url)
                .arg("--state-dir")
                .arg(state_dir)
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            match cmd.spawn() {
                Ok(mut child) => {
                    let _ = std::thread::Builder::new()
                        .name("console-window-reap".into())
                        .spawn(move || {
                            let _ = child.wait();
                        });
                    info!(
                        console = %console_exe.display(),
                        %url,
                        "opened MoraLink native desktop window"
                    );
                    return;
                }
                Err(e) => {
                    warn!(
                        console = %console_exe.display(),
                        "failed to launch native desktop console window: {e}"
                    );
                }
            }
        }

        if let Some(browser) = find_windows_app_browser() {
            let mut cmd = Command::new(&browser);
            cmd.arg(format!("--app={url}"))
                .arg(format!("--user-data-dir={}", profile_dir.display()))
                .arg("--disable-extensions")
                .arg("--window-size=1320,840")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            match cmd.spawn() {
                Ok(_) => {
                    info!(browser = %browser.display(), %url, "opened MoraLink desktop window");
                    return;
                }
                Err(e) => {
                    warn!(browser = %browser.display(), "failed to launch app browser: {e}");
                }
            }
        }
        // Fallback to OS default browser without flashing a console window.
        let _ = Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(browser) = find_macos_app_browser() {
            let mut cmd = Command::new(&browser);
            cmd.arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--disable-extensions")
                .arg(format!("--app={url}"))
                .arg(format!("--user-data-dir={}", profile_dir.display()))
                .arg("--window-size=1280,820")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            match cmd.spawn() {
                Ok(mut child) => {
                    let _ = std::thread::Builder::new()
                        .name("console-browser-reap".into())
                        .spawn(move || {
                            let _ = child.wait();
                        });
                    info!(browser = %browser.display(), %url, "opened MoraLink desktop window");
                    return;
                }
                Err(e) => {
                    warn!(browser = %browser.display(), "failed to launch macOS app browser: {e}");
                }
            }
        }
        if let Ok(mut child) = Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = std::thread::Builder::new()
                .name("console-open-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        for bin in [
            "microsoft-edge",
            "google-chrome",
            "chromium",
            "chromium-browser",
            "brave-browser",
        ] {
            if let Some(path) = find_in_path(bin) {
                let mut cmd = Command::new(&path);
                cmd.arg("--password-store=basic")
                    .arg("--no-first-run")
                    .arg("--no-default-browser-check");
                if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
                    cmd.arg("--ozone-platform=wayland");
                }
                cmd.arg(format!("--app={url}"))
                    .arg(format!("--user-data-dir={}", profile_dir.display()))
                    .arg("--disable-extensions")
                    .arg("--class=ai.astmora.moralink")
                    .arg("--window-size=1280,820")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if let Ok(mut child) = cmd.spawn() {
                    let _ = std::thread::Builder::new()
                        .name("console-browser-reap".into())
                        .spawn(move || {
                            let _ = child.wait();
                        });
                    info!(browser = %path.display(), %url, "opened MoraLink desktop window");
                    return;
                }
            }
        }
        if let Ok(mut child) = Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            let _ = std::thread::Builder::new()
                .name("console-xdg-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}

/// Requests all running native MoraLink desktop console windows (`MoraLinkDesktopWindow`) to close.
pub fn close_console_window() {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, PostMessageW, WM_CLOSE};
        use windows_core::PCWSTR;

        let class_w = to_wide_null("MoraLinkDesktopWindow");
        let mut prev: Option<HWND> = None;
        for _ in 0..32 {
            let Ok(hwnd) = (unsafe {
                FindWindowExW(None, prev, PCWSTR(class_w.as_ptr()), PCWSTR::null())
            }) else {
                break;
            };
            if hwnd.0.is_null() {
                break;
            }
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            prev = Some(hwnd);
        }
    }
}

/// Checks if OS login autostart is currently enabled.
pub fn query_autostart() -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    {
        win_reg_query_autostart()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Ok(linux_autostart_file().is_some_and(|p| p.is_file()))
    }
    #[cfg(target_os = "macos")]
    {
        Ok(macos_launch_agent_file().is_some_and(|p| p.is_file()))
    }
}

/// Enables or disables OS login autostart (starts silently in tray/background).
pub fn set_autostart(enable: bool) -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    {
        win_reg_set_autostart(enable)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(path) = linux_autostart_file() else {
            return Err("无法定位 ~/.config/autostart 目录".into());
        };
        if !enable {
            let _ = std::fs::remove_file(&path);
            return Ok(false);
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let desktop = format!(
            "[Desktop Entry]\nType=Application\nName=MoraLink\nComment=MoraLink Unified Console & Node\nExec=\"{}\" app --no-open\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
            exe.display()
        );
        std::fs::write(&path, desktop).map_err(|e| e.to_string())?;
        Ok(true)
    }
    #[cfg(target_os = "macos")]
    {
        let Some(path) = macos_launch_agent_file() else {
            return Err("无法定位 ~/Library/LaunchAgents 目录".into());
        };
        if !enable {
            if path.is_file() {
                let _ = Command::new("launchctl")
                    .args(["unload", "-w"])
                    .arg(&path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            if let Err(e) = std::fs::remove_file(&path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(format!("移除 LaunchAgent 失败: {e}"));
            }
            return Ok(false);
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let plist = render_macos_launch_agent_plist(&exe);
        std::fs::write(&path, plist).map_err(|e| format!("写入 LaunchAgent 失败: {e}"))?;
        Ok(true)
    }
}

#[cfg(target_os = "macos")]
fn find_macos_app_browser() -> Option<PathBuf> {
    const REL_PATHS: [&str; 4] = [
        "Google Chrome.app/Contents/MacOS/Google Chrome",
        "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "Brave Browser.app/Contents/MacOS/Brave Browser",
        "Chromium.app/Contents/MacOS/Chromium",
    ];
    let mut bases = vec![PathBuf::from("/Applications")];
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        bases.push(PathBuf::from(home).join("Applications"));
    }
    for base in bases {
        for rel in REL_PATHS {
            let cand = base.join(rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn macos_launch_agent_file() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("LaunchAgents")
                .join("ai.astmora.moralink.plist")
        })
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn render_macos_launch_agent_plist(exe: &Path) -> String {
    let exe_escaped = xml_escape(&exe.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>ai.astmora.moralink</string>
  <key>ProgramArguments</key>
  <array>
    <string>{exe_escaped}</string>
    <string>app</string>
    <string>--no-open</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
</dict>
</plist>
"#
    )
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_autostart_file() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("autostart").join("moralink.desktop"));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join("autostart").join("moralink.desktop"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Handle to the native OS System Tray thread allowing clean `WM_CLOSE` + thread join on shutdown
/// (eliminating lingering ghost tray icons in Windows Explorer after exit or self-update).
pub struct TrayHandle {
    #[cfg(target_os = "windows")]
    hwnd: Arc<AtomicIsize>,
    #[cfg(target_os = "windows")]
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TrayHandle {
    pub fn noop() -> Self {
        Self {
            #[cfg(target_os = "windows")]
            hwnd: Arc::new(AtomicIsize::new(0)),
            #[cfg(target_os = "windows")]
            thread: None,
        }
    }

    /// Signals the tray message loop to close (`WM_CLOSE`) and joins the tray OS thread so
    /// `Shell_NotifyIconW(NIM_DELETE)` completes before the process terminates.
    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

            // Briefly wait for CreateWindowExW if shutdown fired immediately after spawn.
            for _ in 0..20 {
                if self.hwnd.load(Ordering::Acquire) != 0 {
                    break;
                }
                if self.thread.as_ref().is_none_or(|t| t.is_finished()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let raw = self.hwnd.swap(0, Ordering::AcqRel);
            if raw != 0 {
                unsafe {
                    let hwnd = HWND(raw as *mut std::ffi::c_void);
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.close_inner();
    }
}

/// Spawns the native OS System Tray thread (Windows only; no-op on Linux/macOS).
pub fn spawn_system_tray(
    state: Arc<UnifiedDesktopState>,
    rt_handle: tokio::runtime::Handle,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> TrayHandle {
    #[cfg(target_os = "windows")]
    {
        let hwnd = Arc::new(AtomicIsize::new(0));
        let hwnd_c = hwnd.clone();
        match std::thread::Builder::new()
            .name("moralink-win-tray".into())
            .spawn(move || {
                win_tray::run_tray_loop(state, rt_handle, shutdown_tx, shutdown_rx, hwnd_c);
            }) {
            Ok(thread) => TrayHandle {
                hwnd,
                thread: Some(thread),
            },
            Err(e) => {
                warn!("failed to spawn Windows tray thread: {e}");
                TrayHandle::noop()
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (state, rt_handle, shutdown_tx, shutdown_rx);
        TrayHandle::noop()
    }
}

#[cfg(target_os = "windows")]
fn find_windows_app_browser() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for env_key in ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(env_key) {
            let b = PathBuf::from(base);
            candidates.push(b.join(r"Microsoft\Edge\Application\msedge.exe"));
            candidates.push(b.join(r"Google\Chrome\Application\chrome.exe"));
            candidates.push(b.join(r"BraveSoftware\Brave-Browser\Application\brave.exe"));
        }
    }
    for c in candidates {
        if c.is_file() {
            return Some(c);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for exe in ["msedge.exe", "chrome.exe", "brave.exe"] {
            for dir in std::env::split_paths(&paths) {
                let cand = dir.join(exe);
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
fn win_reg_query_autostart() -> Result<bool, String> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows_core::PCWSTR;

    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = to_wide_null("MoraLink");
    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        );
        if status != ERROR_SUCCESS {
            return Ok(false);
        }
        let mut size = 0u32;
        let q = RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        Ok(q == ERROR_SUCCESS && size > 0)
    }
}

#[cfg(target_os = "windows")]
fn win_reg_set_autostart(enable: bool) -> Result<bool, String> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegDeleteValueW, RegSetValueExW,
    };
    use windows_core::PCWSTR;

    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = to_wide_null("MoraLink");
    unsafe {
        let mut hkey = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        );
        if status != ERROR_SUCCESS {
            return Err(format!("打开 Windows 注册表失败: {status:?}"));
        }
        if !enable {
            let del = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            let _ = RegCloseKey(hkey);
            if del == ERROR_SUCCESS || del == ERROR_FILE_NOT_FOUND {
                return Ok(false);
            }
            return Err(format!("移除开机自启项失败: {del:?}"));
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cmd_str = format!("\"{}\" app --no-open", exe.display());
        let wide = to_wide_null(&cmd_str);
        let bytes =
            std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * std::mem::size_of::<u16>());
        let set = RegSetValueExW(hkey, PCWSTR(value_name.as_ptr()), Some(0), REG_SZ, Some(bytes));
        let _ = RegCloseKey(hkey);
        if set != ERROR_SUCCESS {
            return Err(format!("写入开机自启注册表失败: {set:?}"));
        }
        Ok(true)
    }
}

/// Pure helper: appends `dir` to a `;`-separated Windows `PATH` value if not already present
/// (case-insensitive, ignoring trailing `\` or `/`). Returns `None` when no update is needed.
#[cfg(any(windows, test))]
pub(crate) fn merge_windows_user_path(existing: &str, dir: &str) -> Option<String> {
    let clean_dir = dir.trim().trim_end_matches(['\\', '/']);
    if clean_dir.is_empty() {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for raw in existing.split(';') {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = trimmed.trim_end_matches(['\\', '/']);
        if norm.eq_ignore_ascii_case(clean_dir) {
            return None;
        }
        parts.push(trimmed);
    }
    parts.push(clean_dir);
    Some(parts.join(";"))
}

/// Ensures the directory containing the sibling console CLI (`linkctl.exe`) is registered in
/// `HKCU\Environment\Path` on Windows and broadcasts `WM_SETTINGCHANGE`, so terminals and AI
/// Agents can invoke `linkctl` directly without manual PATH setup.
pub fn ensure_cli_dir_on_user_path() {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, LPARAM, WPARAM};
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ,
            REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
            RegQueryValueExW, RegSetValueExW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
        };
        use windows_core::PCWSTR;

        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(dir) = exe.parent() else {
            return;
        };
        if !dir.join("linkctl.exe").is_file() {
            return;
        }
        let dir_str = dir.to_string_lossy();
        let subkey = to_wide_null("Environment");
        let value_name = to_wide_null("Path");

        unsafe {
            let mut hkey = HKEY::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey.as_ptr()),
                Some(0),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            ) != ERROR_SUCCESS
            {
                return;
            }

            let mut val_type = REG_EXPAND_SZ;
            let mut byte_len = 0u32;
            let q1 = RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                Some(&mut val_type),
                None,
                Some(&mut byte_len),
            );
            let existing = if q1 == ERROR_SUCCESS && byte_len > 0 {
                let u16_len = (byte_len as usize).div_ceil(2);
                let mut buf = vec![0u16; u16_len];
                let mut out_len = (buf.len() * 2) as u32;
                if RegQueryValueExW(
                    hkey,
                    PCWSTR(value_name.as_ptr()),
                    None,
                    Some(&mut val_type),
                    Some(buf.as_mut_ptr() as *mut u8),
                    Some(&mut out_len),
                ) == ERROR_SUCCESS
                {
                    let used = ((out_len as usize) / 2).min(buf.len());
                    let slice = &buf[..used];
                    let trimmed = slice
                        .iter()
                        .position(|&c| c == 0)
                        .map_or(slice, |n| &slice[..n]);
                    String::from_utf16_lossy(trimmed)
                } else {
                    let _ = RegCloseKey(hkey);
                    return;
                }
            } else if q1 == ERROR_FILE_NOT_FOUND {
                val_type = REG_EXPAND_SZ;
                String::new()
            } else {
                let _ = RegCloseKey(hkey);
                return;
            };

            let Some(updated) = merge_windows_user_path(&existing, &dir_str) else {
                let _ = RegCloseKey(hkey);
                return;
            };

            let write_type: REG_VALUE_TYPE = if val_type == REG_SZ { REG_SZ } else { REG_EXPAND_SZ };
            let wide = to_wide_null(&updated);
            let bytes = std::slice::from_raw_parts(
                wide.as_ptr() as *const u8,
                wide.len() * std::mem::size_of::<u16>(),
            );
            let ok = RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                Some(0),
                write_type,
                Some(bytes),
            ) == ERROR_SUCCESS;
            let _ = RegCloseKey(hkey);

            if ok {
                let env_w = to_wide_null("Environment");
                let _ = SendMessageTimeoutW(
                    HWND_BROADCAST,
                    WM_SETTINGCHANGE,
                    WPARAM(0),
                    LPARAM(env_w.as_ptr() as isize),
                    SMTO_ABORTIFHUNG,
                    500,
                    None,
                );
                tracing::info!(dir = %dir_str, "registered MoraLink CLI directory in Windows User PATH");
            }
        }
    }
}

#[cfg(test)]
mod win_path_tests {
    use super::merge_windows_user_path;

    #[test]
    fn merge_windows_user_path_dedups_case_insensitively_and_trims_slashes() {
        assert_eq!(
            merge_windows_user_path("", r"C:\Users\Might\AppData\Local\MoraLink\"),
            Some(r"C:\Users\Might\AppData\Local\MoraLink".to_string())
        );
        assert_eq!(
            merge_windows_user_path(
                r"C:\Tools;C:\Users\Might\AppData\Local\moralink\",
                r"C:\Users\Might\AppData\Local\MoraLink"
            ),
            None
        );
        assert_eq!(
            merge_windows_user_path(
                r"C:\Tools;;%USERPROFILE%\.cargo\bin;",
                r"C:\Users\Might\AppData\Local\MoraLink"
            ),
            Some(r"C:\Tools;%USERPROFILE%\.cargo\bin;C:\Users\Might\AppData\Local\MoraLink".to_string())
        );
    }
}

#[cfg(target_os = "windows")]
mod win_tray {
    use super::{open_console_window, set_autostart, to_wide_null};
    use crate::approval_native::{
        ApprovalQueueStore, resolve_approval_http, spawn_desktop_approval_watcher,
    };
    use astmora_node_core::UnifiedDesktopState;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tracing::warn;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
        DwmSetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen,
        CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS,
        DT_LEFT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint,
        FF_DONTCARE, FillRect, GetDC, GetDeviceCaps, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
        LOGPIXELSX, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SelectObject,
        SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_SELECTED};
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::Shell::{
        NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_WARNING, NIM_ADD,
        NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, BS_OWNERDRAW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
        DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, ES_AUTOVSCROLL,
        ES_MULTILINE, ES_READONLY, GetClientRect, GetCursorPos, GetMessageW, GetSystemMetrics,
        GetWindowTextLengthW, GetWindowTextW, HICON, HMENU, HWND_TOPMOST, IDYES, IMAGE_ICON,
        IsWindowVisible, KillTimer, LR_DEFAULTCOLOR, LR_DEFAULTSIZE, LoadImageW,
        MB_ICONINFORMATION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MF_CHECKED, MF_GRAYED,
        MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MessageBoxW, PostMessageW, PostQuitMessage,
        RegisterClassW, RegisterWindowMessageW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_RESTORE,
        SW_SHOW, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageW, SetForegroundWindow,
        SetMenuDefaultItem, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, TPM_BOTTOMALIGN,
        TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE,
        WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLOREDIT,
        WM_CTLCOLORSTATIC, WM_DESTROY, WM_DRAWITEM, WM_ERASEBKGND, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
        WM_NULL, WM_PAINT, WM_RBUTTONUP, WM_SETFONT, WM_TIMER, WNDCLASSW, WS_CAPTION, WS_CHILD,
        WS_EX_APPWINDOW, WS_EX_TOPMOST, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_OVERLAPPEDWINDOW,
        WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
    };
    use windows_core::PCWSTR;

    const WM_TRAYICON: u32 = WM_APP + 1;
    const WM_TRAY_BALLOON: u32 = WM_APP + 2;
    const WM_TRAY_APPROVALS: u32 = WM_APP + 3;
    const NIN_BALLOONUSERCLICK_EVENT: u32 = 0x0405;
    const TRAY_UID: u32 = 1;
    const TIMER_ID: usize = 1;
    const APPR_TIMER_ID: usize = 2;

    const ID_OPEN: usize = 1001;
    const ID_STATUS: usize = 1002;
    const ID_COPY_VIP: usize = 1003;
    const ID_AUTOSTART: usize = 1004;
    const ID_EXIT: usize = 1005;
    const ID_CHECK_UPDATE: usize = 1006;
    const ID_SHOW_APPROVALS: usize = 1007;
    const ID_TOGGLE_NATIVE_APPROVAL: usize = 1008;

    const ID_APPR_PREV: usize = 2001;
    const ID_APPR_NEXT: usize = 2002;
    const ID_APPR_ALLOW_ONCE: usize = 2003;
    const ID_APPR_ALLOW_24H: usize = 2004;
    const ID_APPR_DENY: usize = 2005;
    const ID_APPR_DENY_ALL: usize = 2006;
    const ID_APPR_OPEN_WEB: usize = 2007;

    #[derive(Clone, Default)]
    struct ApprovalViewModel {
        risk_level: String,
        asset_name: String,
        driver_kind: String,
        mode_badge: String,
        waiters_count: usize,
        command_summary: String,
        risk_detail: String,
        recommendation: String,
        trigger_reason: String,
        remaining_secs: i64,
        progress_pct: f32,
        idx: usize,
        total: usize,
    }

    struct ApprovalDialogUi {
        hwnd: HWND,
        dpi: i32,
        hfont_title: HFONT,
        hfont_bold: HFONT,
        hfont_ui: HFONT,
        hfont_small: HFONT,
        hfont_mono: HFONT,
        hbrush_bg: HBRUSH,
        hbrush_term: HBRUSH,
        edt_cmd: HWND,
        btn_prev: HWND,
        btn_next: HWND,
        btn_allow_once: HWND,
        btn_allow_24h: HWND,
        btn_deny: HWND,
        btn_deny_all: HWND,
        #[allow(dead_code)]
        btn_open_web: HWND,
        last_cmd_text: String,
        last_border_rgb: u32,
        vm: ApprovalViewModel,
        active_idx: usize,
        busy: bool,
    }

    struct TrayCtx {
        state: Arc<UnifiedDesktopState>,
        rt_handle: tokio::runtime::Handle,
        shutdown_tx: tokio::sync::watch::Sender<bool>,
        shutdown_rx: tokio::sync::watch::Receiver<bool>,
        tray_hwnd: HWND,
        hicon: HICON,
        taskbar_created_msg: u32,
        last_tip: String,
        last_open_at: Option<std::time::Instant>,
        last_notified_update_code: Arc<AtomicU32>,
        tray_update_busy: Arc<AtomicBool>,
        pending_balloon: Arc<Mutex<VecDeque<(String, String, bool)>>>,
        approval_queue: ApprovalQueueStore,
        native_approval_enabled: bool,
        approval_dlg: Option<ApprovalDialogUi>,
    }

    thread_local! {
        static TRAY_CTX: RefCell<Option<TrayCtx>> = const { RefCell::new(None) };
    }

    pub fn run_tray_loop(
        state: Arc<UnifiedDesktopState>,
        rt_handle: tokio::runtime::Handle,
        shutdown_tx: tokio::sync::watch::Sender<bool>,
        shutdown_rx: tokio::sync::watch::Receiver<bool>,
        hwnd_slot: Arc<AtomicIsize>,
    ) {
        unsafe {
            let Ok(hinstance) = GetModuleHandleW(None) else {
                return;
            };
            let class_name = to_wide_null("MoraLinkTrayWindowClass");
            let window_title = to_wide_null("MoraLink");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let taskbar_msg = RegisterWindowMessageW(PCWSTR(to_wide_null("TaskbarCreated").as_ptr()));
            let hicon = create_moralink_icon();
            let approval_queue = ApprovalQueueStore::new();
            let initial_tip = format_tooltip(&state, 0);
            let already_shutting_down = *shutdown_rx.borrow();
            let watcher_state = state.clone();
            let watcher_rt = rt_handle.clone();
            let watcher_shutdown = shutdown_rx.clone();
            let watcher_queue = approval_queue.clone();

            TRAY_CTX.with(|cell| {
                *cell.borrow_mut() = Some(TrayCtx {
                    state,
                    rt_handle,
                    shutdown_tx,
                    shutdown_rx,
                    tray_hwnd: HWND::default(),
                    hicon,
                    taskbar_created_msg: taskbar_msg,
                    last_tip: initial_tip.clone(),
                    last_open_at: None,
                    last_notified_update_code: Arc::new(AtomicU32::new(0)),
                    tray_update_busy: Arc::new(AtomicBool::new(false)),
                    pending_balloon: Arc::new(Mutex::new(VecDeque::new())),
                    approval_queue,
                    native_approval_enabled: true,
                    approval_dlg: None,
                });
            });

            let Ok(hwnd) = CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(window_title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance.into()),
                None,
            ) else {
                warn!("CreateWindowExW failed for Windows tray");
                TRAY_CTX.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                if !hicon.0.is_null() {
                    let _ = DestroyIcon(hicon);
                }
                return;
            };

            TRAY_CTX.with(|cell| {
                if let Some(ctx) = cell.borrow_mut().as_mut() {
                    ctx.tray_hwnd = hwnd;
                }
            });

            hwnd_slot.store(hwnd.0 as isize, Ordering::Release);
            if already_shutting_down {
                hwnd_slot.store(0, Ordering::Release);
                let _ = DestroyWindow(hwnd);
                if !hicon.0.is_null() {
                    let _ = DestroyIcon(hicon);
                }
                TRAY_CTX.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                return;
            }

            add_tray_icon(hwnd, hicon, &initial_tip);
            let _ = SetTimer(Some(hwnd), TIMER_ID, 2500, None);

            // Start persistent background `/ws/v1/ops/approvals` watcher tied to this tray HWND.
            let tray_hwnd_raw = hwnd.0 as isize;
            let _guard = watcher_rt.enter();
            spawn_desktop_approval_watcher(
                watcher_state,
                watcher_queue,
                watcher_shutdown,
                Arc::new(move |has_new| {
                    let h = HWND(tray_hwnd_raw as *mut std::ffi::c_void);
                    let _ = PostMessageW(
                        Some(h),
                        WM_TRAY_APPROVALS,
                        WPARAM(if has_new { 1 } else { 0 }),
                        LPARAM(0),
                    );
                }),
            );
            drop(_guard);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            hwnd_slot.store(0, Ordering::Release);
            let _ = KillTimer(Some(hwnd), TIMER_ID);
            remove_tray_icon(hwnd);
            TRAY_CTX.with(|cell| {
                if let Some(mut ctx) = cell.borrow_mut().take()
                    && let Some(dlg) = ctx.approval_dlg.take()
                {
                    let _ = KillTimer(Some(dlg.hwnd), APPR_TIMER_ID);
                    let _ = DestroyWindow(dlg.hwnd);
                    for f in [
                        dlg.hfont_title,
                        dlg.hfont_bold,
                        dlg.hfont_ui,
                        dlg.hfont_small,
                        dlg.hfont_mono,
                    ] {
                        if !f.0.is_null() {
                            let _ = DeleteObject(HGDIOBJ(f.0));
                        }
                    }
                    for b in [dlg.hbrush_bg, dlg.hbrush_term] {
                        if !b.0.is_null() {
                            let _ = DeleteObject(HGDIOBJ(b.0));
                        }
                    }
                }
            });
            if !hicon.0.is_null() {
                let _ = DestroyIcon(hicon);
            }
        }
    }

    fn format_tooltip(state: &UnifiedDesktopState, pending_approvals: usize) -> String {
        let snap = state.status_snapshot_light();
        let base = if snap.node_running {
            match snap.virtual_ip.as_deref() {
                Some(vip) => format!("MoraLink · 在线 ({vip})"),
                None => format!("MoraLink · 在线 ({})", snap.node_name),
            }
        } else if snap.node_connecting {
            format!("MoraLink · 节点重连中 ({})", snap.node_name)
        } else if snap.joined {
            "MoraLink · 节点已暂停（仅主控）".into()
        } else if snap.has_access_key {
            "MoraLink · 已登录主控台（未入网）".into()
        } else {
            "MoraLink 一体化客户端 · 点击打开控制台".into()
        };
        if pending_approvals > 0 {
            format!("⚠ 待审核 ({pending_approvals} 条) · {base}")
        } else if let Some(ver) = snap.update_available_version.as_deref() {
            format!("{base} · 有新版本 v{ver}")
        } else {
            base
        }
    }

    unsafe fn show_tray_balloon_level(
        hwnd: HWND,
        hicon: HICON,
        tip: &str,
        title: &str,
        body: &str,
        flags: windows::Win32::UI::Shell::NOTIFY_ICON_INFOTIP_FLAGS,
    ) {
        let mut nid = unsafe { fill_nid(hwnd, hicon, tip) };
        nid.uFlags |= NIF_INFO;
        nid.dwInfoFlags = flags;
        for (i, ch) in title.encode_utf16().take(63).enumerate() {
            nid.szInfoTitle[i] = ch;
        }
        for (i, ch) in body.encode_utf16().take(255).enumerate() {
            nid.szInfo[i] = ch;
        }
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    unsafe fn show_tray_balloon(
        hwnd: HWND,
        hicon: HICON,
        tip: &str,
        title: &str,
        body: &str,
        is_error: bool,
    ) {
        unsafe {
            show_tray_balloon_level(
                hwnd,
                hicon,
                tip,
                title,
                body,
                if is_error { NIIF_ERROR } else { NIIF_INFO },
            );
        }
    }

    fn post_tray_balloon(
        hwnd_raw: isize,
        pending: &Arc<Mutex<VecDeque<(String, String, bool)>>>,
        title: impl Into<String>,
        body: impl Into<String>,
        is_error: bool,
    ) {
        if let Ok(mut g) = pending.lock() {
            while g.len() >= 16 {
                g.pop_front();
            }
            g.push_back((title.into(), body.into(), is_error));
        }
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
            let _ = PostMessageW(Some(hwnd), WM_TRAY_BALLOON, WPARAM(0), LPARAM(0));
        }
    }

    fn trigger_tray_update_check(
        hwnd: HWND,
        state: Arc<UnifiedDesktopState>,
        rt_handle: tokio::runtime::Handle,
        busy: Arc<AtomicBool>,
        last_notified_code: Arc<AtomicU32>,
        pending_balloon: Arc<Mutex<VecDeque<(String, String, bool)>>>,
    ) {
        let hwnd_raw = hwnd.0 as isize;
        if state.updater.is_in_flight()
            || busy
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
        {
            post_tray_balloon(
                hwnd_raw,
                &pending_balloon,
                "MoraLink 更新进行中",
                "正在检查或安装更新，请稍候…",
                false,
            );
            return;
        }
        let _ = std::thread::Builder::new()
            .name("moralink-tray-update".into())
            .spawn(move || {
                struct ResetBusy(Arc<AtomicBool>);
                impl Drop for ResetBusy {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::SeqCst);
                    }
                }
                let _reset = ResetBusy(busy);

                let check_res = rt_handle.block_on(state.updater.check_now(None, false));
                match check_res {
                    Ok(snap) => {
                        if let Some(latest) = snap.latest.as_ref().filter(|m| m.has_update) {
                            // Suppress duplicate WM_TIMER discovery balloon for this build.
                            last_notified_code.fetch_max(latest.version_code, Ordering::AcqRel);
                            if state.updater.is_in_flight() {
                                post_tray_balloon(
                                    hwnd_raw,
                                    &pending_balloon,
                                    "MoraLink 更新进行中",
                                    "更新已在后台或控制台中启动，请稍候…",
                                    false,
                                );
                                return;
                            }
                            let notes = if latest.notes.trim().is_empty() {
                                "包含稳定性与体验优化。".to_string()
                            } else {
                                latest.notes.trim().chars().take(480).collect()
                            };
                            let prompt = format!(
                                "发现新版本 MoraLink v{} (Build {})\n当前版本：v{} (Build {})\n\n更新内容：\n{}\n\n是否立即下载校验并自动安装更新？",
                                latest.version_name,
                                latest.version_code,
                                snap.current_version_name,
                                snap.current_version_code,
                                notes
                            );
                            let title_w = to_wide_null("MoraLink 应用更新");
                            let msg_w = to_wide_null(&prompt);
                            let choice = unsafe {
                                MessageBoxW(
                                    None,
                                    PCWSTR(msg_w.as_ptr()),
                                    PCWSTR(title_w.as_ptr()),
                                    MB_YESNO
                                        | MB_ICONINFORMATION
                                        | MB_SETFOREGROUND
                                        | MB_TOPMOST,
                                )
                            };
                            if choice == IDYES {
                                if state.updater.is_in_flight() {
                                    post_tray_balloon(
                                        hwnd_raw,
                                        &pending_balloon,
                                        "MoraLink 更新进行中",
                                        "更新已在后台或控制台中启动，请稍候…",
                                        false,
                                    );
                                    return;
                                }
                                post_tray_balloon(
                                    hwnd_raw,
                                    &pending_balloon,
                                    "MoraLink 正在更新",
                                    format!(
                                        "正在后台下载并校验 v{}，完成后将自动安装并重启…",
                                        latest.version_name
                                    ),
                                    false,
                                );
                                match rt_handle.block_on(state.updater.run_apply_pipeline(false)) {
                                    Ok(applied) => {
                                        post_tray_balloon(
                                            hwnd_raw,
                                            &pending_balloon,
                                            "MoraLink 更新就绪",
                                            format!(
                                                "v{} 校验通过，正在自动安装并重启应用…",
                                                applied.version_name
                                            ),
                                            false,
                                        );
                                    }
                                    Err(err) => {
                                        post_tray_balloon(
                                            hwnd_raw,
                                            &pending_balloon,
                                            "MoraLink 更新失败",
                                            err,
                                            true,
                                        );
                                    }
                                }
                            }
                        } else {
                            post_tray_balloon(
                                hwnd_raw,
                                &pending_balloon,
                                "MoraLink 已是最新版本",
                                format!(
                                    "当前版本 v{} (Build {}) 已是最新。",
                                    snap.current_version_name, snap.current_version_code
                                ),
                                false,
                            );
                        }
                    }
                    Err(err) => {
                        post_tray_balloon(hwnd_raw, &pending_balloon, "检查更新失败", err, true);
                    }
                }
            });
    }

    unsafe fn fill_nid(hwnd: HWND, hicon: HICON, tip: &str) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: hicon,
            ..Default::default()
        };
        let wide: Vec<u16> = tip.encode_utf16().take(127).collect();
        for (i, ch) in wide.into_iter().enumerate() {
            nid.szTip[i] = ch;
        }
        nid
    }

    unsafe fn add_tray_icon(hwnd: HWND, hicon: HICON, tip: &str) {
        let nid = unsafe { fill_nid(hwnd, hicon, tip) };
        let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
    }

    unsafe fn modify_tray_icon(hwnd: HWND, hicon: HICON, tip: &str) {
        let nid = unsafe { fill_nid(hwnd, hicon, tip) };
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    unsafe fn remove_tray_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
    }

    /// Loads the embedded canonical MoraLink brand icon (resource ID `1`), falling back to
    /// decoding the 32x32 entry from the bundled `assets/moralink.ico` when built without `.res`.
    unsafe fn create_moralink_icon() -> HICON {
        if let Ok(hinstance) = unsafe { GetModuleHandleW(None) }
            && let Ok(handle) = unsafe {
                LoadImageW(
                    Some(hinstance.into()),
                    PCWSTR(1 as *const u16),
                    IMAGE_ICON,
                    0,
                    0,
                    LR_DEFAULTSIZE | LR_DEFAULTCOLOR,
                )
            }
            && !handle.0.is_null()
        {
            return HICON(handle.0);
        }

        const MORALINK_ICO: &[u8] = include_bytes!("../../../assets/moralink.ico");
        if MORALINK_ICO.len() < 6 {
            return HICON::default();
        }
        let count = u16::from_le_bytes([MORALINK_ICO[4], MORALINK_ICO[5]]) as usize;
        let mut best: Option<(i32, &[u8])> = None;
        for idx in 0..count {
            let dir_off = 6 + idx * 16;
            if dir_off + 16 > MORALINK_ICO.len() {
                break;
            }
            let w = if MORALINK_ICO[dir_off] == 0 {
                256
            } else {
                MORALINK_ICO[dir_off] as i32
            };
            let size = u32::from_le_bytes([
                MORALINK_ICO[dir_off + 8],
                MORALINK_ICO[dir_off + 9],
                MORALINK_ICO[dir_off + 10],
                MORALINK_ICO[dir_off + 11],
            ]) as usize;
            let off = u32::from_le_bytes([
                MORALINK_ICO[dir_off + 12],
                MORALINK_ICO[dir_off + 13],
                MORALINK_ICO[dir_off + 14],
                MORALINK_ICO[dir_off + 15],
            ]) as usize;
            let Some(end) = off.checked_add(size) else {
                continue;
            };
            if end > MORALINK_ICO.len() || size == 0 {
                continue;
            }
            let slice = &MORALINK_ICO[off..end];
            if w == 32 {
                best = Some((w, slice));
                break;
            }
            if best.is_none() || (w <= 64 && best.is_some_and(|(bw, _)| (w - 32).abs() < (bw - 32).abs())) {
                best = Some((w, slice));
            }
        }
        if let Some((dim, entry_bytes)) = best
            && let Ok(hicon) = unsafe {
                CreateIconFromResourceEx(entry_bytes, true, 0x0003_0000, dim, dim, LR_DEFAULTCOLOR)
            }
        {
            return hicon;
        }
        HICON::default()
    }

    unsafe fn copy_text_to_clipboard(hwnd: HWND, text: &str) {
        const CF_UNICODETEXT: u32 = 13;
        let wide = to_wide_null(text);
        let bytes = wide.len() * std::mem::size_of::<u16>();
        if unsafe { OpenClipboard(Some(hwnd)) }.is_err() {
            return;
        }
        let _ = unsafe { EmptyClipboard() };
        if let Ok(hmem) = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) } {
            let ptr = unsafe { GlobalLock(hmem) } as *mut u16;
            if !ptr.is_null() {
                unsafe {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(
                        CF_UNICODETEXT,
                        Some(windows::Win32::Foundation::HANDLE(hmem.0)),
                    );
                }
            }
        }
        let _ = unsafe { CloseClipboard() };
    }

    fn normalize_crlf(s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 16);
        let mut prev_cr = false;
        for ch in s.chars() {
            if ch == '\n' && !prev_cr {
                out.push('\r');
            }
            out.push(ch);
            prev_cr = ch == '\r';
        }
        out
    }

    unsafe fn set_ctrl_text(hwnd: HWND, text: &str) {
        let wide = to_wide_null(text);
        let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(wide.as_ptr())) };
    }

    unsafe fn set_ctrl_font(hwnd: HWND, font: HFONT) {
        if !font.0.is_null() {
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }
        }
    }

    unsafe fn set_ctrl_visible(hwnd: HWND, visible: bool) {
        unsafe {
            let _ = ShowWindow(hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
        COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
    }

    fn risk_palette(level: &str) -> (&'static str, COLORREF, COLORREF, COLORREF, COLORREF) {
        // Returns (label, accent, tint_bg, tint_border, bright_text)
        match level {
            "low" => (
                "低风险 · 建议允许",
                rgb(16, 185, 129),
                rgb(12, 34, 28),
                rgb(22, 82, 62),
                rgb(52, 211, 153),
            ),
            "high" => (
                "高风险 · 谨慎/拒绝",
                rgb(239, 68, 68),
                rgb(44, 18, 22),
                rgb(112, 34, 42),
                rgb(252, 165, 165),
            ),
            "critical" => (
                "极高危 · 强烈建议拒绝",
                rgb(220, 38, 38),
                rgb(52, 15, 20),
                rgb(145, 30, 38),
                rgb(254, 202, 202),
            ),
            _ => (
                "中风险 · 请核对参数",
                rgb(245, 158, 11),
                rgb(42, 30, 12),
                rgb(110, 74, 20),
                rgb(252, 211, 77),
            ),
        }
    }

    unsafe fn paint_round_box(
        hdc: HDC,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: i32,
        fill: COLORREF,
        border: COLORREF,
    ) {
        unsafe {
            let brush = CreateSolidBrush(fill);
            let pen = CreatePen(PS_SOLID, 1, border);
            let old_b = SelectObject(hdc, HGDIOBJ(brush.0));
            let old_p = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = RoundRect(hdc, x, y, x + w, y + h, radius, radius);
            SelectObject(hdc, old_b);
            SelectObject(hdc, old_p);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
    }

    unsafe fn draw_text_line(
        hdc: HDC,
        font: HFONT,
        color: COLORREF,
        text: &str,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
    ) {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        unsafe {
            let old_f = SelectObject(hdc, HGDIOBJ(font.0));
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, color);
            DrawTextW(hdc, &mut wide, &mut rc, flags);
            SelectObject(hdc, old_f);
        }
    }

    unsafe fn measure_text_width(hdc: HDC, font: HFONT, text: &str) -> i32 {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT::default();
        unsafe {
            let old_f = SelectObject(hdc, HGDIOBJ(font.0));
            DrawTextW(hdc, &mut wide, &mut rc, DT_CALCRECT | DT_SINGLELINE);
            SelectObject(hdc, old_f);
        }
        (rc.right - rc.left).max(0)
    }

    unsafe fn create_approval_dialog_window(hicon: HICON) -> Option<ApprovalDialogUi> {
        let Ok(hinstance) = (unsafe { GetModuleHandleW(None) }) else {
            return None;
        };
        let class_name = to_wide_null("MoraLinkApprovalDarkWindowClass");
        let hbrush_bg = unsafe { CreateSolidBrush(rgb(15, 17, 23)) };
        let hbrush_term = unsafe { CreateSolidBrush(rgb(10, 12, 16)) };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(approval_wnd_proc),
            hInstance: hinstance.into(),
            hIcon: hicon,
            hbrBackground: hbrush_bg,
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = unsafe { RegisterClassW(&wc) };

        let dpi = unsafe {
            let hdc = GetDC(None);
            let d = if !hdc.0.is_null() {
                let v = GetDeviceCaps(Some(hdc), LOGPIXELSX);
                let _ = ReleaseDC(None, hdc);
                if v > 0 { v } else { 96 }
            } else {
                96
            };
            d
        };
        let sc = |px: i32| -> i32 { (px * dpi + 48) / 96 };

        let win_w = sc(660);
        let win_h = sc(512);
        let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(win_w);
        let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(win_h);
        let x = ((screen_w - win_w) / 2).max(20);
        let y = ((screen_h - win_h) / 2).max(20);

        let title = to_wide_null("MoraLink · AI 操作人工审核");
        let Ok(hwnd) = (unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_APPWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
                x,
                y,
                win_w,
                win_h,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        }) else {
            warn!("CreateWindowExW failed for native approval dialog");
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbrush_bg.0));
                let _ = DeleteObject(HGDIOBJ(hbrush_term.0));
            }
            return None;
        };

        // Enable Windows 11 Dark Title Bar + Rounded Window Corners + Accent Border via DWM.
        unsafe {
            let dark: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
            let round: u32 = 2; // DWMWCP_ROUND
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&round as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
            let initial_border: u32 = rgb(48, 56, 74).0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&initial_border as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }

        let ui_face = to_wide_null("Microsoft YaHei UI");
        let mono_face = to_wide_null("Consolas");
        let make_font = |pt: i32, weight: i32, face: &[u16]| -> HFONT {
            unsafe {
                CreateFontW(
                    -sc(pt),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                    PCWSTR(face.as_ptr()),
                )
            }
        };
        let hfont_title = make_font(16, 700, &ui_face);
        let hfont_bold = make_font(13, 600, &ui_face);
        let hfont_ui = make_font(13, 400, &ui_face);
        let hfont_small = make_font(12, 400, &ui_face);
        let hfont_mono = make_font(13, 400, &mono_face);

        let edit_cls = to_wide_null("EDIT");
        let btn_cls = to_wide_null("BUTTON");
        let empty = to_wide_null("");

        let make_ctrl = |cls: &[u16],
                         text: &[u16],
                         style: WINDOW_STYLE,
                         cx: i32,
                         cy: i32,
                         cw: i32,
                         ch: i32,
                         id: usize|
         -> HWND {
            let hmenu = if id != 0 {
                Some(HMENU(id as *mut std::ffi::c_void))
            } else {
                None
            };
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(cls.as_ptr()),
                    PCWSTR(text.as_ptr()),
                    style,
                    sc(cx),
                    sc(cy),
                    sc(cw),
                    sc(ch),
                    Some(hwnd),
                    hmenu,
                    Some(hinstance.into()),
                    None,
                )
                .unwrap_or_default()
            }
        };

        // Compact prev/next buttons in header right when multiple items are queued
        let btn_prev = make_ctrl(
            &btn_cls,
            &to_wide_null("<"),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            480,
            16,
            28,
            26,
            ID_APPR_PREV,
        );
        let btn_next = make_ctrl(
            &btn_cls,
            &to_wide_null(">"),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            512,
            16,
            28,
            26,
            ID_APPR_NEXT,
        );

        // Dark scrollable monospace command preview box (framed cleanly by WM_PAINT border)
        let edt_cmd = make_ctrl(
            &edit_cls,
            &empty,
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            26,
            274,
            592,
            122,
            0,
        );

        // Owner-drawn rounded modern action buttons (always visible, never clipped)
        let btn_deny = make_ctrl(
            &btn_cls,
            &to_wide_null("拒绝执行"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            20,
            418,
            100,
            36,
            ID_APPR_DENY,
        );
        let btn_deny_all = make_ctrl(
            &btn_cls,
            &to_wide_null("全部拒绝"),
            WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            128,
            418,
            104,
            36,
            ID_APPR_DENY_ALL,
        );
        let btn_open_web = make_ctrl(
            &btn_cls,
            &to_wide_null("控制台查看"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            246,
            418,
            96,
            36,
            ID_APPR_OPEN_WEB,
        );
        let btn_allow_24h = make_ctrl(
            &btn_cls,
            &to_wide_null("24小时免审"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            352,
            418,
            112,
            36,
            ID_APPR_ALLOW_24H,
        );
        let btn_allow_once = make_ctrl(
            &btn_cls,
            &to_wide_null("允许本次执行"),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32),
            474,
            418,
            150,
            36,
            ID_APPR_ALLOW_ONCE,
        );

        unsafe {
            set_ctrl_font(edt_cmd, hfont_mono);
            set_ctrl_font(btn_prev, hfont_bold);
            set_ctrl_font(btn_next, hfont_bold);
            set_ctrl_font(btn_deny, hfont_bold);
            set_ctrl_font(btn_deny_all, hfont_ui);
            set_ctrl_font(btn_open_web, hfont_ui);
            set_ctrl_font(btn_allow_24h, hfont_bold);
            set_ctrl_font(btn_allow_once, hfont_bold);
            let _ = SetTimer(Some(hwnd), APPR_TIMER_ID, 1000, None);
        }

        Some(ApprovalDialogUi {
            hwnd,
            dpi,
            hfont_title,
            hfont_bold,
            hfont_ui,
            hfont_small,
            hfont_mono,
            hbrush_bg,
            hbrush_term,
            edt_cmd,
            btn_prev,
            btn_next,
            btn_allow_once,
            btn_allow_24h,
            btn_deny,
            btn_deny_all,
            btn_open_web,
            last_cmd_text: String::new(),
            last_border_rgb: rgb(48, 56, 74).0,
            vm: ApprovalViewModel::default(),
            active_idx: 0,
            busy: false,
        })
    }

    /// Refreshes the single native Win11 dark topmost approval window from the live queue.
    /// Safe against Win32 re-entrancy (never holds `TRAY_CTX` across Win32 calls).
    unsafe fn sync_native_approval_dialog(bring_to_front: bool) {
        let (items, need_create, hicon, should_show) = TRAY_CTX.with(|cell| {
            let b = cell.borrow();
            let Some(ctx) = b.as_ref() else {
                return (Vec::new(), false, HICON::default(), false);
            };
            let items = ctx.approval_queue.snapshot();
            let has_dlg = ctx.approval_dlg.is_some();
            let want_show = !items.is_empty() && (bring_to_front || has_dlg);
            let need_create = !items.is_empty() && !has_dlg && bring_to_front;
            (items, need_create, ctx.hicon, want_show)
        });

        if need_create {
            if let Some(new_dlg) = unsafe { create_approval_dialog_window(hicon) } {
                TRAY_CTX.with(|cell| {
                    if let Some(ctx) = cell.borrow_mut().as_mut() {
                        ctx.approval_dlg = Some(new_dlg);
                    }
                });
            }
        }

        if items.is_empty() {
            let dlg_hwnd = TRAY_CTX.with(|cell| {
                let mut b = cell.borrow_mut();
                if let Some(ctx) = b.as_mut()
                    && let Some(dlg) = ctx.approval_dlg.as_mut()
                {
                    dlg.active_idx = 0;
                    dlg.busy = false;
                    return Some(dlg.hwnd);
                }
                None
            });
            if let Some(h) = dlg_hwnd {
                unsafe {
                    let _ = ShowWindow(h, SW_HIDE);
                }
            }
            return;
        }

        if !should_show {
            return;
        }

        let now = ApprovalQueueStore::unix_now_secs();
        let total = items.len();
        let render_info = TRAY_CTX.with(|cell| {
            let mut b = cell.borrow_mut();
            let ctx = b.as_mut()?;
            let dlg = ctx.approval_dlg.as_mut()?;
            if dlg.active_idx >= total {
                dlg.active_idx = total.saturating_sub(1);
            }
            let idx = dlg.active_idx;
            let card = &items[idx];
            let (risk_level, command_summary, risk_detail, recommendation) =
                card.effective_advisory();
            let total_secs = (card.expires_at - card.created_at).max(1) as f32;
            let remaining_secs = (card.expires_at - now).max(0);
            let progress_pct = ((remaining_secs as f32) / total_secs).clamp(0.0, 1.0);
            let mode_badge = if card.review_mode.as_deref() == Some("all") {
                "全审核模式".to_string()
            } else if card.agent_risk_flagged {
                "智能体风险提示".to_string()
            } else {
                "智能风险审核".to_string()
            };
            dlg.vm = ApprovalViewModel {
                risk_level: risk_level.clone(),
                asset_name: card.asset_name.clone(),
                driver_kind: card.driver_kind.to_ascii_uppercase(),
                mode_badge,
                waiters_count: card.waiters_count,
                command_summary,
                risk_detail,
                recommendation,
                trigger_reason: card.reason.clone(),
                remaining_secs,
                progress_pct,
                idx,
                total,
            };
            let cmd_crlf = normalize_crlf(&card.command_preview);
            let cmd_changed = cmd_crlf != dlg.last_cmd_text;
            if cmd_changed {
                dlg.last_cmd_text = cmd_crlf.clone();
            }
            let (_, accent, _, _, _) = risk_palette(&risk_level);
            let border_changed = accent.0 != dlg.last_border_rgb;
            if border_changed {
                dlg.last_border_rgb = accent.0;
            }
            let hide_24h = card.unauthorizable || card.disable_24h_grant;
            Some((
                dlg.hwnd,
                dlg.edt_cmd,
                dlg.btn_prev,
                dlg.btn_next,
                dlg.btn_allow_once,
                dlg.btn_allow_24h,
                dlg.btn_deny,
                dlg.btn_deny_all,
                idx,
                dlg.busy,
                remaining_secs,
                hide_24h,
                if cmd_changed { Some(cmd_crlf) } else { None },
                if border_changed { Some(accent.0) } else { None },
            ))
        });

        let Some((
            dlg_hwnd,
            edt_cmd,
            btn_prev,
            btn_next,
            btn_allow_once,
            btn_allow_24h,
            btn_deny,
            btn_deny_all,
            idx,
            busy,
            remaining,
            hide_24h,
            new_cmd,
            new_border,
        )) = render_info
        else {
            return;
        };

        let title_str = if total > 1 {
            format!(
                "MoraLink 人工审核 · 第 {}/{} 条 · 剩余 {}s",
                idx + 1,
                total,
                remaining
            )
        } else {
            format!("MoraLink 人工审核 · 剩余 {}s", remaining)
        };

        unsafe {
            set_ctrl_text(dlg_hwnd, &title_str);
            if let Some(cmd_str) = new_cmd {
                set_ctrl_text(edt_cmd, &cmd_str);
            }
            if let Some(border_rgb) = new_border {
                let _ = DwmSetWindowAttribute(
                    dlg_hwnd,
                    DWMWA_BORDER_COLOR,
                    (&border_rgb as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                );
            }

            set_ctrl_visible(btn_prev, total > 1);
            set_ctrl_visible(btn_next, total > 1);
            let _ = EnableWindow(btn_prev, !busy && idx > 0);
            let _ = EnableWindow(btn_next, !busy && idx + 1 < total);

            set_ctrl_visible(btn_deny_all, total > 1);
            set_ctrl_text(btn_deny_all, &format!("全部拒绝 ({total})"));
            set_ctrl_visible(btn_allow_24h, !hide_24h);

            let _ = EnableWindow(btn_deny, !busy);
            let _ = EnableWindow(btn_deny_all, !busy && total > 1);
            let _ = EnableWindow(btn_allow_24h, !busy && !hide_24h);
            let _ = EnableWindow(btn_allow_once, !busy);

            let _ = InvalidateRect(Some(dlg_hwnd), None, false);
            for b in [
                btn_prev,
                btn_next,
                btn_deny,
                btn_deny_all,
                btn_allow_24h,
                btn_allow_once,
            ] {
                let _ = InvalidateRect(Some(b), None, false);
            }

            if bring_to_front {
                let _ = ShowWindow(dlg_hwnd, SW_RESTORE);
                let _ = SetWindowPos(
                    dlg_hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                let _ = SetForegroundWindow(dlg_hwnd);
            }
        }
    }

    unsafe fn paint_approval_dialog(hwnd: HWND) {
        let snap = TRAY_CTX.with(|cell| {
            let b = cell.borrow();
            let ctx = b.as_ref()?;
            let dlg = ctx.approval_dlg.as_ref()?;
            Some((
                dlg.dpi,
                dlg.hfont_title,
                dlg.hfont_bold,
                dlg.hfont_ui,
                dlg.hfont_small,
                dlg.hbrush_bg,
                dlg.vm.clone(),
            ))
        });
        let Some((dpi, hfont_title, hfont_bold, hfont_ui, hfont_small, hbrush_bg, vm)) = snap
        else {
            return;
        };
        let sc = |px: i32| -> i32 { (px * dpi + 48) / 96 };

        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        if hdc.0.is_null() {
            return;
        }
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        let cw = client.right - client.left;

        let (risk_label, accent, tint_bg, tint_border, bright_text) =
            risk_palette(&vm.risk_level);

        unsafe {
            // 1. Dark canvas background (#0F1117)
            let _ = FillRect(hdc, &client, hbrush_bg);

            // 2. Top live countdown progress bar (4px)
            let bar_h = sc(4);
            let track_rc = RECT {
                left: 0,
                top: 0,
                right: cw,
                bottom: bar_h,
            };
            let track_b = CreateSolidBrush(rgb(30, 36, 51));
            let _ = FillRect(hdc, &track_rc, track_b);
            let _ = DeleteObject(HGDIOBJ(track_b.0));

            let fill_w = ((cw as f32) * vm.progress_pct).round().clamp(0.0, cw as f32) as i32;
            if fill_w > 0 {
                let fill_color = if vm.remaining_secs <= 10 {
                    rgb(239, 68, 68)
                } else {
                    accent
                };
                let fill_rc = RECT {
                    left: 0,
                    top: 0,
                    right: fill_w,
                    bottom: bar_h,
                };
                let fill_b = CreateSolidBrush(fill_color);
                let _ = FillRect(hdc, &fill_rc, fill_b);
                let _ = DeleteObject(HGDIOBJ(fill_b.0));
            }

            // 3. Header row: status dot + Title + Countdown badge (+ queue counter)
            let dot_r = sc(9);
            paint_round_box(hdc, sc(20), sc(24), dot_r, dot_r, dot_r, accent, accent);
            draw_text_line(
                hdc,
                hfont_title,
                rgb(249, 250, 251),
                "AI Skill 操作人工审核",
                sc(36),
                sc(18),
                sc(280),
                sc(24),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            if vm.total > 1 {
                let q_txt = format!("第 {}/{} 条", vm.idx + 1, vm.total);
                draw_text_line(
                    hdc,
                    hfont_bold,
                    rgb(251, 191, 36),
                    &q_txt,
                    sc(390),
                    sc(18),
                    sc(84),
                    sc(24),
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }

            let time_txt = format!("剩余 {}s", vm.remaining_secs);
            let (t_bg, t_bd, t_fg) = if vm.remaining_secs <= 10 {
                (rgb(54, 18, 24), rgb(153, 27, 27), rgb(252, 165, 165))
            } else {
                (rgb(25, 31, 44), rgb(46, 55, 74), rgb(203, 213, 225))
            };
            paint_round_box(hdc, sc(548), sc(16), sc(76), sc(26), sc(10), t_bg, t_bd);
            draw_text_line(
                hdc,
                hfont_bold,
                t_fg,
                &time_txt,
                sc(548),
                sc(16),
                sc(76),
                sc(26),
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            // 4. Pill row: Target Asset + Risk Level + Review Mode
            let mut px = sc(20);
            let py = sc(52);
            let ph = sc(26);

            let asset_pill = format!("目标: {}  [{}]", vm.asset_name, vm.driver_kind);
            let asset_w = (measure_text_width(hdc, hfont_bold, &asset_pill) + sc(22)).min(sc(250));
            paint_round_box(
                hdc,
                px,
                py,
                asset_w,
                ph,
                sc(10),
                rgb(26, 32, 46),
                rgb(48, 58, 78),
            );
            draw_text_line(
                hdc,
                hfont_bold,
                rgb(229, 231, 235),
                &asset_pill,
                px + sc(8),
                py,
                asset_w - sc(16),
                ph,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            px += asset_w + sc(8);

            let risk_pill = format!("● {risk_label}");
            let risk_w = measure_text_width(hdc, hfont_bold, &risk_pill) + sc(22);
            paint_round_box(hdc, px, py, risk_w, ph, sc(10), tint_bg, tint_border);
            draw_text_line(
                hdc,
                hfont_bold,
                bright_text,
                &risk_pill,
                px,
                py,
                risk_w,
                ph,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            px += risk_w + sc(8);

            let mode_text = if vm.waiters_count > 1 {
                format!("{} · ×{}", vm.mode_badge, vm.waiters_count)
            } else {
                vm.mode_badge.clone()
            };
            let mode_w = (measure_text_width(hdc, hfont_small, &mode_text) + sc(18))
                .min((sc(624) - px).max(sc(60)));
            if px + mode_w <= sc(632) {
                paint_round_box(
                    hdc,
                    px,
                    py,
                    mode_w,
                    ph,
                    sc(10),
                    rgb(22, 26, 36),
                    rgb(42, 49, 64),
                );
                draw_text_line(
                    hdc,
                    hfont_small,
                    rgb(148, 163, 184),
                    &mode_text,
                    px + sc(6),
                    py,
                    mode_w - sc(12),
                    ph,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
            }

            // 5. Structured Advisory Card: 命令用途 / 风险分析 / 审核建议
            let card_x = sc(20);
            let card_y = sc(90);
            let card_w = sc(604);
            let card_h = sc(146);
            paint_round_box(
                hdc,
                card_x,
                card_y,
                card_w,
                card_h,
                sc(12),
                rgb(22, 26, 36),
                rgb(40, 47, 63),
            );
            // Left risk accent stripe inside advisory card
            let stripe_rc = RECT {
                left: card_x + sc(1),
                top: card_y + sc(10),
                right: card_x + sc(5),
                bottom: card_y + card_h - sc(10),
            };
            let stripe_b = CreateSolidBrush(accent);
            let _ = FillRect(hdc, &stripe_rc, stripe_b);
            let _ = DeleteObject(HGDIOBJ(stripe_b.0));

            draw_text_line(
                hdc,
                hfont_small,
                rgb(148, 163, 184),
                "命令用途",
                card_x + sc(16),
                card_y + sc(12),
                sc(70),
                sc(20),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            draw_text_line(
                hdc,
                hfont_bold,
                rgb(243, 244, 246),
                &vm.command_summary,
                card_x + sc(86),
                card_y + sc(11),
                card_w - sc(100),
                sc(22),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            draw_text_line(
                hdc,
                hfont_small,
                rgb(148, 163, 184),
                "风险评估",
                card_x + sc(16),
                card_y + sc(40),
                sc(70),
                sc(20),
                DT_LEFT | DT_SINGLELINE,
            );
            draw_text_line(
                hdc,
                hfont_ui,
                rgb(203, 213, 225),
                &vm.risk_detail,
                card_x + sc(86),
                card_y + sc(39),
                card_w - sc(100),
                sc(40),
                DT_LEFT | DT_WORDBREAK,
            );

            // Subtle inner divider above recommendation banner
            let inner_div = RECT {
                left: card_x + sc(16),
                top: card_y + sc(84),
                right: card_x + card_w - sc(16),
                bottom: card_y + sc(85),
            };
            let div_b = CreateSolidBrush(rgb(36, 43, 58));
            let _ = FillRect(hdc, &inner_div, div_b);

            draw_text_line(
                hdc,
                hfont_small,
                rgb(148, 163, 184),
                "审核建议",
                card_x + sc(16),
                card_y + sc(94),
                sc(70),
                sc(20),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            draw_text_line(
                hdc,
                hfont_bold,
                bright_text,
                &vm.recommendation,
                card_x + sc(86),
                card_y + sc(93),
                card_w - sc(100),
                sc(22),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            let trigger_line = format!("触发规则：{}", vm.trigger_reason);
            draw_text_line(
                hdc,
                hfont_small,
                rgb(113, 128, 150),
                &trigger_line,
                card_x + sc(16),
                card_y + sc(119),
                card_w - sc(32),
                sc(18),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            // 6. Terminal Command Box Header & Rounded Dark Frame
            draw_text_line(
                hdc,
                hfont_small,
                rgb(148, 163, 184),
                "待执行命令（已自动脱敏敏感凭据 · 可滚动查看）",
                sc(20),
                sc(247),
                sc(480),
                sc(18),
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            paint_round_box(
                hdc,
                sc(20),
                sc(268),
                sc(604),
                sc(134),
                sc(10),
                rgb(10, 12, 16),
                rgb(42, 49, 66),
            );

            // 7. Bottom Footer Hairline Divider
            let foot_div = RECT {
                left: 0,
                top: sc(409),
                right: cw,
                bottom: sc(410),
            };
            let _ = FillRect(hdc, &foot_div, div_b);
            let _ = DeleteObject(HGDIOBJ(div_b.0));

            let _ = EndPaint(hwnd, &ps);
        }
    }

    unsafe fn paint_owner_draw_button(dis: &DRAWITEMSTRUCT) {
        let (dpi, hfont_bold, hfont_ui, risk_level) = TRAY_CTX.with(|cell| {
            let b = cell.borrow();
            match b.as_ref().and_then(|c| c.approval_dlg.as_ref()) {
                Some(dlg) => (
                    dlg.dpi,
                    dlg.hfont_bold,
                    dlg.hfont_ui,
                    dlg.vm.risk_level.clone(),
                ),
                None => (96, HFONT::default(), HFONT::default(), "medium".to_string()),
            }
        });
        let sc = |px: i32| -> i32 { (px * dpi + 48) / 96 };
        let pressed = (dis.itemState.0 & ODS_SELECTED.0) != 0;
        let disabled = (dis.itemState.0 & ODS_DISABLED.0) != 0;
        let id = dis.CtlID as usize;

        let (mut fill, mut border, mut fg, use_bold) = match id {
            ID_APPR_DENY => (
                if pressed {
                    rgb(127, 29, 29)
                } else {
                    rgb(185, 28, 28)
                },
                rgb(220, 38, 38),
                rgb(255, 255, 255),
                true,
            ),
            ID_APPR_DENY_ALL => (
                if pressed {
                    rgb(69, 18, 22)
                } else {
                    rgb(44, 18, 22)
                },
                rgb(153, 27, 27),
                rgb(252, 165, 165),
                false,
            ),
            ID_APPR_ALLOW_24H => (
                if pressed {
                    rgb(64, 45, 16)
                } else {
                    rgb(43, 33, 16)
                },
                rgb(180, 83, 9),
                rgb(252, 211, 77),
                true,
            ),
            ID_APPR_ALLOW_ONCE => {
                if risk_level == "low" {
                    (
                        if pressed {
                            rgb(4, 120, 87)
                        } else {
                            rgb(5, 150, 105)
                        },
                        rgb(16, 185, 129),
                        rgb(255, 255, 255),
                        true,
                    )
                } else if risk_level == "high" || risk_level == "critical" {
                    (
                        if pressed {
                            rgb(146, 64, 14)
                        } else {
                            rgb(180, 83, 9)
                        },
                        rgb(217, 119, 6),
                        rgb(255, 255, 255),
                        true,
                    )
                } else {
                    (
                        if pressed {
                            rgb(29, 78, 216)
                        } else {
                            rgb(37, 99, 235)
                        },
                        rgb(59, 130, 246),
                        rgb(255, 255, 255),
                        true,
                    )
                }
            }
            _ => (
                if pressed {
                    rgb(42, 50, 68)
                } else {
                    rgb(28, 34, 48)
                },
                rgb(54, 64, 86),
                rgb(209, 213, 219),
                false,
            ),
        };
        if disabled {
            fill = rgb(24, 28, 38);
            border = rgb(40, 46, 60);
            fg = rgb(100, 110, 128);
        }

        let rc = dis.rcItem;
        let bw = rc.right - rc.left;
        let bh = rc.bottom - rc.top;
        unsafe {
            let bg_b = CreateSolidBrush(rgb(15, 17, 23));
            let _ = FillRect(dis.hDC, &rc, bg_b);
            let _ = DeleteObject(HGDIOBJ(bg_b.0));

            paint_round_box(dis.hDC, rc.left, rc.top, bw, bh, sc(10), fill, border);

            let len = GetWindowTextLengthW(dis.hwndItem);
            if len > 0 {
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = GetWindowTextW(dis.hwndItem, &mut buf);
                if copied > 0 {
                    let mut text_rc = rc;
                    let font = if use_bold { hfont_bold } else { hfont_ui };
                    let old_f = SelectObject(dis.hDC, HGDIOBJ(font.0));
                    SetBkMode(dis.hDC, TRANSPARENT);
                    SetTextColor(dis.hDC, fg);
                    DrawTextW(
                        dis.hDC,
                        &mut buf[..copied as usize],
                        &mut text_rc,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                    SelectObject(dis.hDC, old_f);
                }
            }
        }
    }

    fn dispatch_native_approval_decision(decision: &'static str, all: bool) {
        let task_info = TRAY_CTX.with(|cell| {
            let mut b = cell.borrow_mut();
            let ctx = b.as_mut()?;
            let dlg = ctx.approval_dlg.as_mut()?;
            if dlg.busy {
                return None;
            }
            let items = ctx.approval_queue.snapshot();
            if items.is_empty() {
                return None;
            }
            let target_ids: Vec<String> = if all {
                items.into_iter().map(|c| c.id).collect()
            } else {
                let idx = dlg.active_idx.min(items.len() - 1);
                vec![items[idx].id.clone()]
            };
            dlg.busy = true;
            Some((
                ctx.state.clone(),
                ctx.rt_handle.clone(),
                ctx.approval_queue.clone(),
                ctx.tray_hwnd.0 as isize,
                ctx.pending_balloon.clone(),
                target_ids,
            ))
        });

        let Some((state, rt_handle, queue, tray_hwnd_raw, pending_balloon, target_ids)) = task_info
        else {
            return;
        };

        unsafe { sync_native_approval_dialog(false) };

        rt_handle.spawn(async move {
            let mut last_err: Option<String> = None;
            for id in target_ids {
                if let Err(e) = resolve_approval_http(&state, &queue, &id, decision).await {
                    last_err = Some(e);
                }
            }
            if let Some(err) = last_err {
                post_tray_balloon(
                    tray_hwnd_raw,
                    &pending_balloon,
                    "审核操作提交失败",
                    err,
                    true,
                );
            }
            let h = HWND(tray_hwnd_raw as *mut std::ffi::c_void);
            unsafe {
                let _ = PostMessageW(Some(h), WM_TRAY_APPROVALS, WPARAM(2), LPARAM(0));
            }
        });
    }

    unsafe extern "system" fn approval_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                unsafe { paint_approval_dialog(hwnd) };
                LRESULT(0)
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let term_brush = TRAY_CTX.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .and_then(|c| c.approval_dlg.as_ref())
                        .map(|d| d.hbrush_term)
                });
                if let Some(brush) = term_brush {
                    let hdc = HDC(wparam.0 as *mut std::ffi::c_void);
                    unsafe {
                        SetTextColor(hdc, rgb(229, 231, 235));
                        SetBkColor(hdc, rgb(10, 12, 16));
                    }
                    return LRESULT(brush.0 as isize);
                }
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_DRAWITEM => {
                if lparam.0 != 0 {
                    let dis = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
                    unsafe { paint_owner_draw_button(dis) };
                    return LRESULT(1);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xffff;
                match id {
                    ID_APPR_PREV => {
                        TRAY_CTX.with(|cell| {
                            if let Some(ctx) = cell.borrow_mut().as_mut()
                                && let Some(dlg) = ctx.approval_dlg.as_mut()
                            {
                                dlg.active_idx = dlg.active_idx.saturating_sub(1);
                            }
                        });
                        unsafe { sync_native_approval_dialog(false) };
                    }
                    ID_APPR_NEXT => {
                        TRAY_CTX.with(|cell| {
                            if let Some(ctx) = cell.borrow_mut().as_mut()
                                && let Some(dlg) = ctx.approval_dlg.as_mut()
                            {
                                dlg.active_idx = dlg.active_idx.saturating_add(1);
                            }
                        });
                        unsafe { sync_native_approval_dialog(false) };
                    }
                    ID_APPR_ALLOW_ONCE => dispatch_native_approval_decision("allow_once", false),
                    ID_APPR_ALLOW_24H => dispatch_native_approval_decision("allow_24h", false),
                    ID_APPR_DENY => dispatch_native_approval_decision("deny", false),
                    ID_APPR_DENY_ALL => dispatch_native_approval_decision("deny", true),
                    ID_APPR_OPEN_WEB => {
                        let open_info = TRAY_CTX.with(|cell| {
                            cell.borrow().as_ref().map(|ctx| {
                                (
                                    ctx.state.status_snapshot_light().local_url,
                                    ctx.state.state_dir.clone(),
                                )
                            })
                        });
                        unsafe {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        }
                        if let Some((url, state_dir)) = open_info {
                            open_console_window(&url, &state_dir);
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER => {
                let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
                if visible {
                    TRAY_CTX.with(|cell| {
                        if let Some(ctx) = cell.borrow().as_ref() {
                            ctx.approval_queue.prune_expired();
                        }
                    });
                    unsafe { sync_native_approval_dialog(false) };
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe fn show_context_menu(hwnd: HWND) {
        let info = TRAY_CTX.with(|cell| {
            cell.borrow().as_ref().map(|c| {
                (
                    c.state.status_snapshot(),
                    c.state.updater.snapshot(),
                    c.approval_queue.len(),
                    c.native_approval_enabled,
                )
            })
        });
        let Some((snap, upd, pending_approvals, native_approval_enabled)) = info else {
            return;
        };
        let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };

        let open_txt = to_wide_null("打开 MoraLink 控制台");
        let status_label = if snap.node_running {
            match snap.virtual_ip.as_deref() {
                Some(vip) => format!("本机节点: 在线 · {vip}"),
                None => format!("本机节点: 在线 · {}", snap.node_name),
            }
        } else if snap.node_connecting {
            format!("本机节点: 正在连接 ({})", snap.node_name)
        } else if snap.joined {
            "本机节点: 已暂停（仅主控）".into()
        } else {
            "本机节点: 未入网（点击控制台一键入网）".into()
        };
        let status_txt = to_wide_null(&status_label);
        let autostart_txt = to_wide_null("开机自启 (静默驻留托盘)");
        let native_appr_txt = to_wide_null("AI 操作原生置顶审核弹窗");
        let (update_label, update_grayed) = match upd.state.as_str() {
            "checking" => ("正在检查更新…".to_string(), true),
            "downloading" | "verifying" | "installing" | "restarting" => {
                (format!("正在更新… ({}%)", upd.progress), true)
            }
            _ => {
                if let Some(latest) = upd.latest.as_ref().filter(|m| m.has_update) {
                    (format!("发现新版本 v{} · 立即更新", latest.version_name), false)
                } else {
                    (format!("检查更新 (v{})", snap.app_version_name), false)
                }
            }
        };
        let update_txt = to_wide_null(&update_label);
        let exit_txt = to_wide_null("退出 MoraLink (停止后台节点)");

        unsafe {
            if pending_approvals > 0 {
                let appr_txt = to_wide_null(&format!("⚠ 处理待审核操作 ({pending_approvals} 条)"));
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    ID_SHOW_APPROVALS,
                    PCWSTR(appr_txt.as_ptr()),
                );
                let _ = SetMenuDefaultItem(menu, ID_SHOW_APPROVALS as u32, 0);
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, PCWSTR(open_txt.as_ptr()));
            if pending_approvals == 0 {
                let _ = SetMenuDefaultItem(menu, ID_OPEN as u32, 0);
            }
            let _ = AppendMenuW(
                menu,
                MF_STRING | MF_GRAYED,
                ID_STATUS,
                PCWSTR(status_txt.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            if let Some(ref vip) = snap.virtual_ip {
                let copy_txt = to_wide_null(&format!("复制本机虚拟 IP ({vip})"));
                let _ = AppendMenuW(menu, MF_STRING, ID_COPY_VIP, PCWSTR(copy_txt.as_ptr()));
            }
            let appr_flag = if native_approval_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            let _ = AppendMenuW(
                menu,
                MF_STRING | appr_flag,
                ID_TOGGLE_NATIVE_APPROVAL,
                PCWSTR(native_appr_txt.as_ptr()),
            );
            let check_flag = if snap.autostart_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
            let _ = AppendMenuW(
                menu,
                MF_STRING | check_flag,
                ID_AUTOSTART,
                PCWSTR(autostart_txt.as_ptr()),
            );
            let upd_flags = if update_grayed {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(
                menu,
                upd_flags,
                ID_CHECK_UPDATE,
                PCWSTR(update_txt.as_ptr()),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_EXIT, PCWSTR(exit_txt.as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let taskbar_msg = TRAY_CTX.with(|c| c.borrow().as_ref().map(|x| x.taskbar_created_msg).unwrap_or(0));
        if taskbar_msg != 0 && msg == taskbar_msg {
            TRAY_CTX.with(|c| {
                if let Some(ctx) = c.borrow().as_ref() {
                    let tip = format_tooltip(&ctx.state, ctx.approval_queue.len());
                    unsafe { add_tray_icon(hwnd, ctx.hicon, &tip) };
                }
            });
            return LRESULT(0);
        }

        match msg {
            WM_TRAYICON => {
                let event = (lparam.0 & 0xffff) as u32;
                match event {
                    NIN_BALLOONUSERCLICK_EVENT => {
                        let has_pending = TRAY_CTX.with(|c| {
                            c.borrow()
                                .as_ref()
                                .is_some_and(|ctx| ctx.approval_queue.len() > 0)
                        });
                        if has_pending {
                            unsafe { sync_native_approval_dialog(true) };
                        } else {
                            let open_info = TRAY_CTX.with(|c| {
                                c.borrow().as_ref().map(|ctx| {
                                    (
                                        ctx.state.status_snapshot_light().local_url,
                                        ctx.state.state_dir.clone(),
                                    )
                                })
                            });
                            if let Some((url, state_dir)) = open_info {
                                open_console_window(&url, &state_dir);
                            }
                        }
                    }
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        let pending_or_open = TRAY_CTX.with(|c| {
                            if let Some(ctx) = c.borrow_mut().as_mut() {
                                let now = std::time::Instant::now();
                                if ctx.last_open_at.is_some_and(|t| {
                                    now.saturating_duration_since(t)
                                        < std::time::Duration::from_millis(600)
                                }) {
                                    return None;
                                }
                                ctx.last_open_at = Some(now);
                                if ctx.approval_queue.len() > 0 && ctx.native_approval_enabled {
                                    return Some((true, String::new(), std::path::PathBuf::new()));
                                }
                                let snap = ctx.state.status_snapshot_light();
                                return Some((false, snap.local_url, ctx.state.state_dir.clone()));
                            }
                            None
                        });
                        if let Some((show_appr, url, state_dir)) = pending_or_open {
                            if show_appr {
                                unsafe { sync_native_approval_dialog(true) };
                            } else {
                                open_console_window(&url, &state_dir);
                            }
                        }
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => unsafe {
                        show_context_menu(hwnd);
                    },
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TRAY_APPROVALS => {
                // wparam: 0 = queue update/removal, 1 = new arrival, 2 = local decision finished
                let is_new_arrival = wparam.0 == 1;
                let clear_busy = wparam.0 == 2;
                let (hicon, tip, balloon_payload, should_bring_front) = TRAY_CTX.with(|c| {
                    let mut b = c.borrow_mut();
                    let Some(ctx) = b.as_mut() else {
                        return (HICON::default(), String::new(), None, false);
                    };
                    if clear_busy
                        && let Some(dlg) = ctx.approval_dlg.as_mut()
                    {
                        dlg.busy = false;
                    }
                    let items = ctx.approval_queue.snapshot();
                    let tip = format_tooltip(&ctx.state, items.len());
                    let tip_changed = tip != ctx.last_tip;
                    if tip_changed {
                        ctx.last_tip = tip.clone();
                    }
                    let balloon = if is_new_arrival
                        && !items.is_empty()
                        && ctx.approval_queue.take_balloon_slot(Duration::from_secs(3))
                    {
                        let first = &items[0];
                        let title = if items.len() > 1 {
                            format!("AI Skill 操作待人工审核（共 {} 条）", items.len())
                        } else {
                            format!("AI Skill 操作待人工审核 · {}", first.asset_name)
                        };
                        let cmd_snip: String = first.command_preview.chars().take(120).collect();
                        let body = format!(
                            "[{}] {}\n点击气泡或置顶弹窗确认 / 拒绝执行。",
                            first.driver_kind.to_ascii_uppercase(),
                            cmd_snip
                        );
                        Some((title, body))
                    } else {
                        None
                    };
                    let bring_front =
                        is_new_arrival && !items.is_empty() && ctx.native_approval_enabled;
                    (
                        ctx.hicon,
                        if tip_changed { tip } else { String::new() },
                        balloon,
                        bring_front,
                    )
                });
                unsafe {
                    if !tip.is_empty() && balloon_payload.is_none() {
                        modify_tray_icon(hwnd, hicon, &tip);
                    }
                    if let Some((title, body)) = balloon_payload {
                        let cur_tip = TRAY_CTX
                            .with(|c| c.borrow().as_ref().map(|x| x.last_tip.clone()))
                            .unwrap_or_default();
                        show_tray_balloon_level(
                            hwnd,
                            hicon,
                            &cur_tip,
                            &title,
                            &body,
                            NIIF_WARNING,
                        );
                    }
                    sync_native_approval_dialog(should_bring_front);
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xffff;
                match id {
                    ID_SHOW_APPROVALS => unsafe {
                        sync_native_approval_dialog(true);
                    },
                    ID_TOGGLE_NATIVE_APPROVAL => {
                        TRAY_CTX.with(|c| {
                            if let Some(ctx) = c.borrow_mut().as_mut() {
                                ctx.native_approval_enabled = !ctx.native_approval_enabled;
                            }
                        });
                    }
                    ID_OPEN => {
                        let open_info = TRAY_CTX.with(|c| {
                            c.borrow().as_ref().map(|ctx| {
                                (
                                    ctx.state.status_snapshot().local_url,
                                    ctx.state.state_dir.clone(),
                                )
                            })
                        });
                        if let Some((url, state_dir)) = open_info {
                            open_console_window(&url, &state_dir);
                        }
                    }
                    ID_COPY_VIP => {
                        TRAY_CTX.with(|c| {
                            if let Some(ctx) = c.borrow().as_ref()
                                && let Some(vip) = ctx.state.status_snapshot().virtual_ip
                            {
                                unsafe { copy_text_to_clipboard(hwnd, &vip) };
                            }
                        });
                    }
                    ID_AUTOSTART => {
                        TRAY_CTX.with(|c| {
                            if let Some(ctx) = c.borrow().as_ref() {
                                let cur = ctx.state.status_snapshot().autostart_enabled;
                                let _ = set_autostart(!cur);
                            }
                        });
                    }
                    ID_CHECK_UPDATE => {
                        TRAY_CTX.with(|c| {
                            if let Some(ctx) = c.borrow().as_ref() {
                                trigger_tray_update_check(
                                    hwnd,
                                    ctx.state.clone(),
                                    ctx.rt_handle.clone(),
                                    ctx.tray_update_busy.clone(),
                                    ctx.last_notified_update_code.clone(),
                                    ctx.pending_balloon.clone(),
                                );
                            }
                        });
                    }
                    ID_EXIT => {
                        TRAY_CTX.with(|c| {
                            if let Some(ctx) = c.borrow().as_ref() {
                                let _ = ctx.shutdown_tx.send(true);
                            }
                        });
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TRAY_BALLOON => {
                TRAY_CTX.with(|c| {
                    if let Some(ctx) = c.borrow().as_ref()
                        && let Ok(mut guard) = ctx.pending_balloon.lock()
                        && let Some((title, body, is_error)) = guard.pop_front()
                    {
                        unsafe {
                            show_tray_balloon(
                                hwnd,
                                ctx.hicon,
                                &ctx.last_tip,
                                &title,
                                &body,
                                is_error,
                            );
                        }
                    }
                });
                LRESULT(0)
            }
            WM_TIMER => {
                let should_close = TRAY_CTX.with(|c| {
                    let mut borrow = c.borrow_mut();
                    let Some(ctx) = borrow.as_mut() else {
                        return true;
                    };
                    if *ctx.shutdown_rx.borrow() {
                        return true;
                    }
                    ctx.approval_queue.prune_expired();
                    let tip = format_tooltip(&ctx.state, ctx.approval_queue.len());
                    if tip != ctx.last_tip {
                        ctx.last_tip = tip.clone();
                        unsafe { modify_tray_icon(hwnd, ctx.hicon, &tip) };
                    }
                    if !ctx.state.updater.is_in_flight() {
                        let upd = ctx.state.updater.snapshot();
                        let prev_notified = ctx.last_notified_update_code.load(Ordering::Acquire);
                        if let Some(latest) = upd
                            .latest
                            .as_ref()
                            .filter(|m| m.has_update && m.version_code > prev_notified)
                        {
                            ctx.last_notified_update_code
                                .fetch_max(latest.version_code, Ordering::AcqRel);
                            unsafe {
                                show_tray_balloon(
                                    hwnd,
                                    ctx.hicon,
                                    &ctx.last_tip,
                                    &format!("发现新版本 MoraLink v{}", latest.version_name),
                                    "右键托盘图标选择「立即更新」，或在控制台「设置」中一键升级。",
                                    false,
                                );
                            }
                        }
                    }
                    false
                });
                if should_close {
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_plist_escapes_special_xml_chars() {
        let plist = render_macos_launch_agent_plist(Path::new("/Applications/Mora&Link <1>/bin"));
        assert!(plist.contains("<string>ai.astmora.moralink</string>"));
        assert!(plist.contains("<string>/Applications/Mora&amp;Link &lt;1&gt;/bin</string>"));
        assert!(plist.contains("<string>--no-open</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
    }

    #[cfg(unix)]
    #[test]
    fn unix_single_instance_lock_is_exclusive_and_releases_on_drop() {
        let dir = std::env::temp_dir().join(format!(
            "moralink-lock-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let addr: SocketAddr = "127.0.0.1:46889".parse().unwrap();

        let first = acquire_single_instance_lock(&dir, addr);
        let guard = match first {
            SingleInstanceAcquire::Acquired(g) => g,
            SingleInstanceAcquire::AlreadyRunning => panic!("first acquire should succeed"),
        };

        assert!(matches!(
            acquire_single_instance_lock(&dir, addr),
            SingleInstanceAcquire::AlreadyRunning
        ));

        drop(guard);

        assert!(matches!(
            acquire_single_instance_lock(&dir, addr),
            SingleInstanceAcquire::Acquired(_)
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Windows 文本剪贴板监听与写入（CF_UNICODETEXT + GetClipboardSequenceNumber）。
//! 隐私约定：剪贴板正文绝不写入日志。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

const CF_UNICODETEXT: u32 = 13;
const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(150);

struct SharedState {
    latest_local: Option<String>,
    pending_remote: Option<String>,
}

pub struct ClipboardWatcher {
    stop: Arc<AtomicBool>,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl ClipboardWatcher {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new((
            Mutex::new(SharedState {
                latest_local: None,
                pending_remote: None,
            }),
            Condvar::new(),
        ));
        let stop_flag = stop.clone();
        let state = shared.clone();
        let join = std::thread::Builder::new()
            .name("moradesk-clip".into())
            .spawn(move || run_loop(stop_flag, state))
            .ok();
        Self { stop, shared, join }
    }

    pub fn poll_local(&self) -> Option<String> {
        let (lock, _) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest_local
            .take()
    }

    pub fn set_remote(&self, text: String) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending_remote = Some(text);
        cv.notify_one();
    }
}

impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.shared.1.notify_all();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run_loop(stop: Arc<AtomicBool>, shared: Arc<(Mutex<SharedState>, Condvar)>) {
    let mut last_seq = unsafe { GetClipboardSequenceNumber() };
    let mut last_written: Option<String> = None;
    let (lock, cv) = &*shared;

    while !stop.load(Ordering::Relaxed) {
        let pending = {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.pending_remote.is_none() && !stop.load(Ordering::Relaxed) {
                let (g, _) = cv
                    .wait_timeout(guard, POLL_INTERVAL)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
            }
            guard.pending_remote.take()
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Some(text) = pending {
            let normalized = session::clipboard::normalize_text(&text);
            if write_win32_clipboard(&normalized).is_ok() {
                last_seq = unsafe { GetClipboardSequenceNumber() };
                last_written = Some(normalized);
            }
            continue;
        }
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != last_seq {
            last_seq = seq;
            if let Some(text) = read_win32_clipboard() {
                if last_written.as_deref() != Some(text.as_str()) {
                    last_written = Some(text.clone());
                    lock.lock().unwrap_or_else(|e| e.into_inner()).latest_local = Some(text);
                }
            }
        }
    }
}

fn open_clipboard_retry() -> bool {
    for attempt in 0..3 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    false
}

fn write_win32_clipboard(normalized_lf: &str) -> Result<(), ()> {
    let crlf = normalized_lf.replace('\n', "\r\n");
    let mut wide: Vec<u16> = crlf.encode_utf16().collect();
    wide.push(0);
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    if !open_clipboard_retry() {
        return Err(());
    }
    let result = unsafe {
        if EmptyClipboard().is_err() {
            return Err(());
        }
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, byte_len) else {
            return Err(());
        };
        let ptr = GlobalLock(mem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        let _ = GlobalUnlock(mem);
        if SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).is_err() {
            let _ = GlobalFree(Some(mem));
            return Err(());
        }
        Ok(())
    };
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

fn read_win32_clipboard() -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return None;
    }
    if !open_clipboard_retry() {
        return None;
    }
    let text = unsafe {
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let mem = HGLOBAL(handle.0);
            let total_bytes = GlobalSize(mem);
            let max_u16 = (total_bytes / 2).min(MAX_CLIPBOARD_BYTES * 2);
            if max_u16 == 0 {
                return None;
            }
            let ptr = GlobalLock(mem);
            if ptr.is_null() {
                return None;
            }
            let slice = std::slice::from_raw_parts(ptr.cast::<u16>(), max_u16);
            let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let decoded = String::from_utf16(&slice[..nul_pos]).ok();
            let _ = GlobalUnlock(mem);
            decoded
        })();
        let _ = CloseClipboard();
        result
    }?;
    let normalized = session::clipboard::normalize_text(&text);
    if normalized.is_empty() || normalized.len() > MAX_CLIPBOARD_BYTES {
        return None;
    }
    Some(normalized)
}

/// 同步读取当前 Windows 桌面剪贴板中的纯文本（无文本格式时返回空字符串）。
pub fn get_clipboard_text() -> anyhow::Result<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return Ok(String::new());
    }
    if !open_clipboard_retry() {
        anyhow::bail!("无法打开 Windows 剪贴板（可能正被其他进程占用）");
    }
    let text = unsafe {
        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let mem = HGLOBAL(handle.0);
            let total_bytes = GlobalSize(mem);
            let max_u16 = (total_bytes / 2).min(MAX_CLIPBOARD_BYTES * 2);
            if max_u16 == 0 {
                return Some(String::new());
            }
            let ptr = GlobalLock(mem);
            if ptr.is_null() {
                return None;
            }
            let slice = std::slice::from_raw_parts(ptr.cast::<u16>(), max_u16);
            let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let decoded = String::from_utf16(&slice[..nul_pos]).ok();
            let _ = GlobalUnlock(mem);
            decoded
        })();
        let _ = CloseClipboard();
        result
    };
    let Some(raw) = text else {
        return Ok(String::new());
    };
    Ok(session::clipboard::normalize_text(&raw))
}

/// 同步写入纯文本到 Windows 桌面剪贴板（自动规范化为 CRLF UTF-16）。
pub fn set_clipboard_text(text: &str) -> anyhow::Result<()> {
    let normalized = session::clipboard::normalize_text(text);
    write_win32_clipboard(&normalized)
        .map_err(|_| anyhow::anyhow!("写入 Windows 剪贴板失败（无法获取剪贴板锁）"))
}

//! Inject remote keyboard/mouse input into the active Windows desktop session.

use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use session::desktop_bridge::KeyChord;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use wire::input::{InputEvent, MouseButton};

const REPEAT_INITIAL_DELAY: Duration = Duration::from_millis(180);
const REPEAT_MIN_INTERVAL: Duration = Duration::from_millis(15);

#[derive(Clone, Copy, Debug)]
struct KeyHoldState {
    first_pressed: Instant,
    last_injected: Instant,
}

fn is_modifier_scan_code(scan_code: u16) -> bool {
    matches!(
        scan_code,
        0x001d | 0xe01d // ControlLeft / ControlRight
            | 0x002a | 0x0036 // ShiftLeft / ShiftRight
            | 0x0038 | 0xe038 // AltLeft / AltRight
            | 0xe05b | 0xe05c // WinLeft / WinRight
            | 0x003a // CapsLock
            | 0x0045 // NumLock
            | 0x0046 // ScrollLock
    )
}

fn should_inject_key_down(
    keys_down: &HashMap<u16, KeyHoldState>,
    scan_code: u16,
    now: Instant,
) -> bool {
    let Some(state) = keys_down.get(&scan_code) else {
        return true;
    };
    if is_modifier_scan_code(scan_code) {
        return false;
    }
    if now.saturating_duration_since(state.first_pressed) < REPEAT_INITIAL_DELAY {
        return false;
    }
    now.saturating_duration_since(state.last_injected) >= REPEAT_MIN_INTERVAL
}

#[derive(Default)]
pub struct RemoteInput {
    keys_down: HashMap<u16, KeyHoldState>,
    buttons_down: HashSet<MouseButton>,
    active_display: Arc<Mutex<Option<String>>>,
    cache_populated: bool,
    cached_name: Option<String>,
    cached_vdesk: (i32, i32, i32, i32),
    cached_rect: Option<(i32, i32, u32, u32)>,
    last_block_warn: Option<Instant>,
    last_desktop_sync: Option<Instant>,
}

impl RemoteInput {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_display(active_display: Arc<Mutex<Option<String>>>) -> Self {
        Self {
            active_display,
            ..Self::default()
        }
    }

    pub fn set_active_display(&mut self, display: Option<String>) {
        if let Ok(mut g) = self.active_display.lock() {
            *g = display;
        }
    }

    /// Injects Unicode text directly via `KEYEVENTF_UNICODE` without relying on IME or clipboard.
    pub fn send_unicode_text(&mut self, text: &str) -> Result<bool> {
        if text.is_empty() {
            return Ok(true);
        }
        let mut batch: Vec<INPUT> = Vec::with_capacity(64);
        let mut all_ok = true;
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    batch.push(keyboard_input(0x001c, false));
                    batch.push(keyboard_input(0x001c, true));
                }
                '\n' => {
                    batch.push(keyboard_input(0x001c, false));
                    batch.push(keyboard_input(0x001c, true));
                }
                '\t' => {
                    batch.push(keyboard_input(0x000f, false));
                    batch.push(keyboard_input(0x000f, true));
                }
                other => {
                    let mut buf = [0u16; 2];
                    for unit in other.encode_utf16(&mut buf).iter().copied() {
                        batch.push(unicode_key_input(unit, false));
                        batch.push(unicode_key_input(unit, true));
                    }
                }
            }
            if batch.len() >= 60 {
                if !self.send_checked(&batch) {
                    all_ok = false;
                }
                batch.clear();
            }
        }
        if !batch.is_empty() && !self.send_checked(&batch) {
            all_ok = false;
        }
        Ok(all_ok)
    }

    /// Sends a single key or modifier chord (e.g. `ctrl+c`, `ctrl+shift+s`, `alt+f4`).
    pub fn send_key_chord(&mut self, chord: &KeyChord) -> Result<bool> {
        let mut inputs = Vec::with_capacity(chord.modifiers.len() * 2 + 2);
        for &m in &chord.modifiers {
            inputs.push(keyboard_input(m, false));
        }
        inputs.push(keyboard_input(chord.key, false));
        inputs.push(keyboard_input(chord.key, true));
        for &m in chord.modifiers.iter().rev() {
            inputs.push(keyboard_input(m, true));
        }
        let ok = self.send_checked(&inputs);
        if !ok {
            let _ = self.release_all();
        }
        Ok(ok)
    }

    /// Moves the pointer to normalized `(0..=65535)` display coordinates and clicks a mouse button.
    pub fn click_normalized(
        &mut self,
        x: u16,
        y: u16,
        button: MouseButton,
        double: bool,
    ) -> Result<bool> {
        let moved = self.apply(InputEvent::Pointer { x, y })?;
        if !moved {
            return Ok(false);
        }
        let clicks = if double { 2 } else { 1 };
        let mut ok = true;
        for idx in 0..clicks {
            ok &= self.apply(InputEvent::Button {
                button,
                pressed: true,
            })?;
            ok &= self.apply(InputEvent::Button {
                button,
                pressed: false,
            })?;
            if double && idx == 0 {
                std::thread::sleep(Duration::from_millis(35));
            }
        }
        Ok(ok)
    }

    /// Moves to normalized coordinates (optional) and sends a vertical wheel scroll delta.
    pub fn wheel_at(&mut self, pos: Option<(u16, u16)>, delta: i16) -> Result<bool> {
        if let Some((x, y)) = pos {
            if !self.apply(InputEvent::Pointer { x, y })? {
                return Ok(false);
            }
        }
        self.apply(InputEvent::Wheel { delta })
    }

    fn pointer_to_virtual_desktop(&mut self, x: u16, y: u16) -> Option<(i32, i32)> {
        let vdesk = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if vdesk.2 <= 0 || vdesk.3 <= 0 {
            return None;
        }
        let desired_name = self.active_display.lock().ok().and_then(|g| g.clone());
        if !self.cache_populated || desired_name != self.cached_name || vdesk != self.cached_vdesk {
            self.cached_name = desired_name.clone();
            self.cached_vdesk = vdesk;
            self.cached_rect = crate::capture_displays().ok().and_then(|displays| {
                let chosen = match desired_name.as_deref() {
                    Some(name) => displays
                        .iter()
                        .find(|d| d.device_name.eq_ignore_ascii_case(name)),
                    None => displays
                        .iter()
                        .find(|d| d.primary)
                        .or_else(|| displays.first()),
                };
                chosen.map(|d| (d.left, d.top, d.width, d.height))
            });
            self.cache_populated = true;
        }
        self.cached_rect
            .map(|rect| session::control::map_pointer_to_virtual_desktop(x, y, rect, vdesk))
    }

    pub fn apply(&mut self, event: InputEvent) -> Result<bool> {
        match event {
            InputEvent::Key { scan_code, pressed } => {
                if pressed {
                    let now = Instant::now();
                    if !should_inject_key_down(&self.keys_down, scan_code, now) {
                        return Ok(true);
                    }
                    let ok = self.send_checked(&[keyboard_input(scan_code, false)]);
                    if ok {
                        self.keys_down
                            .entry(scan_code)
                            .and_modify(|state| state.last_injected = now)
                            .or_insert(KeyHoldState {
                                first_pressed: now,
                                last_injected: now,
                            });
                    }
                    Ok(ok)
                } else if self.keys_down.remove(&scan_code).is_some() {
                    Ok(self.send_checked(&[keyboard_input(scan_code, true)]))
                } else {
                    Ok(true)
                }
            }
            InputEvent::Pointer { x, y } => {
                if let Some((vx, vy)) = self.pointer_to_virtual_desktop(x, y) {
                    Ok(self.send_checked(&[mouse_input(
                        vx,
                        vy,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    )]))
                } else {
                    Ok(self.send_checked(&[mouse_input(
                        x as i32,
                        y as i32,
                        0,
                        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                    )]))
                }
            }
            InputEvent::RelativePointer { dx, dy } => {
                Ok(self.send_checked(&[mouse_input(dx, dy, 0, MOUSEEVENTF_MOVE)]))
            }
            InputEvent::Button { button, pressed } => {
                let (down, up, data) = button_flags(button);
                if pressed {
                    let ok = self.send_checked(&[mouse_input(0, 0, data, down)]);
                    if ok {
                        self.buttons_down.insert(button);
                    }
                    Ok(ok)
                } else if self.buttons_down.remove(&button) {
                    Ok(self.send_checked(&[mouse_input(0, 0, data, up)]))
                } else {
                    Ok(true)
                }
            }
            InputEvent::Wheel { delta } => {
                Ok(self.send_checked(&[mouse_input(0, 0, delta as i32 as u32, MOUSEEVENTF_WHEEL)]))
            }
            InputEvent::Reset => self.release_all(),
        }
    }

    /// Release all remotely held inputs when focus or the session is lost.
    pub fn release_all(&mut self) -> Result<bool> {
        let mut inputs = Vec::with_capacity(self.keys_down.len() + self.buttons_down.len());
        inputs.extend(
            self.keys_down
                .keys()
                .copied()
                .map(|scan| keyboard_input(scan, true)),
        );
        inputs.extend(self.buttons_down.iter().copied().map(|button| {
            let (_, up, data) = button_flags(button);
            mouse_input(0, 0, data, up)
        }));
        self.keys_down.clear();
        self.buttons_down.clear();
        Ok(self.send_checked(&inputs))
    }

    fn send_checked(&mut self, inputs: &[INPUT]) -> bool {
        if inputs.is_empty() {
            return true;
        }
        let now = Instant::now();
        if self
            .last_desktop_sync
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(250))
        {
            self.last_desktop_sync = Some(now);
            let _ = crate::sync_thread_to_input_desktop();
        }
        let mut inserted = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if inserted as usize == inputs.len() {
            return true;
        }
        // If Windows just switched between Default <-> Winlogon (lock screen / UAC), re-sync thread
        // desktop immediately and retry once before warning!
        if crate::sync_thread_to_input_desktop() {
            inserted = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
            if inserted as usize == inputs.len() {
                return true;
            }
        }
        if self
            .last_block_warn
            .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(5))
        {
            self.last_block_warn = Some(now);
            eprintln!(
                "[input] Windows SendInput blocked ({inserted}/{} events; foreground window may be elevated/UIPI or desktop switched)",
                inputs.len()
            );
        }
        false
    }
}

fn keyboard_input(scan_code: u16, key_up: bool) -> INPUT {
    let extended = scan_code & 0xff00 == 0xe000;
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan_code & 0x00ff,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn unicode_key_input(utf16_unit: u16, key_up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: utf16_unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button_flags(button: MouseButton) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS, u32) {
    match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        MouseButton::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
        MouseButton::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suppresses_spurious_duplicate_press_and_modifier_repeats_while_keeping_genuine_repeat() {
        let mut keys_down = HashMap::new();
        let t0 = Instant::now();

        // First press of 'A' (0x1e) is injected
        assert!(should_inject_key_down(&keys_down, 0x001e, t0));
        keys_down.insert(
            0x001e,
            KeyHoldState {
                first_pressed: t0,
                last_injected: t0,
            },
        );

        // Spurious duplicate press within 180ms is suppressed
        assert!(!should_inject_key_down(
            &keys_down,
            0x001e,
            t0 + Duration::from_millis(5)
        ));
        assert!(!should_inject_key_down(
            &keys_down,
            0x001e,
            t0 + Duration::from_millis(120)
        ));

        // Genuine held-key auto-repeat after >= 180ms is allowed
        let t1 = t0 + Duration::from_millis(220);
        assert!(should_inject_key_down(&keys_down, 0x001e, t1));
        keys_down.get_mut(&0x001e).unwrap().last_injected = t1;

        // Burst within < 15ms of last repeat is dropped, >= 15ms passes
        assert!(!should_inject_key_down(
            &keys_down,
            0x001e,
            t1 + Duration::from_millis(5)
        ));
        assert!(should_inject_key_down(
            &keys_down,
            0x001e,
            t1 + Duration::from_millis(33)
        ));

        // Modifier keys (e.g. ShiftLeft 0x2a) never repeat while held
        assert!(should_inject_key_down(&keys_down, 0x002a, t0));
        keys_down.insert(
            0x002a,
            KeyHoldState {
                first_pressed: t0,
                last_injected: t0,
            },
        );
        assert!(!should_inject_key_down(
            &keys_down,
            0x002a,
            t0 + Duration::from_millis(500)
        ));
    }
}

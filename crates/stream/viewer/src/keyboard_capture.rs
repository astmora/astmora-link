//! Pure keyboard focus capture & double-tap Win exit state machine.

use std::time::{Duration, Instant};

use winit::event::ElementState;
use winit::keyboard::KeyCode;

/// Flush a held standalone Win key if held longer than this threshold.
pub(crate) const WIN_HOLD_FLUSH_MS: u64 = 280;
/// Wait up to this duration after releasing the 1st standalone Win key
/// for a 2nd Win press (double-tap to exit keyboard focus capture).
pub(crate) const WIN_DOUBLE_TAP_RELEASE_MS: u64 = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WinTapState {
    Idle,
    FirstHeld {
        code: KeyCode,
        scan_code: u16,
        pressed_at: Instant,
    },
    FirstReleased {
        scan_code: u16,
        released_at: Instant,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KeyboardCaptureAction {
    Ignore,
    ExitCapture,
    Emit(Vec<(u16, bool)>),
}

/// Manages keyboard focus capture and double-tap `Win`/`Super` release
/// without leaking accidental Start-menu taps to the remote session.
pub(crate) struct KeyboardFocusCapture {
    captured: bool,
    win_state: WinTapState,
}

impl KeyboardFocusCapture {
    pub(crate) fn new(initially_captured: bool) -> Self {
        Self {
            captured: initially_captured,
            win_state: WinTapState::Idle,
        }
    }

    pub(crate) fn is_captured(&self) -> bool {
        self.captured
    }

    pub(crate) fn enter_capture(&mut self) -> bool {
        let changed = !self.captured;
        self.captured = true;
        self.win_state = WinTapState::Idle;
        changed
    }

    pub(crate) fn exit_capture(&mut self) -> bool {
        let changed = self.captured;
        self.captured = false;
        self.win_state = WinTapState::Idle;
        changed
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        if !self.captured {
            return None;
        }
        match self.win_state {
            WinTapState::FirstHeld { pressed_at, .. } => {
                Some(pressed_at + Duration::from_millis(WIN_HOLD_FLUSH_MS))
            }
            WinTapState::FirstReleased { released_at, .. } => {
                Some(released_at + Duration::from_millis(WIN_DOUBLE_TAP_RELEASE_MS))
            }
            WinTapState::Idle => None,
        }
    }

    pub(crate) fn on_key_event(
        &mut self,
        code: KeyCode,
        scan_code: u16,
        state: ElementState,
        repeat: bool,
        other_keys_or_mods_held: bool,
        now: Instant,
    ) -> KeyboardCaptureAction {
        if !self.captured {
            return KeyboardCaptureAction::Ignore;
        }
        let is_win = matches!(code, KeyCode::SuperLeft | KeyCode::SuperRight);
        if is_win {
            match state {
                ElementState::Pressed => {
                    if repeat {
                        return KeyboardCaptureAction::Ignore;
                    }
                    match self.win_state {
                        WinTapState::Idle => {
                            if other_keys_or_mods_held {
                                KeyboardCaptureAction::Emit(vec![(scan_code, true)])
                            } else {
                                self.win_state = WinTapState::FirstHeld {
                                    code,
                                    scan_code,
                                    pressed_at: now,
                                };
                                KeyboardCaptureAction::Ignore
                            }
                        }
                        WinTapState::FirstHeld { .. } => KeyboardCaptureAction::Ignore,
                        WinTapState::FirstReleased {
                            released_at,
                            scan_code: prev_sc,
                        } => {
                            if now.saturating_duration_since(released_at)
                                <= Duration::from_millis(WIN_DOUBLE_TAP_RELEASE_MS)
                            {
                                self.win_state = WinTapState::Idle;
                                self.captured = false;
                                KeyboardCaptureAction::ExitCapture
                            } else {
                                self.win_state = WinTapState::FirstHeld {
                                    code,
                                    scan_code,
                                    pressed_at: now,
                                };
                                KeyboardCaptureAction::Emit(vec![
                                    (prev_sc, true),
                                    (prev_sc, false),
                                ])
                            }
                        }
                    }
                }
                ElementState::Released => match self.win_state {
                    WinTapState::FirstHeld {
                        code: held_code,
                        scan_code: held_sc,
                        ..
                    } if held_code == code => {
                        self.win_state = WinTapState::FirstReleased {
                            scan_code: held_sc,
                            released_at: now,
                        };
                        KeyboardCaptureAction::Ignore
                    }
                    _ => KeyboardCaptureAction::Emit(vec![(scan_code, false)]),
                },
            }
        } else {
            match state {
                ElementState::Pressed => match self.win_state {
                    WinTapState::FirstHeld {
                        scan_code: win_sc, ..
                    } => {
                        self.win_state = WinTapState::Idle;
                        KeyboardCaptureAction::Emit(vec![(win_sc, true), (scan_code, true)])
                    }
                    WinTapState::FirstReleased {
                        scan_code: win_sc, ..
                    } => {
                        self.win_state = WinTapState::Idle;
                        KeyboardCaptureAction::Emit(vec![
                            (win_sc, true),
                            (win_sc, false),
                            (scan_code, true),
                        ])
                    }
                    WinTapState::Idle => KeyboardCaptureAction::Emit(vec![(scan_code, true)]),
                },
                ElementState::Released => KeyboardCaptureAction::Emit(vec![(scan_code, false)]),
            }
        }
    }

    /// Flush any pending standalone Win key state before delivering a remote mouse click
    /// (so e.g. Win+Click works immediately without delay).
    pub(crate) fn on_pointer_click(&mut self) -> Vec<(u16, bool)> {
        if !self.captured {
            return Vec::new();
        }
        match self.win_state {
            WinTapState::FirstHeld { scan_code, .. } => {
                self.win_state = WinTapState::Idle;
                vec![(scan_code, true)]
            }
            WinTapState::FirstReleased { scan_code, .. } => {
                self.win_state = WinTapState::Idle;
                vec![(scan_code, true), (scan_code, false)]
            }
            WinTapState::Idle => Vec::new(),
        }
    }

    pub(crate) fn poll_timer(&mut self, now: Instant) -> Vec<(u16, bool)> {
        if !self.captured {
            self.win_state = WinTapState::Idle;
            return Vec::new();
        }
        match self.win_state {
            WinTapState::FirstHeld {
                scan_code,
                pressed_at,
                ..
            } if now >= pressed_at + Duration::from_millis(WIN_HOLD_FLUSH_MS) => {
                self.win_state = WinTapState::Idle;
                vec![(scan_code, true)]
            }
            WinTapState::FirstReleased {
                scan_code,
                released_at,
            } if now >= released_at + Duration::from_millis(WIN_DOUBLE_TAP_RELEASE_MS) => {
                self.win_state = WinTapState::Idle;
                vec![(scan_code, true), (scan_code, false)]
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SC_LWIN: u16 = 0xe05b;
    const SC_E: u16 = 0x0012;
    const SC_C: u16 = 0x002e;
    const SC_S: u16 = 0x001f;

    #[test]
    fn single_win_tap_emits_press_and_release_after_timeout() {
        let mut cap = KeyboardFocusCapture::new(true);
        let t0 = Instant::now();

        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Pressed,
                false,
                false,
                t0,
            ),
            KeyboardCaptureAction::Ignore
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Released,
                false,
                false,
                t0 + Duration::from_millis(50),
            ),
            KeyboardCaptureAction::Ignore
        );

        let before = t0 + Duration::from_millis(50 + WIN_DOUBLE_TAP_RELEASE_MS - 1);
        assert!(cap.poll_timer(before).is_empty());

        let after = t0 + Duration::from_millis(50 + WIN_DOUBLE_TAP_RELEASE_MS);
        assert_eq!(
            cap.poll_timer(after),
            vec![(SC_LWIN, true), (SC_LWIN, false)]
        );
        assert!(cap.is_captured());
        assert_eq!(cap.next_deadline(), None);
    }

    #[test]
    fn double_tap_win_exits_capture_without_emitting_win() {
        let mut cap = KeyboardFocusCapture::new(true);
        let t0 = Instant::now();

        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Pressed,
                false,
                false,
                t0,
            ),
            KeyboardCaptureAction::Ignore
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Released,
                false,
                false,
                t0 + Duration::from_millis(60),
            ),
            KeyboardCaptureAction::Ignore
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Pressed,
                false,
                false,
                t0 + Duration::from_millis(160),
            ),
            KeyboardCaptureAction::ExitCapture
        );
        assert!(!cap.is_captured());
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Released,
                false,
                false,
                t0 + Duration::from_millis(210),
            ),
            KeyboardCaptureAction::Ignore
        );
        assert!(cap.poll_timer(t0 + Duration::from_secs(1)).is_empty());
    }

    #[test]
    fn win_plus_e_combo_flushes_with_zero_delay_and_stays_captured() {
        let mut cap = KeyboardFocusCapture::new(true);
        let t0 = Instant::now();

        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Pressed,
                false,
                false,
                t0,
            ),
            KeyboardCaptureAction::Ignore
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::KeyE,
                SC_E,
                ElementState::Pressed,
                false,
                true,
                t0 + Duration::from_millis(20),
            ),
            KeyboardCaptureAction::Emit(vec![(SC_LWIN, true), (SC_E, true)])
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::KeyE,
                SC_E,
                ElementState::Released,
                false,
                true,
                t0 + Duration::from_millis(50),
            ),
            KeyboardCaptureAction::Emit(vec![(SC_E, false)])
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Released,
                false,
                false,
                t0 + Duration::from_millis(80),
            ),
            KeyboardCaptureAction::Emit(vec![(SC_LWIN, false)])
        );
        assert!(cap.is_captured());
    }

    #[test]
    fn modifier_held_before_win_forwards_immediately() {
        let mut cap = KeyboardFocusCapture::new(true);
        let t0 = Instant::now();

        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Pressed,
                false,
                true,
                t0,
            ),
            KeyboardCaptureAction::Emit(vec![(SC_LWIN, true)])
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::KeyS,
                SC_S,
                ElementState::Pressed,
                false,
                true,
                t0 + Duration::from_millis(10),
            ),
            KeyboardCaptureAction::Emit(vec![(SC_S, true)])
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Released,
                false,
                true,
                t0 + Duration::from_millis(40),
            ),
            KeyboardCaptureAction::Emit(vec![(SC_LWIN, false)])
        );
    }

    #[test]
    fn holding_win_past_hold_threshold_flushes_press() {
        let mut cap = KeyboardFocusCapture::new(true);
        let t0 = Instant::now();

        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Pressed,
                false,
                false,
                t0,
            ),
            KeyboardCaptureAction::Ignore
        );
        assert!(cap
            .poll_timer(t0 + Duration::from_millis(WIN_HOLD_FLUSH_MS - 1))
            .is_empty());
        assert_eq!(
            cap.poll_timer(t0 + Duration::from_millis(WIN_HOLD_FLUSH_MS)),
            vec![(SC_LWIN, true)]
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Released,
                false,
                false,
                t0 + Duration::from_millis(WIN_HOLD_FLUSH_MS + 40),
            ),
            KeyboardCaptureAction::Emit(vec![(SC_LWIN, false)])
        );
    }

    #[test]
    fn single_win_tap_followed_immediately_by_key_flushes_in_order() {
        let mut cap = KeyboardFocusCapture::new(true);
        let t0 = Instant::now();

        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Pressed,
                false,
                false,
                t0,
            ),
            KeyboardCaptureAction::Ignore
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::SuperLeft,
                SC_LWIN,
                ElementState::Released,
                false,
                false,
                t0 + Duration::from_millis(40),
            ),
            KeyboardCaptureAction::Ignore
        );
        assert_eq!(
            cap.on_key_event(
                KeyCode::KeyC,
                SC_C,
                ElementState::Pressed,
                false,
                false,
                t0 + Duration::from_millis(90),
            ),
            KeyboardCaptureAction::Emit(vec![
                (SC_LWIN, true),
                (SC_LWIN, false),
                (SC_C, true),
            ])
        );
    }

    #[test]
    fn uncaptured_ignores_keys_until_reentered() {
        let mut cap = KeyboardFocusCapture::new(false);
        let t0 = Instant::now();

        assert_eq!(
            cap.on_key_event(KeyCode::KeyC, SC_C, ElementState::Pressed, false, false, t0),
            KeyboardCaptureAction::Ignore
        );
        assert!(cap.enter_capture());
        assert!(!cap.enter_capture());
        assert_eq!(
            cap.on_key_event(KeyCode::KeyC, SC_C, ElementState::Pressed, false, false, t0),
            KeyboardCaptureAction::Emit(vec![(SC_C, true)])
        );
        assert!(cap.exit_capture());
        assert!(!cap.is_captured());
    }
}

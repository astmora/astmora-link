//! Local capture lifecycle and lossless fractional relative-motion conversion.

use winit::event::ElementState;
use winit::keyboard::{KeyCode, ModifiersState};
use wire::input::InputEvent;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Shortcut {
    Forward,
    Consume,
    ToggleCapture,
    CycleDisplay,
    FitResolution,
    CycleAudioMode,
    ToggleScreenOff,
    ToggleAlwaysOnTop,
    SplitForegroundApp,
    CycleFitMode,
    CycleBitrate,
    CycleFps,
}

#[derive(Default)]
pub(crate) struct MouseCapture {
    focused: bool,
    captured: bool,
    modifiers: ModifiersState,
    shortcut_down: Option<KeyCode>,
    remainder: (f64, f64),
}

impl MouseCapture {
    pub(crate) fn focused(&self) -> bool {
        self.focused
    }

    pub(crate) fn captured(&self) -> bool {
        self.captured
    }

    pub(crate) fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            self.set_captured(false);
            self.modifiers = ModifiersState::empty();
            self.shortcut_down = None;
        }
    }

    /// Call only after the OS grab succeeds, or when releasing the grab.
    pub(crate) fn set_captured(&mut self, captured: bool) {
        self.captured = captured && self.focused;
        self.remainder = (0.0, 0.0);
    }

    pub(crate) fn set_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    pub(crate) fn modifiers(&self) -> ModifiersState {
        self.modifiers
    }

    /// Consume both halves of local Ctrl+Alt+{M,D,R,A,O,T,N} shortcuts, including repeats and
    /// releases after modifiers have been lifted. Synthetic focus events never fire.
    pub(crate) fn shortcut(
        &mut self,
        code: KeyCode,
        state: ElementState,
        repeat: bool,
        synthetic: bool,
    ) -> Shortcut {
        if self.shortcut_down == Some(code) {
            if state == ElementState::Released {
                self.shortcut_down = None;
            }
            return Shortcut::Consume;
        }
        if !matches!(
            code,
            KeyCode::KeyM
                | KeyCode::KeyD
                | KeyCode::KeyR
                | KeyCode::KeyA
                | KeyCode::KeyO
                | KeyCode::KeyT
                | KeyCode::KeyN
                | KeyCode::KeyF
                | KeyCode::KeyB
                | KeyCode::KeyP
        ) {
            return Shortcut::Forward;
        }
        if state == ElementState::Pressed
            && self.modifiers.control_key()
            && self.modifiers.alt_key()
        {
            self.shortcut_down = Some(code);
            if !self.focused || repeat || synthetic {
                return Shortcut::Consume;
            }
            return match code {
                KeyCode::KeyM => Shortcut::ToggleCapture,
                KeyCode::KeyD => Shortcut::CycleDisplay,
                KeyCode::KeyR => Shortcut::FitResolution,
                KeyCode::KeyA => Shortcut::CycleAudioMode,
                KeyCode::KeyO => Shortcut::ToggleScreenOff,
                KeyCode::KeyT => Shortcut::ToggleAlwaysOnTop,
                KeyCode::KeyN => Shortcut::SplitForegroundApp,
                KeyCode::KeyF => Shortcut::CycleFitMode,
                KeyCode::KeyB => Shortcut::CycleBitrate,
                KeyCode::KeyP => Shortcut::CycleFps,
                _ => unreachable!(),
            };
        }
        Shortcut::Forward
    }

    pub(crate) fn motion(&mut self, dx: f64, dy: f64) -> Option<InputEvent> {
        if !self.focused || !self.captured || !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        let dx = take_whole(&mut self.remainder.0, dx);
        let dy = take_whole(&mut self.remainder.1, dy);
        (dx != 0 || dy != 0).then_some(InputEvent::RelativePointer { dx, dy })
    }
}

fn take_whole(remainder: &mut f64, delta: f64) -> i32 {
    // Saturation discards impossible overflow instead of replaying a huge backlog.
    let total = (*remainder + delta).clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    let whole = total.trunc() as i32;
    *remainder = total - f64::from(whole);
    whole
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured() -> MouseCapture {
        let mut mouse = MouseCapture::default();
        mouse.set_focused(true);
        mouse.set_captured(true);
        mouse
    }

    #[test]
    fn fractional_motion_conserves_both_signed_axes_over_many_events() {
        let mut mouse = captured();
        let (mut x, mut y) = (0, 0);
        for _ in 0..1000 {
            if let Some(InputEvent::RelativePointer { dx, dy }) = mouse.motion(0.25, -0.75) {
                x += dx;
                y += dy;
            }
        }
        assert_eq!((x, y), (250, -750));
        assert_eq!(mouse.motion(0.0, 0.0), None);
    }

    #[test]
    fn direction_reversal_preserves_subunit_motion() {
        let mut mouse = captured();
        assert_eq!(mouse.motion(0.75, -0.75), None);
        assert_eq!(mouse.motion(-0.5, 0.5), None);
        assert_eq!(
            mouse.motion(0.75, -0.75),
            Some(InputEvent::RelativePointer { dx: 1, dy: -1 })
        );
    }

    #[test]
    fn focus_loss_releases_capture_and_discards_fractional_motion() {
        let mut mouse = captured();
        assert_eq!(mouse.motion(0.75, 0.75), None);
        mouse.set_focused(false);
        assert!(!mouse.captured());
        assert_eq!(mouse.motion(20.0, 20.0), None);
        mouse.set_focused(true);
        assert_eq!(mouse.motion(20.0, 20.0), None);
        mouse.set_captured(true);
        assert_eq!(mouse.motion(0.25, 0.25), None);
        mouse.set_captured(false);
        mouse.set_captured(true);
        assert_eq!(mouse.motion(0.75, 0.75), None);
    }

    #[test]
    fn capture_requires_focus() {
        let mut mouse = MouseCapture::default();
        mouse.set_captured(true);
        assert!(!mouse.captured());
        assert_eq!(mouse.motion(3.0, 4.0), None);
    }

    #[test]
    fn nonfinite_motion_does_not_poison_fractional_state() {
        let mut mouse = captured();
        assert_eq!(mouse.motion(0.5, -0.5), None);
        for delta in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(mouse.motion(delta, 1.0), None);
            assert_eq!(mouse.motion(1.0, delta), None);
        }
        assert_eq!(
            mouse.motion(0.5, -0.5),
            Some(InputEvent::RelativePointer { dx: 1, dy: -1 })
        );
    }

    #[test]
    fn out_of_range_motion_saturates_without_a_backlog() {
        let mut mouse = captured();
        assert_eq!(
            mouse.motion(f64::MAX, -f64::MAX),
            Some(InputEvent::RelativePointer {
                dx: i32::MAX,
                dy: i32::MIN
            })
        );
        assert_eq!(mouse.motion(0.0, 0.0), None);
        assert_eq!(
            mouse.motion(-1.0, 1.0),
            Some(InputEvent::RelativePointer { dx: -1, dy: 1 })
        );
    }

    #[test]
    fn shortcut_consumes_repeat_and_release_even_after_modifiers_change() {
        let mut mouse = captured();
        mouse.set_modifiers(ModifiersState::CONTROL | ModifiersState::ALT);
        assert_eq!(
            mouse.shortcut(KeyCode::KeyM, ElementState::Pressed, false, false),
            Shortcut::ToggleCapture
        );
        // Releasing capture resets only motion state, not the held shortcut.
        mouse.set_captured(false);
        assert_eq!(
            mouse.shortcut(KeyCode::KeyM, ElementState::Pressed, true, false),
            Shortcut::Consume
        );
        mouse.set_modifiers(ModifiersState::empty());
        assert_eq!(
            mouse.shortcut(KeyCode::KeyM, ElementState::Released, false, false),
            Shortcut::Consume
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyM, ElementState::Pressed, false, false),
            Shortcut::Forward
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyM, ElementState::Released, false, false),
            Shortcut::Forward
        );
    }

    #[test]
    fn synthetic_focus_keys_and_unfocused_shortcuts_never_capture() {
        for (focus, repeat, synthetic) in [
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let mut mouse = MouseCapture::default();
            mouse.set_focused(focus);
            mouse.set_modifiers(ModifiersState::CONTROL | ModifiersState::ALT);
            assert_eq!(
                mouse.shortcut(KeyCode::KeyM, ElementState::Pressed, repeat, synthetic),
                Shortcut::Consume
            );
            assert!(!mouse.captured());
        }
    }

    #[test]
    fn display_and_resolution_shortcuts_fire_and_consume_release() {
        let mut mouse = MouseCapture::default();
        mouse.set_focused(true);
        mouse.set_modifiers(ModifiersState::CONTROL | ModifiersState::ALT);
        assert_eq!(
            mouse.shortcut(KeyCode::KeyD, ElementState::Pressed, false, false),
            Shortcut::CycleDisplay
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyD, ElementState::Pressed, true, false),
            Shortcut::Consume
        );
        mouse.set_modifiers(ModifiersState::empty());
        assert_eq!(
            mouse.shortcut(KeyCode::KeyD, ElementState::Released, false, false),
            Shortcut::Consume
        );

        mouse.set_modifiers(ModifiersState::CONTROL | ModifiersState::ALT);
        assert_eq!(
            mouse.shortcut(KeyCode::KeyR, ElementState::Pressed, false, false),
            Shortcut::FitResolution
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyR, ElementState::Released, false, false),
            Shortcut::Consume
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyR, ElementState::Released, false, false),
            Shortcut::Forward
        );

        mouse.set_modifiers(ModifiersState::CONTROL | ModifiersState::ALT);
        assert_eq!(
            mouse.shortcut(KeyCode::KeyA, ElementState::Pressed, false, false),
            Shortcut::CycleAudioMode
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyA, ElementState::Released, false, false),
            Shortcut::Consume
        );
    }

    #[test]
    fn phone_shortcuts_fire_and_consume_release() {
        let mut mouse = MouseCapture::default();
        mouse.set_focused(true);
        mouse.set_modifiers(ModifiersState::CONTROL | ModifiersState::ALT);
        assert_eq!(
            mouse.shortcut(KeyCode::KeyO, ElementState::Pressed, false, false),
            Shortcut::ToggleScreenOff
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyO, ElementState::Released, false, false),
            Shortcut::Consume
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyT, ElementState::Pressed, false, false),
            Shortcut::ToggleAlwaysOnTop
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyT, ElementState::Released, false, false),
            Shortcut::Consume
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyN, ElementState::Pressed, false, false),
            Shortcut::SplitForegroundApp
        );
        assert_eq!(
            mouse.shortcut(KeyCode::KeyN, ElementState::Released, false, false),
            Shortcut::Consume
        );
    }
}

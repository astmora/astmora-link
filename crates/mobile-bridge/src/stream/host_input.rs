//! 被控端输入翻译：将桌面/手机主控的实时指针、滚轮、键位与文本编辑事件映射为 Android 无障碍动作。

use super::coords;
use wire::input::{InputEvent, MouseButton};

pub const EDIT_OP_INSERT_CHAR: u32 = 1;
pub const EDIT_OP_BACKSPACE: u32 = 2;
pub const EDIT_OP_FORWARD_DELETE: u32 = 3;
pub const EDIT_OP_ENTER: u32 = 4;
pub const EDIT_OP_PASTE: u32 = 5;
pub const EDIT_OP_COPY: u32 = 6;
pub const EDIT_OP_CUT: u32 = 7;
pub const EDIT_OP_SELECT_ALL: u32 = 8;
pub const EDIT_OP_DPAD_UP: u32 = 9;
pub const EDIT_OP_DPAD_DOWN: u32 = 10;
pub const EDIT_OP_DPAD_LEFT: u32 = 11;
pub const EDIT_OP_DPAD_RIGHT: u32 = 12;
pub const EDIT_OP_TAB: u32 = 13;
pub const EDIT_OP_PAGE_UP: u32 = 14;
pub const EDIT_OP_PAGE_DOWN: u32 = 15;
pub const EDIT_OP_MOVE_END: u32 = 16;
pub const EDIT_OP_MOVE_HOME: u32 = 17;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidHostAction {
    Tap {
        x: u32,
        y: u32,
        duration_ms: u32,
    },
    Swipe {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        duration_ms: u32,
    },
    /// `1` = Back, `2` = Home, `3` = Recents, `4` = Notifications, `5` = QuickSettings,
    /// `6` = ToggleScreenPower, `7` = ScreenOff, `8` = ScreenOn, `9` = Rotate,
    /// `10` = VolumeUp, `11` = VolumeDown, `12` = Power
    Global { action: u32 },
    TouchDown {
        x: u32,
        y: u32,
    },
    TouchMove {
        x: u32,
        y: u32,
    },
    TouchUp {
        x: u32,
        y: u32,
    },
    TouchCancel,
    Wheel {
        x: u32,
        y: u32,
        dy: i32,
    },
    /// `op`: `EDIT_OP_*`；`codepoint` 仅 `EDIT_OP_INSERT_CHAR` 使用。
    Edit {
        op: u32,
        codepoint: u32,
    },
    /// 双指缩放（Ctrl + 滚轮）：以 `(x, y)` 为中心，`delta > 0` 放大，`delta < 0` 缩小。
    Pinch {
        x: u32,
        y: u32,
        delta: i32,
    },
}

pub fn from_phone_action(action: session::control::PhoneAction) -> AndroidHostAction {
    use session::control::PhoneAction;
    let code = match action {
        PhoneAction::Back => 1,
        PhoneAction::Home => 2,
        PhoneAction::Recents => 3,
        PhoneAction::Notifications => 4,
        PhoneAction::QuickSettings => 5,
        PhoneAction::ToggleScreenPower => 6,
        PhoneAction::ScreenOff => 7,
        PhoneAction::ScreenOn => 8,
        PhoneAction::Rotate => 9,
        PhoneAction::VolumeUp => 10,
        PhoneAction::VolumeDown => 11,
        PhoneAction::Power => 12,
    };
    AndroidHostAction::Global { action: code }
}

pub struct AndroidInputTranslator {
    enc_w: u32,
    enc_h: u32,
    phys_w: u32,
    phys_h: u32,
    last_norm: Option<(u16, u16)>,
    last_phys: Option<(u32, u32)>,
    left_down: Option<(u32, u32)>,
    ctrl_down: bool,
    shift_down: bool,
    alt_down: bool,
}

impl AndroidInputTranslator {
    pub fn new(enc_w: u32, enc_h: u32, phys_w: u32, phys_h: u32) -> Self {
        let phys_w = phys_w.max(1);
        let phys_h = phys_h.max(1);
        Self {
            enc_w: enc_w.max(1),
            enc_h: enc_h.max(1),
            phys_w,
            phys_h,
            last_norm: None,
            last_phys: Some((phys_w / 2, phys_h / 2)),
            left_down: None,
            ctrl_down: false,
            shift_down: false,
            alt_down: false,
        }
    }

    pub fn update_geometry(
        &mut self,
        enc_w: u32,
        enc_h: u32,
        phys_w: u32,
        phys_h: u32,
    ) -> Option<AndroidHostAction> {
        self.enc_w = enc_w.max(1);
        self.enc_h = enc_h.max(1);
        self.phys_w = phys_w.max(1);
        self.phys_h = phys_h.max(1);
        self.last_norm = None;
        self.last_phys = Some((self.phys_w / 2, self.phys_h / 2));
        if self.left_down.take().is_some() {
            Some(AndroidHostAction::TouchCancel)
        } else {
            None
        }
    }

    fn current_phys(&self) -> Option<(u32, u32)> {
        self.last_norm
            .and_then(|(x, y)| {
                coords::normalized_to_physical(
                    x,
                    y,
                    self.enc_w,
                    self.enc_h,
                    self.phys_w,
                    self.phys_h,
                )
            })
            .or(self.last_phys)
    }

    fn maybe_move_while_down(&mut self, nx: u32, ny: u32) -> Option<AndroidHostAction> {
        let (lx, ly) = self.left_down?;
        if nx.abs_diff(lx) + ny.abs_diff(ly) >= 2 {
            self.left_down = Some((nx, ny));
            Some(AndroidHostAction::TouchMove { x: nx, y: ny })
        } else {
            None
        }
    }

    pub fn handle_event(&mut self, event: InputEvent) -> Option<AndroidHostAction> {
        match event {
            InputEvent::Pointer { x, y } => {
                self.last_norm = Some((x, y));
                if let Some((nx, ny)) = coords::normalized_to_physical(
                    x,
                    y,
                    self.enc_w,
                    self.enc_h,
                    self.phys_w,
                    self.phys_h,
                ) {
                    self.last_phys = Some((nx, ny));
                    return self.maybe_move_while_down(nx, ny);
                }
                None
            }
            InputEvent::RelativePointer { dx, dy } => {
                self.last_norm = None;
                let cur = self.last_phys.unwrap_or((self.phys_w / 2, self.phys_h / 2));
                let nx = (cur.0 as i64 + i64::from(dx)).clamp(0, i64::from(self.phys_w - 1)) as u32;
                let ny = (cur.1 as i64 + i64::from(dy)).clamp(0, i64::from(self.phys_h - 1)) as u32;
                self.last_phys = Some((nx, ny));
                self.maybe_move_while_down(nx, ny)
            }
            InputEvent::Button {
                button: MouseButton::Left,
                pressed: true,
            } => {
                let (px, py) = self.current_phys()?;
                self.last_phys = Some((px, py));
                self.left_down = Some((px, py));
                Some(AndroidHostAction::TouchDown { x: px, y: py })
            }
            InputEvent::Button {
                button: MouseButton::Left,
                pressed: false,
            } => {
                let (lx, ly) = self.left_down.take()?;
                let (ux, uy) = self.current_phys().unwrap_or((lx, ly));
                self.last_phys = Some((ux, uy));
                Some(AndroidHostAction::TouchUp { x: ux, y: uy })
            }
            InputEvent::Button {
                button: MouseButton::Right | MouseButton::Back,
                pressed: false,
            } => Some(AndroidHostAction::Global { action: 1 }),
            InputEvent::Button {
                button: MouseButton::Middle,
                pressed: false,
            } => Some(AndroidHostAction::Global { action: 2 }),
            InputEvent::Wheel { delta } if delta != 0 => {
                let (cx, cy) = self
                    .current_phys()
                    .unwrap_or((self.phys_w / 2, self.phys_h / 2));
                if self.ctrl_down && !self.alt_down {
                    return Some(AndroidHostAction::Pinch {
                        x: cx,
                        y: cy,
                        delta: i32::from(delta),
                    });
                }
                let max_step = i32::try_from((self.phys_h / 3).max(90)).unwrap_or(800);
                let raw_mag = (u32::from(delta.unsigned_abs()) * self.phys_h) / 1080;
                let min_step = (self.phys_h / 9).max(90);
                let mag = i32::try_from(raw_mag.max(min_step))
                    .unwrap_or(max_step)
                    .clamp(90, max_step);
                // 向上滚轮 = 内容下滑（手指往下拉 dy > 0）；向下滚轮 = 内容上滚（手指往上推 dy < 0）
                let dy = if delta > 0 { mag } else { -mag };
                Some(AndroidHostAction::Wheel { x: cx, y: cy, dy })
            }
            InputEvent::Key {
                scan_code,
                pressed: true,
            } => {
                match scan_code {
                    0x001d | 0xe01d => {
                        self.ctrl_down = true;
                        None
                    }
                    0x002a | 0x0036 => {
                        self.shift_down = true;
                        None
                    }
                    0x0038 | 0xe038 => {
                        self.alt_down = true;
                        None
                    }
                    0x0001 => Some(AndroidHostAction::Global { action: 1 }), // Esc -> Back
                    0xe04b if self.alt_down => Some(AndroidHostAction::Global { action: 1 }), // Alt+Left -> Back
                    0xe048 if self.ctrl_down && self.alt_down => {
                        Some(AndroidHostAction::Global { action: 10 })
                    } // Ctrl+Alt+Up -> VolumeUp
                    0xe050 if self.ctrl_down && self.alt_down => {
                        Some(AndroidHostAction::Global { action: 11 })
                    } // Ctrl+Alt+Down -> VolumeDown
                    0xe05b | 0xe05c | 0xe047 => Some(AndroidHostAction::Global { action: 2 }), // Super/Home -> Home
                    0x003d => Some(AndroidHostAction::Global { action: 3 }), // F3 -> Recents
                    0x000f if self.ctrl_down => Some(AndroidHostAction::Global { action: 3 }), // Ctrl+Tab -> Recents
                    0x003e => Some(AndroidHostAction::Global { action: 4 }), // F4 -> Notifications
                    0x003f => Some(AndroidHostAction::Global { action: 5 }), // F5 -> QuickSettings
                    0x0041 if !self.ctrl_down && !self.alt_down => {
                        Some(AndroidHostAction::Global { action: 11 })
                    } // F7 -> VolumeDown
                    0x0042 if !self.ctrl_down && !self.alt_down => {
                        Some(AndroidHostAction::Global { action: 10 })
                    } // F8 -> VolumeUp
                    0x0043 if !self.ctrl_down && !self.alt_down => {
                        Some(AndroidHostAction::Global { action: 6 })
                    } // F9 -> ToggleScreenPower (息屏控机)
                    0x002f if self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_PASTE,
                        codepoint: 0,
                    }),
                    0x002e if self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_COPY,
                        codepoint: 0,
                    }),
                    0x002d if self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_CUT,
                        codepoint: 0,
                    }),
                    0x001e if self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_SELECT_ALL,
                        codepoint: 0,
                    }),
                    0x000e if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_BACKSPACE,
                        codepoint: 0,
                    }),
                    0xe053 if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_FORWARD_DELETE,
                        codepoint: 0,
                    }),
                    0x001c | 0xe01c if !self.ctrl_down && !self.alt_down => {
                        Some(AndroidHostAction::Edit {
                            op: EDIT_OP_ENTER,
                            codepoint: 0,
                        })
                    }
                    0xe048 if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_DPAD_UP,
                        codepoint: 0,
                    }),
                    0xe050 if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_DPAD_DOWN,
                        codepoint: 0,
                    }),
                    0xe04b if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_DPAD_LEFT,
                        codepoint: 0,
                    }),
                    0xe04d if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_DPAD_RIGHT,
                        codepoint: 0,
                    }),
                    0x000f if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_TAB,
                        codepoint: 0,
                    }),
                    0xe049 if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_PAGE_UP,
                        codepoint: 0,
                    }),
                    0xe051 if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_PAGE_DOWN,
                        codepoint: 0,
                    }),
                    0xe04f if !self.ctrl_down && !self.alt_down => Some(AndroidHostAction::Edit {
                        op: EDIT_OP_MOVE_END,
                        codepoint: 0,
                    }),
                    _ if !self.ctrl_down && !self.alt_down => {
                        scan_code_to_ascii(scan_code, self.shift_down).map(|ch| {
                            AndroidHostAction::Edit {
                                op: EDIT_OP_INSERT_CHAR,
                                codepoint: u32::from(ch),
                            }
                        })
                    }
                    _ => None,
                }
            }
            InputEvent::Key {
                scan_code,
                pressed: false,
            } => {
                match scan_code {
                    0x001d | 0xe01d => self.ctrl_down = false,
                    0x002a | 0x0036 => self.shift_down = false,
                    0x0038 | 0xe038 => self.alt_down = false,
                    _ => {}
                }
                None
            }
            InputEvent::Reset => {
                self.ctrl_down = false;
                self.shift_down = false;
                self.alt_down = false;
                if self.left_down.take().is_some() {
                    Some(AndroidHostAction::TouchCancel)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

fn scan_code_to_ascii(scan_code: u16, shift: bool) -> Option<char> {
    let ch = match scan_code {
        0x0002 => if shift { '!' } else { '1' },
        0x0003 => if shift { '@' } else { '2' },
        0x0004 => if shift { '#' } else { '3' },
        0x0005 => if shift { '$' } else { '4' },
        0x0006 => if shift { '%' } else { '5' },
        0x0007 => if shift { '^' } else { '6' },
        0x0008 => if shift { '&' } else { '7' },
        0x0009 => if shift { '*' } else { '8' },
        0x000a => if shift { '(' } else { '9' },
        0x000b => if shift { ')' } else { '0' },
        0x000c => if shift { '_' } else { '-' },
        0x000d => if shift { '+' } else { '=' },
        0x0010 => if shift { 'Q' } else { 'q' },
        0x0011 => if shift { 'W' } else { 'w' },
        0x0012 => if shift { 'E' } else { 'e' },
        0x0013 => if shift { 'R' } else { 'r' },
        0x0014 => if shift { 'T' } else { 't' },
        0x0015 => if shift { 'Y' } else { 'y' },
        0x0016 => if shift { 'U' } else { 'u' },
        0x0017 => if shift { 'I' } else { 'i' },
        0x0018 => if shift { 'O' } else { 'o' },
        0x0019 => if shift { 'P' } else { 'p' },
        0x001a => if shift { '{' } else { '[' },
        0x001b => if shift { '}' } else { ']' },
        0x001e => if shift { 'A' } else { 'a' },
        0x001f => if shift { 'S' } else { 's' },
        0x0020 => if shift { 'D' } else { 'd' },
        0x0021 => if shift { 'F' } else { 'f' },
        0x0022 => if shift { 'G' } else { 'g' },
        0x0023 => if shift { 'H' } else { 'h' },
        0x0024 => if shift { 'J' } else { 'j' },
        0x0025 => if shift { 'K' } else { 'k' },
        0x0026 => if shift { 'L' } else { 'l' },
        0x0027 => if shift { ':' } else { ';' },
        0x0028 => if shift { '"' } else { '\'' },
        0x0029 => if shift { '~' } else { '`' },
        0x002b => if shift { '|' } else { '\\' },
        0x002c => if shift { 'Z' } else { 'z' },
        0x002d => if shift { 'X' } else { 'x' },
        0x002e => if shift { 'C' } else { 'c' },
        0x002f => if shift { 'V' } else { 'v' },
        0x0030 => if shift { 'B' } else { 'b' },
        0x0031 => if shift { 'N' } else { 'n' },
        0x0032 => if shift { 'M' } else { 'm' },
        0x0033 => if shift { '<' } else { ',' },
        0x0034 => if shift { '>' } else { '.' },
        0x0035 => if shift { '?' } else { '/' },
        0x0039 => ' ',
        0x0037 => '*',
        0x0047 => '7',
        0x0048 => '8',
        0x0049 => '9',
        0x004a => '-',
        0x004b => '4',
        0x004c => '5',
        0x004d => '6',
        0x004e => '+',
        0x004f => '1',
        0x0050 => '2',
        0x0051 => '3',
        0x0052 => '0',
        0x0053 => '.',
        0xe035 => '/',
        _ => return None,
    };
    Some(ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_realtime_touch_drag_wheel_globals_editing_and_reset() {
        let mut tr = AndroidInputTranslator::new(1088, 2400, 1440, 3200);

        // 1. 实时按下 -> 移动阈值过滤 -> 实时移动 -> 松开
        assert_eq!(
            tr.handle_event(InputEvent::Pointer { x: 32768, y: 32768 }),
            None
        );
        let down = tr.handle_event(InputEvent::Button {
            button: MouseButton::Left,
            pressed: true,
        });
        let (dx0, dy0) = match down {
            Some(AndroidHostAction::TouchDown { x, y }) => {
                assert!((x as i32 - 720).abs() <= 4);
                assert!((y as i32 - 1600).abs() <= 4);
                (x, y)
            }
            other => panic!("expected TouchDown, got {other:?}"),
        };
        // 微小抖动 (1 px) 抑制
        assert_eq!(
            tr.handle_event(InputEvent::RelativePointer { dx: 1, dy: 0 }),
            None
        );
        // 明显移动产出实时 TouchMove
        match tr.handle_event(InputEvent::RelativePointer { dx: 20, dy: -30 }) {
            Some(AndroidHostAction::TouchMove { x, y }) => {
                assert!(x > dx0 && y < dy0);
            }
            other => panic!("expected TouchMove, got {other:?}"),
        }
        match tr.handle_event(InputEvent::Button {
            button: MouseButton::Left,
            pressed: false,
        }) {
            Some(AndroidHostAction::TouchUp { x, y }) => {
                assert!(x > dx0 && y < dy0);
            }
            other => panic!("expected TouchUp, got {other:?}"),
        }

        // 2. 滚轮顺滑步进（向下滚轮 -> 负 dy）
        match tr.handle_event(InputEvent::Wheel { delta: -120 }) {
            Some(AndroidHostAction::Wheel { dy, .. }) => {
                assert!(dy <= -90 && dy >= -(3200 / 3));
            }
            other => panic!("expected Wheel, got {other:?}"),
        }

        // 3. 系统导航与键盘输入/快捷键
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x0001,
                pressed: true,
            }),
            Some(AndroidHostAction::Global { action: 1 })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x003e,
                pressed: true,
            }),
            Some(AndroidHostAction::Global { action: 4 })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x003f,
                pressed: true,
            }),
            Some(AndroidHostAction::Global { action: 5 })
        );

        // Shift + 'a' -> 'A'
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x002a,
                pressed: true,
            }),
            None
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x001e,
                pressed: true,
            }),
            Some(AndroidHostAction::Edit {
                op: EDIT_OP_INSERT_CHAR,
                codepoint: u32::from('A'),
            })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x002a,
                pressed: false,
            }),
            None
        );
        // Ctrl+V -> Paste, Backspace, Enter
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x001d,
                pressed: true,
            }),
            None
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x002f,
                pressed: true,
            }),
            Some(AndroidHostAction::Edit {
                op: EDIT_OP_PASTE,
                codepoint: 0,
            })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x001d,
                pressed: false,
            }),
            None
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x000e,
                pressed: true,
            }),
            Some(AndroidHostAction::Edit {
                op: EDIT_OP_BACKSPACE,
                codepoint: 0,
            })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x001c,
                pressed: true,
            }),
            Some(AndroidHostAction::Edit {
                op: EDIT_OP_ENTER,
                codepoint: 0,
            })
        );

        // 4. Reset 在按住时产出 TouchCancel 并清零修饰键，之后松开左键不误发 TouchUp
        assert!(matches!(
            tr.handle_event(InputEvent::Button {
                button: MouseButton::Left,
                pressed: true,
            }),
            Some(AndroidHostAction::TouchDown { .. })
        ));
        assert_eq!(
            tr.handle_event(InputEvent::Reset),
            Some(AndroidHostAction::TouchCancel)
        );
        assert_eq!(
            tr.handle_event(InputEvent::Button {
                button: MouseButton::Left,
                pressed: false,
            }),
            None
        );

        // 5. PhoneAction 全局控制码映射
        use session::control::PhoneAction;
        assert_eq!(
            from_phone_action(PhoneAction::Back),
            AndroidHostAction::Global { action: 1 }
        );
        assert_eq!(
            from_phone_action(PhoneAction::ScreenOff),
            AndroidHostAction::Global { action: 7 }
        );
        assert_eq!(
            from_phone_action(PhoneAction::ScreenOn),
            AndroidHostAction::Global { action: 8 }
        );
        assert_eq!(
            from_phone_action(PhoneAction::Rotate),
            AndroidHostAction::Global { action: 9 }
        );
        assert_eq!(
            from_phone_action(PhoneAction::Power),
            AndroidHostAction::Global { action: 12 }
        );

        // 6. Ctrl+滚轮 -> 双指缩放 Pinch，方向键/Tab/翻页/音量快捷键
        tr.handle_event(InputEvent::Pointer { x: 32768, y: 32768 });
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x001d,
                pressed: true,
            }),
            None
        );
        match tr.handle_event(InputEvent::Wheel { delta: 120 }) {
            Some(AndroidHostAction::Pinch { x, y, delta }) => {
                assert!((x as i32 - 720).abs() <= 4);
                assert!((y as i32 - 1600).abs() <= 4);
                assert_eq!(delta, 120);
            }
            other => panic!("expected Pinch, got {other:?}"),
        }
        // Ctrl+Alt+Up -> VolumeUp
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x0038,
                pressed: true,
            }),
            None
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0xe048,
                pressed: true,
            }),
            Some(AndroidHostAction::Global { action: 10 })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0xe050,
                pressed: true,
            }),
            Some(AndroidHostAction::Global { action: 11 })
        );
        tr.handle_event(InputEvent::Reset);
        // 普通方向键与 Tab / PageDown / End / F7 / F8
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0xe04b,
                pressed: true,
            }),
            Some(AndroidHostAction::Edit {
                op: EDIT_OP_DPAD_LEFT,
                codepoint: 0,
            })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x000f,
                pressed: true,
            }),
            Some(AndroidHostAction::Edit {
                op: EDIT_OP_TAB,
                codepoint: 0,
            })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0xe051,
                pressed: true,
            }),
            Some(AndroidHostAction::Edit {
                op: EDIT_OP_PAGE_DOWN,
                codepoint: 0,
            })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x0041,
                pressed: true,
            }),
            Some(AndroidHostAction::Global { action: 11 })
        );
        assert_eq!(
            tr.handle_event(InputEvent::Key {
                scan_code: 0x0042,
                pressed: true,
            }),
            Some(AndroidHostAction::Global { action: 10 })
        );
    }
}

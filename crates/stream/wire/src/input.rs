//! Compact, version-1 input events carried in `Kind::Input` datagrams.
//!
//! Absolute coordinates are normalized to the primary desktop range (0..=65535).
//! Relative pointer deltas are signed device units, independent of desktop size.
//! Keyboard scan codes use the IBM Set-1 byte, with `0xE0` in the high byte
//! for extended keys. All multi-byte fields are little-endian.

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Right = 2,
    Middle = 3,
    Back = 4,
    Forward = 5,
}

impl TryFrom<u8> for MouseButton {
    type Error = ();

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Left),
            2 => Ok(Self::Right),
            3 => Ok(Self::Middle),
            4 => Ok(Self::Back),
            5 => Ok(Self::Forward),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputEvent {
    Key {
        scan_code: u16,
        pressed: bool,
    },
    Pointer {
        x: u16,
        y: u16,
    },
    /// Signed relative movement. Each delta contributes; do not coalesce by replacement.
    RelativePointer {
        dx: i32,
        dy: i32,
    },
    Button {
        button: MouseButton,
        pressed: bool,
    },
    /// Windows wheel delta units (120 per conventional wheel notch).
    Wheel {
        delta: i16,
    },
    /// Release all held keys/buttons. Sent on focus loss and disconnect.
    Reset,
}

const KEY: u8 = 0x01;
const POINTER: u8 = 0x02;
const BUTTON: u8 = 0x03;
const WHEEL: u8 = 0x04;
const RESET: u8 = 0x05;
const RELATIVE_POINTER: u8 = 0x06;

/// Reliable edges use their own sequence, independent of packet/nonces.
/// Retries must be resealed as fresh outer packets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReliableInput {
    Transition { seq: u64, event: InputEvent },
    Ack { through: u64 },
}

impl InputEvent {
    pub fn is_transition(self) -> bool {
        matches!(self, Self::Key { .. } | Self::Button { .. } | Self::Reset)
    }
}

impl ReliableInput {
    /// Invalid sequences or realtime events have no reliable encoding.
    pub fn encode(self) -> Option<Vec<u8>> {
        match self {
            Self::Transition { seq, event }
                if seq != 0 && seq != u64::MAX && event.is_transition() =>
            {
                let nested = encode(event);
                decode(&nested)?;
                let mut body = vec![7];
                body.extend_from_slice(&seq.to_le_bytes());
                body.extend_from_slice(&nested);
                Some(body)
            }
            Self::Ack { through } if through != u64::MAX => {
                let mut body = vec![8];
                body.extend_from_slice(&through.to_le_bytes());
                Some(body)
            }
            _ => None,
        }
    }

    pub fn decode(body: &[u8]) -> Option<Self> {
        let seq = u64::from_le_bytes(body.get(1..9)?.try_into().ok()?);
        match body[0] {
            7 if seq != 0 && seq != u64::MAX => {
                let event = decode(&body[9..])?;
                event
                    .is_transition()
                    .then_some(Self::Transition { seq, event })
            }
            8 if body.len() == 9 && seq != u64::MAX => Some(Self::Ack { through: seq }),
            _ => None,
        }
    }
}

pub fn encode(event: InputEvent) -> Vec<u8> {
    match event {
        InputEvent::Key { scan_code, pressed } => {
            let mut out = Vec::with_capacity(4);
            out.push(KEY);
            out.extend_from_slice(&scan_code.to_le_bytes());
            out.push(u8::from(pressed));
            out
        }
        InputEvent::Pointer { x, y } => {
            let mut out = Vec::with_capacity(5);
            out.push(POINTER);
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
            out
        }
        InputEvent::RelativePointer { dx, dy } => {
            let mut out = Vec::with_capacity(9);
            out.push(RELATIVE_POINTER);
            out.extend_from_slice(&dx.to_le_bytes());
            out.extend_from_slice(&dy.to_le_bytes());
            out
        }
        InputEvent::Button { button, pressed } => vec![BUTTON, button as u8, u8::from(pressed)],
        InputEvent::Wheel { delta } => {
            let mut out = Vec::with_capacity(3);
            out.push(WHEEL);
            out.extend_from_slice(&delta.to_le_bytes());
            out
        }
        InputEvent::Reset => vec![RESET],
    }
}

pub fn decode(packet: &[u8]) -> Option<InputEvent> {
    match packet {
        [KEY, lo, hi, state] if *state <= 1 => {
            let scan_code = u16::from_le_bytes([*lo, *hi]);
            let prefix = scan_code & 0xff00;
            let code = scan_code & 0x00ff;
            (code != 0 && (prefix == 0 || prefix == 0xe000)).then_some(InputEvent::Key {
                scan_code,
                pressed: *state != 0,
            })
        }
        [POINTER, x0, x1, y0, y1] => Some(InputEvent::Pointer {
            x: u16::from_le_bytes([*x0, *x1]),
            y: u16::from_le_bytes([*y0, *y1]),
        }),
        [RELATIVE_POINTER, x0, x1, x2, x3, y0, y1, y2, y3] => Some(InputEvent::RelativePointer {
            dx: i32::from_le_bytes([*x0, *x1, *x2, *x3]),
            dy: i32::from_le_bytes([*y0, *y1, *y2, *y3]),
        }),
        [BUTTON, button, state] if *state <= 1 => Some(InputEvent::Button {
            button: MouseButton::try_from(*button).ok()?,
            pressed: *state != 0,
        }),
        [WHEEL, lo, hi] => Some(InputEvent::Wheel {
            delta: i16::from_le_bytes([*lo, *hi]),
        }),
        [RESET] => Some(InputEvent::Reset),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{decode, encode, InputEvent, MouseButton, ReliableInput};

    #[test]
    fn reliable_layout_is_strict_and_little_endian() {
        let event = InputEvent::Key {
            scan_code: 0xe01d,
            pressed: false,
        };
        let transition = ReliableInput::Transition {
            seq: 0x0102030405060708,
            event,
        };
        let body = transition.encode().unwrap();
        assert_eq!(body, [7, 8, 7, 6, 5, 4, 3, 2, 1, 1, 0x1d, 0xe0, 0]);
        assert_eq!(ReliableInput::decode(&body), Some(transition));
        for length in 0..body.len() {
            assert!(ReliableInput::decode(&body[..length]).is_none());
        }
        let mut extra = body.clone();
        extra.push(0);
        assert!(ReliableInput::decode(&extra).is_none());
        for seq in [0, u64::MAX] {
            let mut invalid = body.clone();
            invalid[1..9].copy_from_slice(&seq.to_le_bytes());
            assert!(ReliableInput::decode(&invalid).is_none());
            assert!(ReliableInput::Transition { seq, event }.encode().is_none());
        }
        for event in [
            InputEvent::Pointer { x: 1, y: 2 },
            InputEvent::RelativePointer { dx: -1, dy: 1 },
            InputEvent::Wheel { delta: 120 },
        ] {
            assert!(ReliableInput::Transition { seq: 1, event }
                .encode()
                .is_none());
            let mut invalid = body[..9].to_vec();
            invalid.extend(encode(event));
            assert!(ReliableInput::decode(&invalid).is_none());
        }
        for through in [0, 42, u64::MAX - 1] {
            let ack = ReliableInput::Ack { through };
            let body = ack.encode().unwrap();
            assert_eq!(body.len(), 9);
            assert_eq!(ReliableInput::decode(&body), Some(ack));
            assert!(ReliableInput::decode(&body[..8]).is_none());
            let mut extra = body;
            extra.push(0);
            assert!(ReliableInput::decode(&extra).is_none());
        }
        assert!(ReliableInput::Ack { through: u64::MAX }.encode().is_none());
    }

    #[test]
    fn key_packet_matches_stable_wire_layout() {
        let event = InputEvent::Key {
            scan_code: 0x001e,
            pressed: true,
        };
        let packet = encode(event);
        assert_eq!(packet, [0x01, 0x1e, 0x00, 0x01]);
        assert_eq!(decode(&packet), Some(event));
    }

    #[test]
    fn extended_key_release_round_trips() {
        let event = InputEvent::Key {
            scan_code: 0xe01d,
            pressed: false,
        };
        assert_eq!(decode(&encode(event)), Some(event));
    }

    #[test]
    fn signed_relative_motion_packet_round_trips() {
        let packet = [0x06, 0xfe, 0xff, 0xff, 0xff, 0x00, 0x01, 0x00, 0x00];
        let event = decode(&packet).expect("relative motion tag must decode");
        assert_eq!(event, InputEvent::RelativePointer { dx: -2, dy: 256 });
        assert_eq!(encode(event), packet);
    }

    #[test]
    fn relative_motion_preserves_full_signed_range_and_requires_exact_length() {
        for (dx, dy) in [(i32::MIN, i32::MAX), (0, 0), (i32::MAX, i32::MIN)] {
            let event = InputEvent::RelativePointer { dx, dy };
            let packet = encode(event);
            assert_eq!(decode(&packet), Some(event));
            for len in 0..packet.len() {
                assert_eq!(decode(&packet[..len]), None);
            }
            let mut extended = packet;
            extended.push(0);
            assert_eq!(decode(&extended), None);
        }
    }

    #[test]
    fn pointer_button_wheel_and_reset_round_trip() {
        let events = [
            InputEvent::Pointer { x: 0, y: u16::MAX },
            InputEvent::Button {
                button: MouseButton::Forward,
                pressed: true,
            },
            InputEvent::Wheel { delta: -120 },
            InputEvent::Reset,
        ];
        for event in events {
            assert_eq!(decode(&encode(event)), Some(event));
        }
    }

    #[test]
    fn malformed_or_unknown_events_are_rejected() {
        for packet in [
            &[][..],
            &[0xff][..],
            &[0x01, 0x1e][..],
            &[0x01, 0x00, 0x00, 0x01][..],
            &[0x01, 0x1e, 0x00, 0x02][..],
            &[0x03, 0x09, 0x01][..],
            &[0x05, 0][..],
        ] {
            assert_eq!(decode(packet), None, "accepted malformed packet {packet:?}");
        }
    }
}

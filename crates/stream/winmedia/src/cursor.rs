//! Windows 系统光标形状采集（GetCursorInfo + 标准系统句柄匹配）。

use session::control::CursorShape;
use windows::core::PCWSTR;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR, IDC_APPSTARTING, IDC_ARROW,
    IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT,
};

pub struct CursorSensor {
    known: Vec<(isize, CursorShape)>,
    last: Option<CursorShape>,
}

impl Default for CursorSensor {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorSensor {
    pub fn new() -> Self {
        let specs: &[(PCWSTR, CursorShape)] = &[
            (IDC_ARROW, CursorShape::Default),
            (IDC_IBEAM, CursorShape::Text),
            (IDC_HAND, CursorShape::Pointer),
            (IDC_WAIT, CursorShape::Wait),
            (IDC_APPSTARTING, CursorShape::Progress),
            (IDC_CROSS, CursorShape::Crosshair),
            (IDC_SIZEALL, CursorShape::Move),
            (IDC_NO, CursorShape::NotAllowed),
            (IDC_HELP, CursorShape::Help),
            (IDC_SIZEWE, CursorShape::EwResize),
            (IDC_SIZENS, CursorShape::NsResize),
            (IDC_SIZENESW, CursorShape::NeswResize),
            (IDC_SIZENWSE, CursorShape::NwseResize),
        ];
        let mut known = Vec::with_capacity(specs.len());
        for &(id, shape) in specs {
            if let Ok(handle) = unsafe { LoadCursorW(None, id) } {
                known.push((handle.0 as isize, shape));
            }
        }
        Self { known, last: None }
    }

    pub fn poll(&mut self) -> Option<CursorShape> {
        let shape = self.current_shape();
        if self.last == Some(shape) {
            return None;
        }
        self.last = Some(shape);
        Some(shape)
    }

    pub fn reset(&mut self) {
        self.last = None;
    }

    fn current_shape(&self) -> CursorShape {
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetCursorInfo(&mut info) }.is_err() {
            return self.last.unwrap_or_default();
        }
        if (info.flags.0 & CURSOR_SHOWING.0) == 0 || info.hCursor == HCURSOR::default() {
            return CursorShape::Hidden;
        }
        let raw = info.hCursor.0 as isize;
        self.known
            .iter()
            .find_map(|&(handle, shape)| (handle == raw).then_some(shape))
            .unwrap_or(CursorShape::Default)
    }
}

//! Display metadata and selection policy, independent of Win32 handles.
use anyhow::{ensure, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureDisplay {
    pub device_name: String,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// Driver report only; this does not measure physical scan-out.
    pub reported_integer_hz: Option<u32>,
}

/// Auto preserves largest-area-first. Explicit selection never tries another device.
pub(crate) fn select_indices(
    displays: &[CaptureDisplay],
    device_name: Option<&str>,
) -> Result<Vec<usize>> {
    if let Some(name) = device_name {
        ensure!(
            !name.is_empty() && !name.contains('\0'),
            "invalid capture display name"
        );
        let matches: Vec<_> = displays
            .iter()
            .enumerate()
            .filter_map(|(index, display)| {
                display
                    .device_name
                    .eq_ignore_ascii_case(name)
                    .then_some(index)
            })
            .collect();
        ensure!(
            matches.len() == 1,
            "capture display {name:?} matched {} active sources; active device names: {:?}",
            matches.len(),
            displays.iter().map(|d| &d.device_name).collect::<Vec<_>>()
        );
        return Ok(matches);
    }
    let mut indices: Vec<_> = (0..displays.len()).collect();
    indices.sort_by_key(|&index| {
        std::cmp::Reverse(u64::from(displays[index].width) * u64::from(displays[index].height))
    });
    Ok(indices)
}

/// Pure mode selector over `(width, height, bits_per_pel, hz)` tuples.
pub(crate) fn select_display_mode(
    modes: &[(u32, u32, u32, u32)],
    target_w: u16,
    target_h: u16,
    preferred_hz: u32,
) -> Option<usize> {
    let tw = i64::from((target_w & !1).max(64));
    let th = i64::from((target_h & !1).max(64));
    modes
        .iter()
        .enumerate()
        .filter(|(_, (w, h, bpp, _))| {
            *w >= 64 && *h >= 64 && w % 2 == 0 && h % 2 == 0 && *bpp >= 24
        })
        .min_by_key(|(_, (w, h, _, hz))| {
            let dist = (i64::from(*w) - tw).abs() + (i64::from(*h) - th).abs();
            let hz_penalty = if preferred_hz > 1 && *hz == preferred_hz {
                0
            } else {
                1
            };
            (dist, hz_penalty, std::cmp::Reverse(*hz))
        })
        .map(|(idx, _)| idx)
}

const WINDOWS_DPI_STEPS: [u16; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// 将目标 DPI 缩放百分比转换为 Windows DisplayConfig 相对步进值（0 表示系统推荐缩放）。
pub(crate) fn select_dpi_relative_step(
    target_percent: u16,
    min_rel: i32,
    max_rel: i32,
) -> Option<i32> {
    if min_rel > max_rel {
        return None;
    }
    let recommended_idx = -min_rel;
    if !(0..WINDOWS_DPI_STEPS.len() as i32).contains(&recommended_idx) {
        return None;
    }
    let target = i32::from(target_percent);
    let idx = (0..WINDOWS_DPI_STEPS.len())
        .min_by_key(|&i| (i32::from(WINDOWS_DPI_STEPS[i]) - target).abs())?;
    let rel = (idx as i32 - recommended_idx).clamp(min_rel, max_rel);
    Some(rel)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(name: &str, size: (u32, u32), hz: u32) -> CaptureDisplay {
        CaptureDisplay {
            device_name: name.into(),
            left: 0,
            top: 0,
            width: size.0,
            height: size.1,
            primary: false,
            reported_integer_hz: Some(hz),
        }
    }

    #[test]
    fn explicit_high_refresh_display_beats_larger_rdp_source() {
        let displays = [
            display(r"\\.\DISPLAY321", (3840, 2160), 32),
            display(r"\\.\DISPLAY2", (1920, 1080), 120),
        ];
        assert_eq!(select_indices(&displays, None).unwrap(), [0, 1]);
        assert_eq!(
            select_indices(&displays, Some(r"\\.\display2")).unwrap(),
            [1]
        );
        assert!(select_indices(&displays, Some(r"\\.\DISPLAY3")).is_err());
        assert!(select_indices(&displays, Some("DISPLAY2")).is_err());
    }

    #[test]
    fn missing_ambiguous_and_invalid_explicit_sources_fail() {
        assert!(select_indices(&[], Some(r"\\.\DISPLAY2")).is_err());
        let d = display(r"\\.\DISPLAY2", (1920, 1080), 120);
        assert!(select_indices(&[d.clone(), d.clone()], Some(&d.device_name)).is_err());
        assert!(select_indices(&[d.clone()], Some("")).is_err());
        assert!(select_indices(&[d], Some("\0")).is_err());
    }

    #[test]
    fn auto_order_is_stable_and_area_does_not_overflow() {
        let displays = [
            display("a", (u32::MAX, u32::MAX), 32),
            display("b", (1920, 1080), 120),
            display("c", (1920, 1080), 60),
        ];
        assert_eq!(select_indices(&displays, None).unwrap(), [0, 1, 2]);
        assert!(select_indices(&[], None).unwrap().is_empty());
    }

    #[test]
    fn select_display_mode_prefers_exact_match_and_refresh() {
        let modes = vec![
            (3840, 2160, 32, 60),
            (1920, 1080, 32, 30),
            (1920, 1080, 32, 60),
            (1920, 1080, 16, 60),
            (1280, 720, 32, 60),
        ];
        assert_eq!(select_display_mode(&modes, 1920, 1080, 60), Some(2));
        assert_eq!(select_display_mode(&modes, 1600, 900, 60), Some(2));
    }

    #[test]
    fn select_dpi_relative_step_maps_target_and_clamps_bounds() {
        // Suppose Windows recommends 150% (index 2 -> min_rel = -2), max 300% (index 7 -> max_rel = 5).
        assert_eq!(select_dpi_relative_step(175, -2, 5), Some(1));
        assert_eq!(select_dpi_relative_step(180, -2, 5), Some(1));
        assert_eq!(select_dpi_relative_step(100, -2, 5), Some(-2));
        assert_eq!(select_dpi_relative_step(500, -2, 5), Some(5));
        assert_eq!(select_dpi_relative_step(175, 0, 2), Some(2));
        assert_eq!(select_dpi_relative_step(175, 2, 1), None);
        assert_eq!(select_dpi_relative_step(175, -12, 0), None);
    }
}

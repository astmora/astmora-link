//! 编码几何对齐、Letterbox 等比视口与双向输入坐标映射。

/// 按物理宽高与长边上限计算 16 对齐编码尺寸（不放大，最小 128）。
pub fn compute_encode_dims(phys_w: u32, phys_h: u32, max_long_edge: u32) -> (u16, u16) {
    let pw = phys_w.max(128);
    let ph = phys_h.max(128);
    let max_edge = max_long_edge.max(128);
    let long_edge = pw.max(ph);

    let (scaled_w, scaled_h) = if long_edge > max_edge {
        let w = ((u64::from(pw) * u64::from(max_edge) + u64::from(long_edge) / 2)
            / u64::from(long_edge)) as u32;
        let h = ((u64::from(ph) * u64::from(max_edge) + u64::from(long_edge) / 2)
            / u64::from(long_edge)) as u32;
        (w, h)
    } else {
        (pw, ph)
    };

    let align16 = |v: u32| -> u16 {
        let rounded = ((v + 8) / 16) * 16;
        let clamped = rounded.clamp(128, u32::from(u16::MAX - 15));
        clamped as u16
    };
    (align16(scaled_w), align16(scaled_h))
}

/// 在容器尺寸 `(container_w, container_h)` 内计算视频 `(content_w, content_h)` 的等比居中矩形
/// `(left, top, width, height)`。
pub fn fit_letterbox(
    container_w: u32,
    container_h: u32,
    content_w: u32,
    content_h: u32,
) -> (u32, u32, u32, u32) {
    if container_w == 0 || container_h == 0 || content_w == 0 || content_h == 0 {
        return (0, 0, container_w, container_h);
    }
    let cw_x_vh = u64::from(container_w) * u64::from(content_h);
    let ch_x_vw = u64::from(container_h) * u64::from(content_w);

    if cw_x_vh >= ch_x_vw {
        // 容器更宽：高度撑满，左右留边
        let draw_h = container_h;
        let draw_w = ((u64::from(container_h) * u64::from(content_w) + u64::from(content_h) / 2)
            / u64::from(content_h))
        .min(u64::from(container_w)) as u32;
        let left = (container_w - draw_w) / 2;
        (left, 0, draw_w.max(1), draw_h)
    } else {
        // 容器更高：宽度撑满，上下留边
        let draw_w = container_w;
        let draw_h = ((u64::from(container_w) * u64::from(content_h) + u64::from(content_w) / 2)
            / u64::from(content_w))
        .min(u64::from(container_h)) as u32;
        let top = (container_h - draw_h) / 2;
        (0, top, draw_w, draw_h.max(1))
    }
}

/// 主控端：将视图触控坐标 `(tx, ty)` 映射为归一化坐标 `(0..=65535)`；落在黑边区域返回 `None`。
pub fn touch_to_normalized(
    tx: f32,
    ty: f32,
    container_w: u32,
    container_h: u32,
    video_w: u32,
    video_h: u32,
) -> Option<(u16, u16)> {
    if !tx.is_finite() || !ty.is_finite() {
        return None;
    }
    let (left, top, draw_w, draw_h) = fit_letterbox(container_w, container_h, video_w, video_h);
    if draw_w == 0 || draw_h == 0 {
        return None;
    }
    let rx = tx - left as f32;
    let ry = ty - top as f32;
    if rx < 0.0 || ry < 0.0 || rx >= draw_w as f32 || ry >= draw_h as f32 {
        return None;
    }
    let nx = if draw_w <= 1 {
        0
    } else {
        ((rx / (draw_w - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as u16
    };
    let ny = if draw_h <= 1 {
        0
    } else {
        ((ry / (draw_h - 1) as f32).clamp(0.0, 1.0) * 65535.0).round() as u16
    };
    Some((nx, ny))
}

/// 被控端：将远端发来的 `(0..=65535)` 归一化坐标扣除 VirtualDisplay 等比留边后映射回手机物理像素。
pub fn normalized_to_physical(
    norm_x: u16,
    norm_y: u16,
    enc_w: u32,
    enc_h: u32,
    phys_w: u32,
    phys_h: u32,
) -> Option<(u32, u32)> {
    if enc_w == 0 || enc_h == 0 || phys_w == 0 || phys_h == 0 {
        return None;
    }
    let (left, top, content_w, content_h) = fit_letterbox(enc_w, enc_h, phys_w, phys_h);
    let vx = (f64::from(norm_x) / 65535.0) * f64::from(enc_w.saturating_sub(1));
    let vy = (f64::from(norm_y) / 65535.0) * f64::from(enc_h.saturating_sub(1));
    let rel_x = vx - f64::from(left);
    let rel_y = vy - f64::from(top);
    if rel_x < -0.5
        || rel_y < -0.5
        || rel_x > f64::from(content_w) + 0.5
        || rel_y > f64::from(content_h) + 0.5
    {
        return None;
    }
    let u = (rel_x / f64::from(content_w.saturating_sub(1).max(1))).clamp(0.0, 1.0);
    let v = (rel_y / f64::from(content_h.saturating_sub(1).max(1))).clamp(0.0, 1.0);
    let px = (u * f64::from(phys_w - 1)).round() as u32;
    let py = (v * f64::from(phys_h - 1)).round() as u32;
    Some((px.min(phys_w - 1), py.min(phys_h - 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_portrait_and_landscape_16_aligned() {
        let (pw, ph) = compute_encode_dims(1080, 2400, 1600);
        assert_eq!((pw % 16, ph % 16), (0, 0));
        assert_eq!((pw, ph), (720, 1600));

        let (lw, lh) = compute_encode_dims(2400, 1080, 1600);
        assert_eq!((lw % 16, lh % 16), (0, 0));
        assert_eq!((lw, lh), (1600, 720));

        // 不放大低分辨率设备
        let (sw, sh) = compute_encode_dims(720, 1280, 1600);
        assert_eq!((sw, sh), (720, 1280));
    }

    #[test]
    fn letterbox_rejects_black_bars_and_roundtrips_center() {
        // 1920x1080 视频显示在 1080x2400 竖屏手机上
        let (left, top, w, h) = fit_letterbox(1080, 2400, 1920, 1080);
        assert_eq!((left, w), (0, 1080));
        assert_eq!(h, 608);
        assert_eq!(top, 896);

        // 顶部黑边拒绝
        assert_eq!(touch_to_normalized(540.0, 100.0, 1080, 2400, 1920, 1080), None);
        // 视频中心映射到 ~32768
        let (nx, ny) =
            touch_to_normalized(540.0, 896.0 + 304.0, 1080, 2400, 1920, 1080).unwrap();
        assert!((i32::from(nx) - 32768).abs() <= 64);
        assert!((i32::from(ny) - 32768).abs() <= 128);
    }

    #[test]
    fn normalized_to_physical_strips_virtual_display_padding() {
        // 假设 1080x2400 物理屏在 1280x720 横向容器内等比居中
        let (left, top, cw, ch) = fit_letterbox(1280, 720, 1080, 2400);
        assert_eq!((top, ch, cw), (0, 720, 324));
        assert_eq!(left, 478);

        // 黑边拒绝
        assert_eq!(normalized_to_physical(1000, 32768, 1280, 720, 1080, 2400), None);
        // 正中映射回物理中心
        let (px, py) =
            normalized_to_physical(32768, 32768, 1280, 720, 1080, 2400).unwrap();
        assert!((px as i32 - 540).abs() <= 4);
        assert!((py as i32 - 1200).abs() <= 4);

        // 无留边 720x1600 -> 1080x2400 边角高精度映射
        assert_eq!(
            normalized_to_physical(0, 0, 720, 1600, 1080, 2400),
            Some((0, 0))
        );
        assert_eq!(
            normalized_to_physical(65535, 65535, 720, 1600, 1080, 2400),
            Some((1079, 2399))
        );
    }
}

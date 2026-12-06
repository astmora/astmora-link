//! 合成测试图案源：验证协议/管线/测量的「金标准」信号，M0-M1 替代真实采集。
//!
//! 图案要素（对应测量诉求）：
//! - 顶部 8 色条：色彩/色域回归检查（BT.709 limited 全摆幅采样点）
//! - 移动竖条：帧间运动，肉眼与录制判定帧率/卡顿
//! - 帧号数字（5×7 点阵放大）：逐帧可辨识，延迟拍照对拍用
//! - 底部游标点：亚帧级运动线索（输入→光子延迟测量用）

use crate::color::rgb_to_ycbcr_bt709_limited;
use crate::{CpuNv12, FrameMeta, FrameSource, GpuFrame};
use metrics::Clock;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 5×7 点阵数字 0-9（每数字 7 行、每行 5 位）。
const FONT: [[u8; 7]; 10] = [
    [
        0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110,
    ], // 0
    [
        0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110,
    ], // 1
    [
        0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111,
    ], // 2
    [
        0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110,
    ], // 3
    [
        0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010,
    ], // 4
    [
        0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110,
    ], // 5
    [
        0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110,
    ], // 6
    [
        0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000,
    ], // 7
    [
        0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110,
    ], // 8
    [
        0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100,
    ], // 9
];

/// 测试条色（RGB → BT.709 limited YCbCr 常量，绘制时直接填平面）。
const BARS: [(u8, u8, u8); 8] = [
    (255, 255, 255), // 白
    (255, 255, 0),   // 黄
    (0, 255, 255),   // 青
    (0, 255, 0),     // 绿
    (255, 0, 255),   // 品
    (255, 0, 0),     // 红
    (0, 0, 255),     // 蓝
    (16, 16, 16),    // 近黑（limited 下 0 会超摆幅）
];

pub struct SyntheticSource {
    width: usize,
    height: usize,
    fps: u32,
    frame_id: u64,
    clock: Arc<Clock>,
    nv12: Vec<u8>,
    /// 背景灰渐变每行的 Y（灰 RGB → YCbCr，色度恒 128）
    bg_y: Vec<u8>,
    bars_yuv: Vec<(u8, u8, u8)>,
}

impl SyntheticSource {
    pub fn new(width: u16, height: u16, fps: u32, clock: Arc<Clock>) -> Self {
        let (w, h) = (width as usize, height as usize);
        let bg_y = (0..h)
            .map(|row| {
                let v = (row * 255 / h.max(1)) as u8;
                rgb_to_ycbcr_bt709_limited(v, v, v).0
            })
            .collect();
        let bars_yuv = BARS
            .iter()
            .map(|&(r, g, b)| rgb_to_ycbcr_bt709_limited(r, g, b))
            .collect();
        Self {
            width: w,
            height: h,
            fps,
            frame_id: 0,
            clock,
            nv12: vec![0u8; w * h * 3 / 2],
            bg_y,
            bars_yuv,
        }
    }

    /// 直接在 NV12 平面上绘制（纯色块 Y/UV 为常量；无 RGB 中间层与逐像素转换）。
    fn draw(&mut self, frame_id: u64) -> CpuNv12 {
        let (w, h) = (self.width, self.height);
        let (y_plane, uv_plane) = self.nv12.split_at_mut(w * h);
        let white_y: u8 = 235;

        // ---- Y 平面 ----
        let bar_h = (h / 5).max(8);
        let bar_w = w / BARS.len();
        // 移动竖条（每帧 8px，60fps ≈ 2 秒扫过 1080p）
        let bar_x = ((frame_id * 8) % (w as u64 + 80)) as isize - 40;
        let bar_lo = bar_x.max(0) as usize;
        let bar_hi = (bar_x + 24).clamp(0, w as isize) as usize;
        // 帧号数字：底部左侧，5×7 放大 6 倍
        let scale = 6usize;
        let mut digits = [0u8; 10];
        let mut nd = 0;
        let mut n = frame_id;
        loop {
            digits[nd] = (n % 10) as u8;
            nd += 1;
            n /= 10;
            if n == 0 || nd == digits.len() {
                break;
            }
        }
        let digit_w = 5 * scale;
        let gap = scale;
        let origin_x = 8usize;
        let origin_y = h.saturating_sub(7 * scale + 8);

        for row in 0..h {
            let ybg = self.bg_y[row];
            let line = &mut y_plane[row * w..(row + 1) * w];
            line.fill(ybg);
            if row < bar_h {
                for (bi, &(yb, _, _)) in self.bars_yuv.iter().enumerate() {
                    let lo = bi * bar_w;
                    let hi = ((bi + 1) * bar_w).min(w);
                    line[lo..hi].fill(yb);
                }
            }
            if bar_lo < bar_hi {
                line[bar_lo..bar_hi].fill(white_y);
            }
            if row >= origin_y {
                let gy = row - origin_y;
                if gy < 7 * scale {
                    let glyph_row = gy / scale;
                    for (d_idx, &digit) in digits[..nd].iter().rev().enumerate() {
                        let gx0 = origin_x + d_idx * (digit_w + gap);
                        let glyph = &FONT[digit as usize];
                        for c in 0..5usize {
                            if glyph[glyph_row] & (0b10000 >> c) == 0 {
                                continue;
                            }
                            let px_lo = (gx0 + c * scale).min(w);
                            let px_hi = (gx0 + (c + 1) * scale).min(w);
                            line[px_lo..px_hi].fill(white_y);
                        }
                    }
                }
            }
        }
        // 底部游标（2×2 亮块，逐帧移动 4px）
        let cur_x = ((frame_id * 4) % (w as u64)) as usize;
        for dy in 0..2usize {
            let py = h - 4 + dy;
            for dx in 0..2usize {
                y_plane[py * w + (cur_x + dx) % w] = white_y;
            }
        }

        // ---- UV 平面：默认灰(128,128)，仅色条区域覆盖 ----
        uv_plane.fill(128);
        let uv_bar_h = (bar_h + 1) / 2;
        let uv_bar_w = bar_w / 2;
        for urow in 0..uv_bar_h.min(h / 2) {
            let line = &mut uv_plane[urow * w..(urow + 1) * w];
            for (bi, &(_, cb, cr)) in self.bars_yuv.iter().enumerate() {
                let lo = bi * uv_bar_w * 2;
                let hi = ((bi + 1) * uv_bar_w * 2).min(w);
                if lo >= hi {
                    continue;
                }
                let mut x = lo;
                while x + 1 < hi {
                    line[x] = cb;
                    line[x + 1] = cr;
                    x += 2;
                }
            }
        }

        CpuNv12 {
            data: Arc::new(self.nv12.clone()),
            width: w as u16,
            height: h as u16,
        }
    }
}

impl FrameSource for SyntheticSource {
    fn next_frame(&mut self, deadline: Instant) -> Option<(GpuFrame, FrameMeta)> {
        // 等到截止期：粗睡 + 近点自旋（媒体线程节拍纪律，ADR-001）
        wait_until(deadline);
        let id = self.frame_id;
        self.frame_id += 1;
        let frame = self.draw(id);
        Some((
            GpuFrame::CpuNv12(frame),
            FrameMeta {
                frame_id: id,
                pts_us: self.clock.now_us(),
                idr: false,
            },
        ))
    }

    fn dims(&self) -> (u16, u16) {
        (self.width as u16, self.height as u16)
    }

    fn fps(&self) -> u32 {
        self.fps
    }
}

/// 粗睡 200µs 片段，距目标 <300µs 时自旋。deadline 已过则立即返回（不补睡）。
pub fn wait_until(deadline: Instant) {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let remain = deadline - now;
        if remain > Duration::from_micros(300) {
            std::thread::sleep(remain.min(Duration::from_micros(200)));
        } else {
            std::hint::spin_loop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn produces_distinct_frames() {
        let clock = Clock::shared();
        let mut src = SyntheticSource::new(320, 180, 60, clock);
        let (a, meta_a) = src.next_frame(Instant::now()).unwrap();
        let (b, meta_b) = src.next_frame(Instant::now()).unwrap();
        let (nv_a, nv_b) = match (&a, &b) {
            (GpuFrame::CpuNv12(x), GpuFrame::CpuNv12(y)) => (x, y),
            _ => panic!("合成源只产 CpuNv12"),
        };
        assert_ne!(nv_a.data, nv_b.data);
        assert_eq!(nv_a.len(), 320 * 180 * 3 / 2);
        assert_eq!(meta_b.frame_id, meta_a.frame_id + 1);
    }
}

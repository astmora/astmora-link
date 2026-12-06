//! 色彩转换。v2 端到端固定 BT.709 limited（v1 曾 Linux 601 / Windows 709 混用）。

/// BT.709 limited：8bit RGB → Y(16..235) / C(16..240)。
#[inline]
pub fn rgb_to_ycbcr_bt709_limited(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;
    let y = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
    let cb = -0.1146 * rf - 0.3854 * gf + 0.5000 * bf;
    let cr = 0.5000 * rf - 0.4542 * gf - 0.0458 * bf;
    let y8 = (16.0 + 219.0 * y).round().clamp(16.0, 235.0) as u8;
    let cb8 = (128.0 + 224.0 * cb).round().clamp(16.0, 240.0) as u8;
    let cr8 = (128.0 + 224.0 * cr).round().clamp(16.0, 240.0) as u8;
    (y8, cb8, cr8)
}

/// RGB (3B/px) → 紧凑 NV12（2×2 色度下采样取均值）。
/// M0 合成源专用；接收端呈现转换在 GPU 着色器完成，不走此函数。
pub fn rgb8_to_nv12_bt709(rgb: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    assert_eq!(rgb.len(), width * height * 3);
    out.clear();
    out.resize(width * height * 3 / 2, 0);
    let (y_plane, uv_plane) = out.split_at_mut(width * height);
    for row in 0..height {
        for col in 0..width {
            let i = (row * width + col) * 3;
            let (y, _, _) = rgb_to_ycbcr_bt709_limited(rgb[i], rgb[i + 1], rgb[i + 2]);
            y_plane[row * width + col] = y;
        }
    }
    for row in 0..height / 2 {
        for col in 0..width / 2 {
            let mut cb_sum = 0u32;
            let mut cr_sum = 0u32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = (((row * 2 + dy) * width) + col * 2 + dx) * 3;
                    let (_, cb, cr) = rgb_to_ycbcr_bt709_limited(rgb[i], rgb[i + 1], rgb[i + 2]);
                    cb_sum += u32::from(cb);
                    cr_sum += u32::from(cr);
                }
            }
            let base = row * width + col * 2;
            uv_plane[base] = (cb_sum / 4) as u8;
            uv_plane[base + 1] = (cr_sum / 4) as u8;
        }
    }
}

/// 32bpp 像素（`Xrgb8888`/`Argb8888` 或 `Xbgr8888`/`Abgr8888`，行 stride 独立）→ 紧凑 NV12（BT.709 limited）。
///
/// - `bgr_order == true`：小端字节序 `[B, G, R, X/A]`（`Xrgb8888` / `Argb8888`）
/// - `bgr_order == false`：小端字节序 `[R, G, B, X/A]`（`Xbgr8888` / `Abgr8888`）
/// - `y_invert == true`：源缓冲垂直翻转（如 Wayland screencopy `Flags::YInvert`）
///
/// 在 x86_64 支持 AVX2 时自动走 SIMD + 持久多核条带并行，否则走单遍双行 LUT 回退路径。
pub fn packed32_to_nv12_bt709(
    pixels: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    bgr_order: bool,
    y_invert: bool,
    out: &mut Vec<u8>,
) {
    assert!(width % 2 == 0 && height % 2 == 0);
    assert!(src_stride >= width * 4);
    assert!(pixels.len() >= src_stride * height);
    let need = width * height * 3 / 2;
    if out.len() != need {
        out.resize(need, 0);
    }
    if width == 0 || height == 0 {
        return;
    }
    let (y_plane, uv_plane) = out.split_at_mut(width * height);
    let total_pairs = height / 2;
    // Large frames (e.g. 720p / 1080p / 2560x1080 / 4K) run across a small persistent worker pool
    // so software-capture / WARP paths do not saturate a single core.
    if width * height >= 262_144 && total_pairs >= 128 {
        if let Some(pool) = strip_pool() {
            pool.run(
                pixels,
                src_stride,
                width,
                height,
                bgr_order,
                y_invert,
                y_plane,
                uv_plane,
            );
            return;
        }
    }
    convert_row_pair_range(
        pixels,
        src_stride,
        width,
        height,
        bgr_order,
        y_invert,
        y_plane,
        uv_plane,
        0,
        total_pairs,
    );
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn convert_row_pair_range(
    pixels: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    bgr_order: bool,
    y_invert: bool,
    y_plane: &mut [u8],
    uv_plane: &mut [u8],
    pair_start: usize,
    pair_end: usize,
) {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx2") && width >= 16 {
        // SAFETY: runtime feature check verified AVX2 support.
        unsafe {
            convert_row_pair_range_avx2(
                pixels,
                src_stride,
                width,
                height,
                bgr_order,
                y_invert,
                y_plane,
                uv_plane,
                pair_start,
                pair_end,
            );
        }
        return;
    }
    convert_row_pair_range_scalar(
        pixels,
        src_stride,
        width,
        height,
        bgr_order,
        y_invert,
        y_plane,
        uv_plane,
        pair_start,
        pair_end,
    );
}

#[allow(clippy::too_many_arguments)]
fn convert_row_pair_range_scalar(
    pixels: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    bgr_order: bool,
    y_invert: bool,
    y_plane: &mut [u8],
    uv_plane: &mut [u8],
    pair_start: usize,
    pair_end: usize,
) {
    let t = tables();

    #[inline(always)]
    fn rgb_at(row: &[u8], offset: usize, bgr_order: bool) -> (usize, usize, usize) {
        let c0 = row[offset] as usize;
        let c1 = row[offset + 1] as usize;
        let c2 = row[offset + 2] as usize;
        if bgr_order {
            (c2, c1, c0)
        } else {
            (c0, c1, c2)
        }
    }

    let half_w = width / 2;
    for row_pair in pair_start..pair_end {
        let src_row0 = if y_invert {
            height - 1 - row_pair * 2
        } else {
            row_pair * 2
        };
        let src_row1 = if y_invert {
            height - 2 - row_pair * 2
        } else {
            row_pair * 2 + 1
        };
        let s0 = &pixels[src_row0 * src_stride..src_row0 * src_stride + width * 4];
        let s1 = &pixels[src_row1 * src_stride..src_row1 * src_stride + width * 4];
        let y_base = row_pair * width * 2;
        let (y0, y1) = y_plane[y_base..y_base + width * 2].split_at_mut(width);
        let uv_row = &mut uv_plane[row_pair * width..(row_pair + 1) * width];

        for col_pair in 0..half_w {
            let sx = col_pair * 8;
            let dx = col_pair * 2;

            let (r00, g00, b00) = rgb_at(s0, sx, bgr_order);
            let (r01, g01, b01) = rgb_at(s0, sx + 4, bgr_order);
            let (r10, g10, b10) = rgb_at(s1, sx, bgr_order);
            let (r11, g11, b11) = rgb_at(s1, sx + 4, bgr_order);

            y0[dx] = y_from(t, r00, g00, b00);
            y0[dx + 1] = y_from(t, r01, g01, b01);
            y1[dx] = y_from(t, r10, g10, b10);
            y1[dx + 1] = y_from(t, r11, g11, b11);

            let cb0 = cb_from(t, r00, g00, b00);
            let cb1 = cb_from(t, r01, g01, b01);
            let cb2 = cb_from(t, r10, g10, b10);
            let cb3 = cb_from(t, r11, g11, b11);
            uv_row[dx] = ((cb0 + cb1 + cb2 + cb3) >> 2) as u8;

            let cr0 = cr_from(t, r00, g00, b00);
            let cr1 = cr_from(t, r01, g01, b01);
            let cr2 = cr_from(t, r10, g10, b10);
            let cr3 = cr_from(t, r11, g11, b11);
            uv_row[dx + 1] = ((cr0 + cr1 + cr2 + cr3) >> 2) as u8;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[allow(clippy::too_many_arguments)]
unsafe fn convert_row_pair_range_avx2(
    pixels: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    bgr_order: bool,
    y_invert: bool,
    y_plane: &mut [u8],
    uv_plane: &mut [u8],
    pair_start: usize,
    pair_end: usize,
) {
    use std::arch::x86_64::*;

    // 15-bit fixed-point BT.709 limited coefficients:
    // Y  = 16  + (5983*R + 20126*G + 2032*B + 16384) >> 15
    // Cb = 128 + (-3298*R - 11093*G + 14391*B + 16384) >> 15
    // Cr = 128 + (14391*R - 13073*G - 1318*B + 16384) >> 15
    // Each 32-bit lane holds (B: i16, G: i16) in `bg` and (R: i16, 0: i16) in `ra`.
    let coeff_y_bg = _mm256_set1_epi32((20126i32 << 16) | 2032i32);
    let coeff_y_r = _mm256_set1_epi32(5983i32);
    let round_y = _mm256_set1_epi32((16 << 15) + (1 << 14));

    let coeff_cb_bg = _mm256_set1_epi32(((-11093i16 as u16 as i32) << 16) | 14391i32);
    let coeff_cb_r = _mm256_set1_epi32(-3298i16 as u16 as i32);
    let coeff_cr_bg =
        _mm256_set1_epi32(((-13073i16 as u16 as i32) << 16) | (-1318i16 as u16 as i32));
    let coeff_cr_r = _mm256_set1_epi32(14391i32);
    // 2x2 sum of RGB divided by 4 and shifted by 15 => >> 17, with +128 bias and +0.5 rounding.
    let round_c = _mm256_set1_epi32((128 << 17) + (1 << 16));
    let c_min = _mm256_set1_epi32(16);
    let c_max = _mm256_set1_epi32(240);
    let y_min = _mm256_set1_epi32(16);
    let y_max = _mm256_set1_epi32(235);

    // Per 128-bit lane (4 pixels = 16 bytes): unpack (B,G) into 4x (i16,i16) and (R,0) into 4x (i16,i16).
    let (shuf_bg, shuf_ra) = if bgr_order {
        (
            _mm256_setr_epi8(
                0, -1, 1, -1, 4, -1, 5, -1, 8, -1, 9, -1, 12, -1, 13, -1, 0, -1, 1, -1, 4, -1, 5,
                -1, 8, -1, 9, -1, 12, -1, 13, -1,
            ),
            _mm256_setr_epi8(
                2, -1, -1, -1, 6, -1, -1, -1, 10, -1, -1, -1, 14, -1, -1, -1, 2, -1, -1, -1, 6, -1,
                -1, -1, 10, -1, -1, -1, 14, -1, -1, -1,
            ),
        )
    } else {
        (
            _mm256_setr_epi8(
                2, -1, 1, -1, 6, -1, 5, -1, 10, -1, 9, -1, 14, -1, 13, -1, 2, -1, 1, -1, 6, -1, 5,
                -1, 10, -1, 9, -1, 14, -1, 13, -1,
            ),
            _mm256_setr_epi8(
                0, -1, -1, -1, 4, -1, -1, -1, 8, -1, -1, -1, 12, -1, -1, -1, 0, -1, -1, -1, 4, -1,
                -1, -1, 8, -1, -1, -1, 12, -1, -1, -1,
            ),
        )
    };

    let simd_w = width & !15;
    let t = tables();

    for row_pair in pair_start..pair_end {
        let src_row0 = if y_invert {
            height - 1 - row_pair * 2
        } else {
            row_pair * 2
        };
        let src_row1 = if y_invert {
            height - 2 - row_pair * 2
        } else {
            row_pair * 2 + 1
        };
        let s0_ptr = pixels.as_ptr().add(src_row0 * src_stride);
        let s1_ptr = pixels.as_ptr().add(src_row1 * src_stride);
        let y0_ptr = y_plane.as_mut_ptr().add(row_pair * width * 2);
        let y1_ptr = y0_ptr.add(width);
        let uv_ptr = uv_plane.as_mut_ptr().add(row_pair * width);

        let mut x = 0usize;
        while x < simd_w {
            let off = x * 4;
            let p0a = _mm256_loadu_si256(s0_ptr.add(off) as *const __m256i);
            let p0b = _mm256_loadu_si256(s0_ptr.add(off + 32) as *const __m256i);
            let p1a = _mm256_loadu_si256(s1_ptr.add(off) as *const __m256i);
            let p1b = _mm256_loadu_si256(s1_ptr.add(off + 32) as *const __m256i);

            let bg0a = _mm256_shuffle_epi8(p0a, shuf_bg);
            let ra0a = _mm256_shuffle_epi8(p0a, shuf_ra);
            let bg0b = _mm256_shuffle_epi8(p0b, shuf_bg);
            let ra0b = _mm256_shuffle_epi8(p0b, shuf_ra);

            let bg1a = _mm256_shuffle_epi8(p1a, shuf_bg);
            let ra1a = _mm256_shuffle_epi8(p1a, shuf_ra);
            let bg1b = _mm256_shuffle_epi8(p1b, shuf_bg);
            let ra1b = _mm256_shuffle_epi8(p1b, shuf_ra);

            // Luma Y for row 0 (16 pixels) and row 1 (16 pixels)
            let y0a = _mm256_srai_epi32(
                _mm256_add_epi32(
                    _mm256_add_epi32(
                        _mm256_madd_epi16(bg0a, coeff_y_bg),
                        _mm256_madd_epi16(ra0a, coeff_y_r),
                    ),
                    round_y,
                ),
                15,
            );
            let y0b = _mm256_srai_epi32(
                _mm256_add_epi32(
                    _mm256_add_epi32(
                        _mm256_madd_epi16(bg0b, coeff_y_bg),
                        _mm256_madd_epi16(ra0b, coeff_y_r),
                    ),
                    round_y,
                ),
                15,
            );
            let y1a = _mm256_srai_epi32(
                _mm256_add_epi32(
                    _mm256_add_epi32(
                        _mm256_madd_epi16(bg1a, coeff_y_bg),
                        _mm256_madd_epi16(ra1a, coeff_y_r),
                    ),
                    round_y,
                ),
                15,
            );
            let y1b = _mm256_srai_epi32(
                _mm256_add_epi32(
                    _mm256_add_epi32(
                        _mm256_madd_epi16(bg1b, coeff_y_bg),
                        _mm256_madd_epi16(ra1b, coeff_y_r),
                    ),
                    round_y,
                ),
                15,
            );

            let y0a = _mm256_min_epi32(_mm256_max_epi32(y0a, y_min), y_max);
            let y0b = _mm256_min_epi32(_mm256_max_epi32(y0b, y_min), y_max);
            let y1a = _mm256_min_epi32(_mm256_max_epi32(y1a, y_min), y_max);
            let y1b = _mm256_min_epi32(_mm256_max_epi32(y1b, y_min), y_max);

            let y0_16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(y0a, y0b), 0xD8);
            let y1_16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(y1a, y1b), 0xD8);
            let y_packed = _mm256_permute4x64_epi64(_mm256_packus_epi16(y0_16, y1_16), 0xD8);
            _mm_storeu_si128(
                y0_ptr.add(x) as *mut __m128i,
                _mm256_castsi256_si128(y_packed),
            );
            _mm_storeu_si128(
                y1_ptr.add(x) as *mut __m128i,
                _mm256_extracti128_si256(y_packed, 1),
            );

            // 2x2 block sums of (B,G) and (R,0) across 8 blocks -> one 256-bit register each
            let vbg_a = _mm256_add_epi16(bg0a, bg1a);
            let vbg_b = _mm256_add_epi16(bg0b, bg1b);
            let hbg_a = _mm256_add_epi16(vbg_a, _mm256_shuffle_epi32(vbg_a, 0b10_11_00_01));
            let hbg_b = _mm256_add_epi16(vbg_b, _mm256_shuffle_epi32(vbg_b, 0b10_11_00_01));
            let sum_bg = _mm256_permute4x64_epi64(
                _mm256_castps_si256(_mm256_shuffle_ps(
                    _mm256_castsi256_ps(hbg_a),
                    _mm256_castsi256_ps(hbg_b),
                    0x88,
                )),
                0xD8,
            );

            let vra_a = _mm256_add_epi16(ra0a, ra1a);
            let vra_b = _mm256_add_epi16(ra0b, ra1b);
            let hra_a = _mm256_add_epi16(vra_a, _mm256_shuffle_epi32(vra_a, 0b10_11_00_01));
            let hra_b = _mm256_add_epi16(vra_b, _mm256_shuffle_epi32(vra_b, 0b10_11_00_01));
            let sum_ra = _mm256_permute4x64_epi64(
                _mm256_castps_si256(_mm256_shuffle_ps(
                    _mm256_castsi256_ps(hra_a),
                    _mm256_castsi256_ps(hra_b),
                    0x88,
                )),
                0xD8,
            );

            let cb32 = _mm256_srai_epi32(
                _mm256_add_epi32(
                    _mm256_add_epi32(
                        _mm256_madd_epi16(sum_bg, coeff_cb_bg),
                        _mm256_madd_epi16(sum_ra, coeff_cb_r),
                    ),
                    round_c,
                ),
                17,
            );
            let cr32 = _mm256_srai_epi32(
                _mm256_add_epi32(
                    _mm256_add_epi32(
                        _mm256_madd_epi16(sum_bg, coeff_cr_bg),
                        _mm256_madd_epi16(sum_ra, coeff_cr_r),
                    ),
                    round_c,
                ),
                17,
            );
            let cb32 = _mm256_min_epi32(_mm256_max_epi32(cb32, c_min), c_max);
            let cr32 = _mm256_min_epi32(_mm256_max_epi32(cr32, c_min), c_max);

            let c16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(cb32, cr32), 0xD8);
            let c8 = _mm_packus_epi16(_mm256_castsi256_si128(c16), _mm256_extracti128_si256(c16, 1));
            let uv16 = _mm_unpacklo_epi8(c8, _mm_srli_si128(c8, 8));
            _mm_storeu_si128(uv_ptr.add(x) as *mut __m128i, uv16);

            x += 16;
        }

        if simd_w < width {
            let s0 = &pixels[src_row0 * src_stride..src_row0 * src_stride + width * 4];
            let s1 = &pixels[src_row1 * src_stride..src_row1 * src_stride + width * 4];
            let y_base = row_pair * width * 2;
            let (y0, y1) = y_plane[y_base..y_base + width * 2].split_at_mut(width);
            let uv_row = &mut uv_plane[row_pair * width..(row_pair + 1) * width];
            let mut col = simd_w;
            while col < width {
                let sx = col * 4;
                let (r00, g00, b00) = if bgr_order {
                    (s0[sx + 2] as usize, s0[sx + 1] as usize, s0[sx] as usize)
                } else {
                    (s0[sx] as usize, s0[sx + 1] as usize, s0[sx + 2] as usize)
                };
                let (r01, g01, b01) = if bgr_order {
                    (s0[sx + 6] as usize, s0[sx + 5] as usize, s0[sx + 4] as usize)
                } else {
                    (s0[sx + 4] as usize, s0[sx + 5] as usize, s0[sx + 6] as usize)
                };
                let (r10, g10, b10) = if bgr_order {
                    (s1[sx + 2] as usize, s1[sx + 1] as usize, s1[sx] as usize)
                } else {
                    (s1[sx] as usize, s1[sx + 1] as usize, s1[sx + 2] as usize)
                };
                let (r11, g11, b11) = if bgr_order {
                    (s1[sx + 6] as usize, s1[sx + 5] as usize, s1[sx + 4] as usize)
                } else {
                    (s1[sx + 4] as usize, s1[sx + 5] as usize, s1[sx + 6] as usize)
                };
                y0[col] = y_from(t, r00, g00, b00);
                y0[col + 1] = y_from(t, r01, g01, b01);
                y1[col] = y_from(t, r10, g10, b10);
                y1[col + 1] = y_from(t, r11, g11, b11);
                let cb = (cb_from(t, r00, g00, b00)
                    + cb_from(t, r01, g01, b01)
                    + cb_from(t, r10, g10, b10)
                    + cb_from(t, r11, g11, b11))
                    >> 2;
                let cr = (cr_from(t, r00, g00, b00)
                    + cr_from(t, r01, g01, b01)
                    + cr_from(t, r10, g10, b10)
                    + cr_from(t, r11, g11, b11))
                    >> 2;
                uv_row[col] = cb as u8;
                uv_row[col + 1] = cr as u8;
                col += 2;
            }
        }
    }
}

/// Persistent lightweight strip worker pool (zero per-frame thread spawn cost).
struct StripJob {
    pixels_ptr: usize,
    pixels_len: usize,
    src_stride: usize,
    width: usize,
    height: usize,
    bgr_order: bool,
    y_invert: bool,
    y_ptr: usize,
    y_len: usize,
    uv_ptr: usize,
    uv_len: usize,
    total_pairs: usize,
}

struct StripPoolInner {
    epoch: u64,
    remaining: usize,
    job: Option<StripJob>,
}

struct StripPool {
    /// Serializes concurrent callers so only one frame owns the shared job descriptor.
    caller_lock: std::sync::Mutex<()>,
    workers: usize,
    shared: std::sync::Arc<(std::sync::Mutex<StripPoolInner>, std::sync::Condvar, std::sync::Condvar)>,
}

impl StripPool {
    fn new(total_threads: usize) -> Option<Self> {
        let workers = total_threads.saturating_sub(1);
        if workers == 0 {
            return None;
        }
        let shared = std::sync::Arc::new((
            std::sync::Mutex::new(StripPoolInner {
                epoch: 0,
                remaining: 0,
                job: None,
            }),
            std::sync::Condvar::new(),
            std::sync::Condvar::new(),
        ));
        for worker_idx in 0..workers {
            let s = std::sync::Arc::clone(&shared);
            let total_slices = total_threads;
            let slice_idx = worker_idx + 1;
            let _ = std::thread::Builder::new()
                .name(format!("color-nv12-{worker_idx}"))
                .spawn(move || {
                    let mut seen_epoch = 0u64;
                    loop {
                        let (epoch, job_copy) = {
                            let mut guard = s.0.lock().unwrap_or_else(|e| e.into_inner());
                            while guard.epoch == seen_epoch {
                                guard = s.1.wait(guard).unwrap_or_else(|e| e.into_inner());
                            }
                            let ep = guard.epoch;
                            let j = guard.job.as_ref().map(|j| StripJob {
                                pixels_ptr: j.pixels_ptr,
                                pixels_len: j.pixels_len,
                                src_stride: j.src_stride,
                                width: j.width,
                                height: j.height,
                                bgr_order: j.bgr_order,
                                y_invert: j.y_invert,
                                y_ptr: j.y_ptr,
                                y_len: j.y_len,
                                uv_ptr: j.uv_ptr,
                                uv_len: j.uv_len,
                                total_pairs: j.total_pairs,
                            });
                            (ep, j)
                        };
                        seen_epoch = epoch;
                        if let Some(j) = job_copy {
                            let start = j.total_pairs * slice_idx / total_slices;
                            let end = j.total_pairs * (slice_idx + 1) / total_slices;
                            if start < end {
                                // SAFETY: caller_lock holds the caller stack frame alive until all workers
                                // decrement `remaining` to 0, and each slice writes strictly disjoint row-pair
                                // ranges of `y_plane` and `uv_plane`.
                                unsafe {
                                    let pixels = std::slice::from_raw_parts(
                                        j.pixels_ptr as *const u8,
                                        j.pixels_len,
                                    );
                                    let y_off = start * j.width * 2;
                                    let y_count = (end - start) * j.width * 2;
                                    let uv_off = start * j.width;
                                    let uv_count = (end - start) * j.width;
                                    let _ = (j.y_len, j.uv_len);
                                    let y_sub = std::slice::from_raw_parts_mut(
                                        (j.y_ptr as *mut u8).add(y_off),
                                        y_count,
                                    );
                                    let uv_sub = std::slice::from_raw_parts_mut(
                                        (j.uv_ptr as *mut u8).add(uv_off),
                                        uv_count,
                                    );
                                    // Convert shifted view using relative pair indices 0..(end-start)
                                    // by passing the full base pointers only via disjoint sub-slices:
                                    // Note: convert_row_pair_range indexes y_plane at row_pair*width*2,
                                    // so offset-0 slices work when height/start are handled directly.
                                    convert_row_pair_strip_disjoint(
                                        pixels,
                                        j.src_stride,
                                        j.width,
                                        j.height,
                                        j.bgr_order,
                                        j.y_invert,
                                        y_sub,
                                        uv_sub,
                                        start,
                                        end,
                                    );
                                }
                            }
                        }
                        let mut guard = s.0.lock().unwrap_or_else(|e| e.into_inner());
                        guard.remaining = guard.remaining.saturating_sub(1);
                        if guard.remaining == 0 {
                            s.2.notify_one();
                        }
                    }
                });
        }
        Some(Self {
            caller_lock: std::sync::Mutex::new(()),
            workers,
            shared,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &self,
        pixels: &[u8],
        src_stride: usize,
        width: usize,
        height: usize,
        bgr_order: bool,
        y_invert: bool,
        y_plane: &mut [u8],
        uv_plane: &mut [u8],
    ) {
        let _caller = self.caller_lock.lock().unwrap_or_else(|e| e.into_inner());
        let total_pairs = height / 2;
        let total_slices = self.workers + 1;
        let main_end = total_pairs / total_slices;

        {
            let mut guard = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.job = Some(StripJob {
                pixels_ptr: pixels.as_ptr() as usize,
                pixels_len: pixels.len(),
                src_stride,
                width,
                height,
                bgr_order,
                y_invert,
                y_ptr: y_plane.as_mut_ptr() as usize,
                y_len: y_plane.len(),
                uv_ptr: uv_plane.as_mut_ptr() as usize,
                uv_len: uv_plane.len(),
                total_pairs,
            });
            guard.remaining = self.workers;
            guard.epoch = guard.epoch.wrapping_add(1);
            self.shared.1.notify_all();
        }

        // Main thread converts slice 0 concurrently with workers 1..N.
        convert_row_pair_strip_disjoint(
            pixels,
            src_stride,
            width,
            height,
            bgr_order,
            y_invert,
            &mut y_plane[..main_end * width * 2],
            &mut uv_plane[..main_end * width],
            0,
            main_end,
        );

        let mut guard = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        while guard.remaining > 0 {
            guard = self.shared.2.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        guard.job = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn convert_row_pair_strip_disjoint(
    pixels: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    bgr_order: bool,
    y_invert: bool,
    y_sub: &mut [u8],
    uv_sub: &mut [u8],
    pair_start: usize,
    pair_end: usize,
) {
    let strip_pairs = pair_end - pair_start;
    let src_rows_start = if y_invert {
        height - pair_end * 2
    } else {
        pair_start * 2
    };
    let strip_h = strip_pairs * 2;
    let src_slice = &pixels[src_rows_start * src_stride..(src_rows_start + strip_h) * src_stride];
    convert_row_pair_range(
        src_slice,
        src_stride,
        width,
        strip_h,
        bgr_order,
        y_invert,
        y_sub,
        uv_sub,
        0,
        strip_pairs,
    );
}

static STRIP_POOL: std::sync::OnceLock<Option<StripPool>> = std::sync::OnceLock::new();

fn strip_pool() -> Option<&'static StripPool> {
    STRIP_POOL
        .get_or_init(|| {
            let n = std::thread::available_parallelism()
                .map(|c| c.get())
                .unwrap_or(1)
                .min(4);
            StripPool::new(n)
        })
        .as_ref()
}

/// XRGB8888（wl_shm / D3D11 BGRA，小端 [B,G,R,X]，行 stride 独立）→ 紧凑 NV12。
/// 单遍双行扫描：每个 2×2 像素块只从源缓冲顺序读取一次，避免 Write-Combined 内存多次随机读。
pub fn xrgb8_to_nv12_bt709(
    xrgb: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    out: &mut Vec<u8>,
) {
    packed32_to_nv12_bt709(xrgb, src_stride, width, height, true, false, out);
}

/// Partial-row in-place BGRA→NV12 update for dirty-rect capture (e.g. DXGI `GetFrameDirtyRects`).
/// `row_start` and `row_end` are clamped and rounded outward to even row boundaries.
/// Requires `out` to already contain a valid `width * height * 3 / 2` NV12 frame when updating
/// a strict sub-range; if `out.len()` differs, converts the full frame instead.
pub fn xrgb8_to_nv12_bt709_rows(
    xrgb: &[u8],
    src_stride: usize,
    width: usize,
    height: usize,
    row_start: usize,
    row_end: usize,
    out: &mut Vec<u8>,
) {
    assert!(width % 2 == 0 && height % 2 == 0);
    assert!(src_stride >= width * 4);
    assert!(xrgb.len() >= src_stride * height);
    let need = width * height * 3 / 2;
    let r0 = (row_start.min(height)) & !1;
    let r1 = (row_end.min(height).saturating_add(1) & !1).min(height);
    if out.len() != need || (r0 == 0 && r1 == height) {
        packed32_to_nv12_bt709(xrgb, src_stride, width, height, true, false, out);
        return;
    }
    if r0 >= r1 || width == 0 {
        return;
    }
    let strip_h = r1 - r0;
    let src_slice = &xrgb[r0 * src_stride..r1 * src_stride];
    let (y_plane, uv_plane) = out.split_at_mut(width * height);
    let y_sub = &mut y_plane[r0 * width..r1 * width];
    let uv_sub = &mut uv_plane[(r0 / 2) * width..(r1 / 2) * width];
    let total_pairs = strip_h / 2;
    if width * strip_h >= 262_144 && total_pairs >= 128 {
        if let Some(pool) = strip_pool() {
            pool.run(
                src_slice,
                src_stride,
                width,
                strip_h,
                true,
                false,
                y_sub,
                uv_sub,
            );
            return;
        }
    }
    convert_row_pair_range(
        src_slice,
        src_stride,
        width,
        strip_h,
        true,
        false,
        y_sub,
        uv_sub,
        0,
        total_pairs,
    );
}

/// BT.709 limited Fixed-16 查表（单次舍入，与 f32 参考路径误差 < 1e-4，整数结果完全一致）。
const FP_SHIFT: i32 = 16;
const FP_HALF: i32 = 1 << (FP_SHIFT - 1);

struct Tables {
    yr: [i32; 256],
    yg: [i32; 256],
    yb: [i32; 256],
    cbr: [i32; 256],
    cbg: [i32; 256],
    cbb: [i32; 256],
    crr: [i32; 256],
    crg: [i32; 256],
    crb: [i32; 256],
}

static TABLES: std::sync::OnceLock<Tables> = std::sync::OnceLock::new();

fn tables() -> &'static Tables {
    TABLES.get_or_init(|| {
        let mut t = Tables {
            yr: [0; 256],
            yg: [0; 256],
            yb: [0; 256],
            cbr: [0; 256],
            cbg: [0; 256],
            cbb: [0; 256],
            crr: [0; 256],
            crg: [0; 256],
            crb: [0; 256],
        };
        let scale = (1u32 << FP_SHIFT) as f64;
        for i in 0..256usize {
            let v = i as f64 / 255.0;
            t.yr[i] = (219.0 * 0.2126 * v * scale).round() as i32;
            t.yg[i] = (219.0 * 0.7152 * v * scale).round() as i32;
            t.yb[i] = (219.0 * 0.0722 * v * scale).round() as i32;
            t.cbr[i] = (-224.0 * 0.1146 * v * scale).round() as i32;
            t.cbg[i] = (-224.0 * 0.3854 * v * scale).round() as i32;
            t.cbb[i] = (224.0 * 0.5000 * v * scale).round() as i32;
            t.crr[i] = (224.0 * 0.5000 * v * scale).round() as i32;
            t.crg[i] = (-224.0 * 0.4542 * v * scale).round() as i32;
            t.crb[i] = (-224.0 * 0.0458 * v * scale).round() as i32;
        }
        t
    })
}

#[inline(always)]
fn y_from(t: &Tables, r: usize, g: usize, b: usize) -> u8 {
    let raw = ((16 << FP_SHIFT) + FP_HALF + t.yr[r] + t.yg[g] + t.yb[b]) >> FP_SHIFT;
    raw.clamp(16, 235) as u8
}

#[inline(always)]
fn cb_from(t: &Tables, r: usize, g: usize, b: usize) -> i32 {
    let raw = ((128 << FP_SHIFT) + FP_HALF + t.cbr[r] + t.cbg[g] + t.cbb[b]) >> FP_SHIFT;
    raw.clamp(16, 240)
}

#[inline(always)]
fn cr_from(t: &Tables, r: usize, g: usize, b: usize) -> i32 {
    let raw = ((128 << FP_SHIFT) + FP_HALF + t.crr[r] + t.crg[g] + t.crb[b]) >> FP_SHIFT;
    raw.clamp(16, 240)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_colors() {
        // 白 → Y=235, C=128
        assert_eq!(rgb_to_ycbcr_bt709_limited(255, 255, 255), (235, 128, 128));
        // 黑 → Y=16, C=128
        assert_eq!(rgb_to_ycbcr_bt709_limited(0, 0, 0), (16, 128, 128));
        // 红 → 高 Cr、低 Cb（BT.709 limited）
        let (y, cb, cr) = rgb_to_ycbcr_bt709_limited(255, 0, 0);
        assert_eq!((y, cb, cr), (63, 102, 240));
        // 蓝 → 低 Cr、高 Cb
        let (y, cb, cr) = rgb_to_ycbcr_bt709_limited(0, 0, 255);
        assert_eq!((y, cb, cr), (32, 240, 118));
    }

    #[test]
    fn nv12_layout() {
        let mut rgb = vec![0u8; 4 * 4 * 3];
        // 左上 2x2 白，其余黑
        for row in 0..2 {
            for col in 0..2 {
                let i = (row * 4 + col) * 3;
                rgb[i..i + 3].copy_from_slice(&[255, 255, 255]);
            }
        }
        let mut nv12 = Vec::new();
        rgb8_to_nv12_bt709(&rgb, 4, 4, &mut nv12);
        assert_eq!(nv12.len(), 4 * 4 * 3 / 2);
        assert_eq!(nv12[0], 235); // 左上 Y = 白
        assert_eq!(nv12[4 + 3], 16); // 右下 Y = 黑
                                     // 左上色度 = 白的 (128,128)；右下 = 黑的 (128,128)
        let uv = &nv12[16..];
        assert_eq!(uv[0], 128);
        assert_eq!(uv[4 + 2], 128);
    }

    #[test]
    fn xrgb8_single_pass_matches_bt709_reference() {
        let w = 64usize;
        let h = 32usize;
        let stride = w * 4 + 16; // non-tight row pitch
        let mut rgb = vec![0u8; w * h * 3];
        let mut xrgb = vec![0xAAu8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 7 + y * 3) % 256) as u8;
                let g = ((x * 5 + y * 11) % 256) as u8;
                let b = ((x * 13 + y * 2) % 256) as u8;
                let ri = (y * w + x) * 3;
                rgb[ri] = r;
                rgb[ri + 1] = g;
                rgb[ri + 2] = b;
                let xi = y * stride + x * 4;
                xrgb[xi] = b;
                xrgb[xi + 1] = g;
                xrgb[xi + 2] = r;
                xrgb[xi + 3] = 255;
            }
        }
        let mut expected = Vec::new();
        rgb8_to_nv12_bt709(&rgb, w, h, &mut expected);
        let mut actual = Vec::new();
        xrgb8_to_nv12_bt709(&xrgb, stride, w, h, &mut actual);
        assert_eq!(actual.len(), expected.len());
        let max_diff = actual
            .iter()
            .zip(expected.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "packed32_to_nv12_bt709 diverged by {max_diff} (> 1 LSB) from rgb8_to_nv12_bt709"
        );
    }

    #[test]
    fn large_frame_avx2_and_strip_pool_match_scalar() {
        // Exercises both the AVX2 fast path (16px blocks + scalar tail) and multi-threaded StripPool.
        let w = 1046usize;
        let h = 520usize;
        let stride = w * 4 + 24;
        let mut xrgb = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let bi = y * stride + x * 4;
                xrgb[bi] = ((x * 13 + y * 7) % 256) as u8;
                xrgb[bi + 1] = ((x * 5 + y * 11) % 256) as u8;
                xrgb[bi + 2] = ((x * 17 + y * 3) % 256) as u8;
                xrgb[bi + 3] = 255;
            }
        }
        let mut actual = Vec::new();
        xrgb8_to_nv12_bt709(&xrgb, stride, w, h, &mut actual);

        let mut scalar = vec![0u8; w * h * 3 / 2];
        let (y_plane, uv_plane) = scalar.split_at_mut(w * h);
        convert_row_pair_range_scalar(&xrgb, stride, w, h, true, false, y_plane, uv_plane, 0, h / 2);

        assert_eq!(actual.len(), scalar.len());
        let max_diff = actual
            .iter()
            .zip(scalar.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "large-frame SIMD+pool diverged by {max_diff} from scalar LUT"
        );

        // Also test y_invert + bgr_order=false on large frame
        let mut actual_inv = Vec::new();
        packed32_to_nv12_bt709(&xrgb, stride, w, h, false, true, &mut actual_inv);
        let mut scalar_inv = vec![0u8; w * h * 3 / 2];
        let (yi, uvi) = scalar_inv.split_at_mut(w * h);
        convert_row_pair_range_scalar(&xrgb, stride, w, h, false, true, yi, uvi, 0, h / 2);
        let max_diff_inv = actual_inv
            .iter()
            .zip(scalar_inv.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff_inv <= 1,
            "large-frame y_invert+rgbx diverged by {max_diff_inv} from scalar LUT"
        );

        // Verify partial dirty-row update matches full-frame conversion byte-for-byte.
        let mut partial = actual.clone();
        // Modify rows 101..243 in xrgb
        let mut modified = xrgb.clone();
        for y in 101..243 {
            for x in 0..w {
                let bi = y * stride + x * 4;
                modified[bi] = modified[bi].wrapping_add(55);
                modified[bi + 1] = modified[bi + 1].wrapping_add(19);
                modified[bi + 2] = modified[bi + 2].wrapping_add(91);
            }
        }
        let mut expected_full = Vec::new();
        xrgb8_to_nv12_bt709(&modified, stride, w, h, &mut expected_full);
        xrgb8_to_nv12_bt709_rows(&modified, stride, w, h, 101, 243, &mut partial);
        assert_eq!(partial, expected_full);
    }

    #[test]
    fn packed32_supports_rgbx_and_y_invert() {
        let w = 16usize;
        let h = 12usize;
        let stride = w * 4 + 8;
        let mut xrgb = vec![0u8; stride * h];
        let mut xbgr_inv = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 17 + y * 5) % 256) as u8;
                let g = ((x * 9 + y * 13) % 256) as u8;
                let b = ((x * 3 + y * 23) % 256) as u8;
                let bi = y * stride + x * 4;
                xrgb[bi] = b;
                xrgb[bi + 1] = g;
                xrgb[bi + 2] = r;
                xrgb[bi + 3] = 255;

                let inv_bi = (h - 1 - y) * stride + x * 4;
                xbgr_inv[inv_bi] = r;
                xbgr_inv[inv_bi + 1] = g;
                xbgr_inv[inv_bi + 2] = b;
                xbgr_inv[inv_bi + 3] = 255;
            }
        }
        let mut ref_nv12 = Vec::new();
        xrgb8_to_nv12_bt709(&xrgb, stride, w, h, &mut ref_nv12);

        let mut rev_nv12 = Vec::new();
        let mut xbgr = vec![0u8; stride * h];
        for y in 0..h {
            xbgr[y * stride..y * stride + w * 4]
                .copy_from_slice(&xbgr_inv[(h - 1 - y) * stride..(h - 1 - y) * stride + w * 4]);
        }
        packed32_to_nv12_bt709(&xbgr, stride, w, h, false, false, &mut rev_nv12);
        assert_eq!(rev_nv12, ref_nv12);

        let mut inv_nv12 = Vec::new();
        packed32_to_nv12_bt709(&xbgr_inv, stride, w, h, false, true, &mut inv_nv12);
        assert_eq!(inv_nv12, ref_nv12);
    }
}

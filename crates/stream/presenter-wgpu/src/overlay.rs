//! GPU 画面内悬浮提示条与操作反馈气泡（支持中英文与快捷键提示，仅文本变更时重栅格化）。

use ab_glyph::{Font, FontVec, GlyphId, PxScale, ScaleFont};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudTone {
    /// 悬停按钮提示
    Tooltip,
    /// 一般状态反馈
    Info,
    /// 操作成功反馈
    Success,
    /// 提示/不可操作/异常警告
    Warn,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HudHintState {
    pub text: String,
    pub tone: HudTone,
    /// 期望居中对齐的窗口物理 X 坐标；None 表示水平居中
    pub anchor_x_px: Option<f32>,
    /// 期望贴靠的窗口物理 Y 坐标（above_anchor=false 时作为顶部 y；true 时作为底部 y）
    pub anchor_y_px: f32,
    /// DPI 缩放百分比（100..=300）
    pub scale_pct: u16,
    /// true 表示气泡绘制在 anchor_y_px 上方（如手机底部控制栏提示）
    pub above_anchor: bool,
}

pub(crate) const OVERLAY_SHADER: &str = r#"
struct VsOut { @builtin(position) pos: vec4f, @location(0) uv: vec2f };

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VsOut {
    var p = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let xy = p[vi];
    var out: VsOut;
    out.pos = vec4f(xy, 0.0, 1.0);
    out.uv = vec2f((xy.x + 1.0) * 0.5, 1.0 - (xy.y + 1.0) * 0.5);
    return out;
}

@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var tex: texture_2d<f32>;

@fragment
fn fs(in: VsOut) -> @location(0) vec4f {
    return textureSample(tex, samp, in.uv);
}
"#;

static SYSTEM_FONTS: OnceLock<Vec<FontVec>> = OnceLock::new();

pub(crate) fn load_system_fonts() -> &'static [FontVec] {
    SYSTEM_FONTS.get_or_init(|| {
        let mut fonts = Vec::new();
        let mut try_load = |path: &std::path::Path, preferred_indices: &[u32]| {
            let Ok(bytes) = std::fs::read(path) else {
                return false;
            };
            for &idx in preferred_indices {
                if let Ok(font) = FontVec::try_from_vec_and_index(bytes.clone(), idx) {
                    fonts.push(font);
                    return true;
                }
            }
            if let Ok(font) = FontVec::try_from_vec(bytes) {
                fonts.push(font);
                return true;
            }
            false
        };

        #[cfg(windows)]
        {
            let windir = std::env::var_os("WINDIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
            let dir = windir.join("Fonts");
            // 优先 Microsoft YaHei UI (index 1) / Microsoft YaHei (index 0)
            let got_cjk = try_load(&dir.join("msyh.ttc"), &[1, 0])
                || try_load(&dir.join("msyh.ttf"), &[0])
                || try_load(&dir.join("simhei.ttf"), &[0])
                || try_load(&dir.join("simsun.ttc"), &[0]);
            let _ = try_load(&dir.join("segoeui.ttf"), &[0])
                || try_load(&dir.join("arial.ttf"), &[0]);
            if !got_cjk {
                let _ = try_load(&dir.join("YuGothM.ttc"), &[0]);
            }
        }

        #[cfg(not(windows))]
        {
            let cjk_candidates: &[(&str, &[u32])] = &[
                // Noto Sans CJK TTC: index 2 = Simplified Chinese (SC)
                ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", &[2, 0]),
                ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", &[2, 0]),
                ("/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc", &[2, 0]),
                ("/usr/share/fonts/harmonyos-sans/HarmonyOS_Sans_SC_Regular.ttf", &[0]),
                ("/usr/share/fonts/wenquanyi/wqy-microhei/wqy-microhei.ttc", &[0]),
                ("/usr/share/fonts/wenquanyi/wqy-zenhei/wqy-zenhei.ttc", &[0]),
                ("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc", &[0]),
                ("/usr/share/fonts/droid/DroidSansFallbackFull.ttf", &[0]),
            ];
            for (path, indices) in cjk_candidates {
                if try_load(std::path::Path::new(path), indices) {
                    break;
                }
            }
            let latin_candidates: &[&str] = &[
                "/usr/share/fonts/TTF/DejaVuSans.ttf",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
                "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
                "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                "/usr/share/fonts/cantarell/Cantarell-Regular.otf",
            ];
            for path in latin_candidates {
                if try_load(std::path::Path::new(path), &[0]) {
                    break;
                }
            }
        }

        fonts
    })
}

pub(crate) fn find_glyph(fonts: &[FontVec], ch: char) -> Option<(usize, GlyphId)> {
    for (i, font) in fonts.iter().enumerate() {
        let gid = font.glyph_id(ch);
        if gid.0 != 0 {
            return Some((i, gid));
        }
    }
    None
}

pub(crate) fn blend_pixel(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: f32) {
    let sa = sa.clamp(0.0, 1.0);
    if sa <= 0.001 {
        return;
    }
    let da = f32::from(dst[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 0.001 {
        return;
    }
    let blend = |s: u8, d: u8| -> u8 {
        let v = (f32::from(s) * sa + f32::from(d) * da * (1.0 - sa)) / out_a;
        v.round().clamp(0.0, 255.0) as u8
    };
    dst[0] = blend(sr, dst[0]);
    dst[1] = blend(sg, dst[1]);
    dst[2] = blend(sb, dst[2]);
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

pub(crate) fn sd_round_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    outside + inside - r
}

pub(crate) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// 将中文/英文提示文本栅格化为圆角半透明 RGBA8 气泡纹理。
pub fn rasterize_hud_pill(
    text: &str,
    tone: HudTone,
    scale_pct: u16,
    max_width_px: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let text = text.trim();
    if text.is_empty() || max_width_px < 64 {
        return None;
    }
    let fonts = load_system_fonts();
    if fonts.is_empty() {
        return None;
    }

    let s = f32::from(if scale_pct == 0 {
        100
    } else {
        scale_pct.clamp(100, 300)
    }) / 100.0;
    let px_scale = PxScale::from(14.5 * s);
    let pad_x = (12.0 * s).round();
    let pad_y = (7.0 * s).round();
    let dot_r = (3.4 * s).max(2.5);
    let dot_space = (12.0 * s).round();
    let max_text_w = (max_width_px as f32 - pad_x * 2.0 - dot_space).max(32.0);

    // 按字形布局，超出最大宽度时截断并补省略号
    struct PlacedGlyph {
        font_idx: usize,
        gid: GlyphId,
        x: f32,
    }

    let primary = fonts[0].as_scaled(px_scale);
    let ascent = primary.ascent();
    let descent = primary.descent();
    let line_h = (ascent - descent).max(px_scale.y);

    let ellipsis_w = find_glyph(fonts, '…')
        .map(|(fi, gid)| fonts[fi].as_scaled(px_scale).h_advance(gid))
        .unwrap_or(10.0 * s);

    let mut placed = Vec::with_capacity(text.chars().count());
    let mut pen_x = 0.0f32;
    let mut prev: Option<(usize, GlyphId)> = None;
    let mut truncated = false;

    for ch in text.chars() {
        if ch == '\n' || ch == '\r' {
            continue;
        }
        let Some((fi, gid)) = find_glyph(fonts, ch) else {
            pen_x += 6.0 * s;
            prev = None;
            continue;
        };
        let sf = fonts[fi].as_scaled(px_scale);
        let kern = match prev {
            Some((pfi, pgid)) if pfi == fi => sf.kern(pgid, gid),
            _ => 0.0,
        };
        let adv = sf.h_advance(gid);
        if pen_x + kern + adv > max_text_w {
            truncated = true;
            break;
        }
        pen_x += kern;
        placed.push(PlacedGlyph {
            font_idx: fi,
            gid,
            x: pen_x,
        });
        pen_x += adv;
        prev = Some((fi, gid));
    }

    if truncated {
        while let Some(last) = placed.last() {
            if last.x + ellipsis_w <= max_text_w {
                break;
            }
            pen_x = last.x;
            placed.pop();
        }
        if let Some((fi, gid)) = find_glyph(fonts, '…') {
            placed.push(PlacedGlyph {
                font_idx: fi,
                gid,
                x: pen_x,
            });
            pen_x += fonts[fi].as_scaled(px_scale).h_advance(gid);
        }
    }

    if placed.is_empty() {
        return None;
    }

    let w = (pad_x * 2.0 + dot_space + pen_x).ceil().clamp(48.0, max_width_px as f32) as u32;
    let h = (pad_y * 2.0 + line_h).ceil().clamp(24.0, 96.0 * s) as u32;
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];

    let (bg_rgb, border_rgb, dot_rgb, text_rgb): ([u8; 3], [u8; 3], [u8; 3], [u8; 3]) = match tone {
        HudTone::Tooltip => (
            [15, 22, 34],
            [62, 82, 114],
            [96, 165, 250],
            [236, 242, 250],
        ),
        HudTone::Info => (
            [14, 24, 38],
            [56, 138, 196],
            [56, 189, 248],
            [238, 246, 255],
        ),
        HudTone::Success => (
            [12, 28, 28],
            [42, 152, 118],
            [52, 211, 153],
            [232, 252, 244],
        ),
        HudTone::Warn => (
            [34, 25, 14],
            [184, 130, 44],
            [251, 191, 36],
            [255, 246, 224],
        ),
    };

    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.5;
    let bx = cx - 1.0;
    let by = cy - 1.0;
    let radius = (10.0 * s).min(by);
    let dot_cx = pad_x + dot_r;
    let dot_cy = cy;

    for y in 0..h {
        let py = y as f32 + 0.5;
        let row = (y as usize) * (w as usize) * 4;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let d = sd_round_box(px - cx, py - cy, bx, by, radius);
            let cap_a = 1.0 - smoothstep(-0.75, 0.75, d);
            if cap_a <= 0.002 {
                continue;
            }
            let idx = row + (x as usize) * 4;
            let border_a = (1.0 - smoothstep(0.0, 1.3, d.abs())) * 0.92;
            let mut r = bg_rgb[0] as f32;
            let mut g = bg_rgb[1] as f32;
            let mut b = bg_rgb[2] as f32;
            if border_a > 0.01 {
                r = r * (1.0 - border_a) + border_rgb[0] as f32 * border_a;
                g = g * (1.0 - border_a) + border_rgb[1] as f32 * border_a;
                b = b * (1.0 - border_a) + border_rgb[2] as f32 * border_a;
            }
            let a = (0.92 * cap_a).max(border_a * cap_a);
            rgba[idx] = r.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;

            // 左侧状态圆点
            let dd = ((px - dot_cx).powi(2) + (py - dot_cy).powi(2)).sqrt() - dot_r;
            let dot_a = 1.0 - smoothstep(-0.65, 0.65, dd);
            if dot_a > 0.01 {
                blend_pixel(&mut rgba[idx..idx + 4], dot_rgb[0], dot_rgb[1], dot_rgb[2], dot_a);
            }
        }
    }

    // 栅格化文字字形
    let text_origin_x = pad_x + dot_space;
    let baseline_y = ((h as f32 - line_h) * 0.5 + ascent).round();
    for pg in placed {
        let font = &fonts[pg.font_idx];
        let glyph = pg.gid.with_scale_and_position(
            px_scale,
            ab_glyph::point(text_origin_x + pg.x, baseline_y),
        );
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            let ox = bounds.min.x.floor() as i32;
            let oy = bounds.min.y.floor() as i32;
            outlined.draw(|gx, gy, cov| {
                let px = ox + gx as i32;
                let py = oy + gy as i32;
                if px >= 0 && py >= 0 && (px as u32) < w && (py as u32) < h && cov > 0.01 {
                    let idx = ((py as usize) * (w as usize) + (px as usize)) * 4;
                    blend_pixel(
                        &mut rgba[idx..idx + 4],
                        text_rgb[0],
                        text_rgb[1],
                        text_rgb[2],
                        cov,
                    );
                }
            });
        }
    }

    Some((w, h, rgba))
}

pub(crate) struct HudOverlay {
    pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    cached_key: Option<(String, HudTone, u16, u32)>,
    cached_tex: Option<(u32, u32, wgpu::Texture, wgpu::BindGroup)>,
}

impl HudOverlay {
    pub fn new(device: &wgpu::Device, surface_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hud-overlay"),
            source: wgpu::ShaderSource::Wgsl(OVERLAY_SHADER.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hud-overlay-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hud-overlay-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hud-overlay-pipe"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("hud-overlay-samp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            pipeline,
            bgl,
            sampler,
            cached_key: None,
            cached_tex: None,
        }
    }

    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        hint: Option<&HudHintState>,
        surf_w: u32,
        surf_h: u32,
    ) -> Option<(f32, f32, f32, f32)> {
        let hint = hint?;
        if hint.text.trim().is_empty() || surf_w < 160 || surf_h < 64 {
            return None;
        }
        let max_w = surf_w.saturating_sub(24).clamp(120, 820);
        let key = (hint.text.clone(), hint.tone, hint.scale_pct, max_w);
        if self.cached_key.as_ref() != Some(&key) {
            self.cached_key = Some(key);
            let Some((tw, th, rgba)) =
                rasterize_hud_pill(&hint.text, hint.tone, hint.scale_pct, max_w)
            else {
                self.cached_tex = None;
                return None;
            };
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("hud-overlay-tex"),
                size: wgpu::Extent3d {
                    width: tw,
                    height: th,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(tw * 4),
                    rows_per_image: Some(th),
                },
                wgpu::Extent3d {
                    width: tw,
                    height: th,
                    depth_or_array_layers: 1,
                },
            );
            let view = tex.create_view(&Default::default());
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hud-overlay-bg"),
                layout: &self.bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                ],
            });
            self.cached_tex = Some((tw, th, tex, bg));
        }

        let (tw, th, _, _) = self.cached_tex.as_ref()?;
        let fw = *tw as f32;
        let fh = *th as f32;
        let sw = surf_w as f32;
        let sh = surf_h as f32;
        let margin_x = 8.0f32.min((sw - fw).max(0.0) * 0.5);
        let anchor_x = hint.anchor_x_px.unwrap_or(sw * 0.5);
        let x = (anchor_x - fw * 0.5).clamp(margin_x, (sw - fw - margin_x).max(margin_x));
        let raw_y = if hint.above_anchor {
            hint.anchor_y_px - fh
        } else {
            hint.anchor_y_px
        };
        let y = raw_y.clamp(4.0, (sh - fh - 4.0).max(4.0));
        crate::clamp_viewport_to_target(x, y, fw, fh, surf_w, surf_h)
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, rect: (f32, f32, f32, f32)) {
        let Some((_, _, _, bg)) = self.cached_tex.as_ref() else {
            return;
        };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bg, &[]);
        pass.set_viewport(rect.0, rect.1, rect.2, rect.3, 0.0, 1.0);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_chinese_and_ascii_tooltip_pill_cleanly() {
        let res = rasterize_hud_pill("切换全屏 (F11) · 智能自适应", HudTone::Tooltip, 100, 640);
        let (w, h, rgba) = res.expect("system fonts should rasterize Chinese tooltip");
        assert!(w >= 80 && w <= 640, "unexpected pill width {w}");
        assert!(h >= 24 && h <= 64, "unexpected pill height {h}");
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
        // 至少有明显数量的亮文字像素（高于背景底色）
        let bright_pixels = rgba
            .chunks_exact(4)
            .filter(|px| px[3] > 200 && px[0] > 170 && px[1] > 170 && px[2] > 170)
            .count();
        assert!(
            bright_pixels > 80,
            "expected rendered text pixels, found only {bright_pixels}"
        );
    }

    #[test]
    fn truncates_overlong_tooltip_without_exceeding_max_width() {
        let long = "这是一段非常非常长的测试提示文字，用来验证超出窗口宽度时会自动截断并且不会越界导致渲染崩溃";
        let (w, h, _) =
            rasterize_hud_pill(long, HudTone::Warn, 125, 220).expect("should truncate cleanly");
        assert!(w <= 220, "width {w} exceeded max_width 220");
        assert!(h >= 24);
    }
}

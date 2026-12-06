#![allow(clippy::all)]
//! 桌面呈现器（viewer/loopback 共用）：NV12(BT.709 limited) → RGB，vsync FIFO。
//! 显式 CPU 上传，或 Linux EGL DMA-BUF 导入；两条路径均固定 BT.709 limited。

use anyhow::{Context, Result};
use media::{FrameMeta, GpuFrame, PresentStats, PresentationMailbox, Presenter};
use std::sync::Arc;

#[cfg(target_os = "linux")]
mod dmabuf;

mod overlay;
pub use overlay::{HudHintState, HudTone};

mod phone_panel;
pub use phone_panel::{
    PhoneAppItem, PhonePanelHit, PhonePanelMode, PhonePanelState, PhoneVirtualSession,
};

#[cfg(all(test, target_os = "linux"))]
mod dmabuf_tests;

#[cfg(target_os = "linux")]
struct PendingImport {
    submission: wgpu::SubmissionIndex,
    done: Arc<std::sync::atomic::AtomicBool>,
    _frame: media::DmabufFrame,
    _textures: [wgpu::Texture; 2],
}

/// 将浮点视口矩形严格钳制在目标表面 `[0, target_w] × [0, target_h]` 内，
/// 消除诸如 `1920 * (1728.0f32 / 1920.0f32) = 1728.0001` 导致的 1-ULP 越界与 wgpu 校验 panic。
fn clamp_viewport_to_target(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    target_w: u32,
    target_h: u32,
) -> Option<(f32, f32, f32, f32)> {
    if target_w == 0
        || target_h == 0
        || !x.is_finite()
        || !y.is_finite()
        || !w.is_finite()
        || !h.is_finite()
    {
        return None;
    }
    let tw = target_w as f32;
    let th = target_h as f32;
    let x = x.clamp(0.0, tw);
    let y = y.clamp(0.0, th);
    let mut w = w.min(tw - x);
    let mut h = h.min(th - y);
    while x + w > tw && w > 0.0 {
        w = f32::from_bits(w.to_bits() - 1);
    }
    while y + h > th && h > 0.0 {
        h = f32::from_bits(h.to_bits() - 1);
    }
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((x, y, w, h))
}

/// 视频在窗口物理像素中的显示区域；呈现和输入共用同一几何约定。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoFitMode {
    #[default]
    Contain,
    Cover,
    Stretch,
}

impl VideoFitMode {
    pub fn next(self) -> Self {
        match self {
            Self::Contain => Self::Cover,
            Self::Cover => Self::Stretch,
            Self::Stretch => Self::Contain,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Contain => "完整适应（保留比例）",
            Self::Cover => "裁边满屏（无黑边）",
            Self::Stretch => "拉伸铺满（无裁剪无黑边）",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoViewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub uv_x: f32,
    pub uv_y: f32,
    pub uv_w: f32,
    pub uv_h: f32,
}

impl VideoViewport {
    pub fn fit(video: (u32, u32), window: (u32, u32)) -> Option<Self> {
        Self::fit_with_insets_mode(video, window, 0, 0, VideoFitMode::Contain)
    }

    pub fn fit_with_bottom_inset(
        video: (u32, u32),
        window: (u32, u32),
        bottom_inset: u32,
    ) -> Option<Self> {
        Self::fit_with_insets_mode(video, window, 0, bottom_inset, VideoFitMode::Contain)
    }

    pub fn fit_with_insets(
        video: (u32, u32),
        window: (u32, u32),
        top_inset: u32,
        bottom_inset: u32,
    ) -> Option<Self> {
        Self::fit_with_insets_mode(video, window, top_inset, bottom_inset, VideoFitMode::Contain)
    }

    pub fn fit_with_insets_mode(
        video: (u32, u32),
        window: (u32, u32),
        top_inset: u32,
        bottom_inset: u32,
        mode: VideoFitMode,
    ) -> Option<Self> {
        let avail_h = window
            .1
            .saturating_sub(top_inset)
            .saturating_sub(bottom_inset);
        if video.0 == 0 || video.1 == 0 || window.0 == 0 || avail_h == 0 {
            return None;
        }
        let win_w = f64::from(window.0);
        let avail_hf = f64::from(avail_h);
        let top_f = f64::from(top_inset);

        match mode {
            VideoFitMode::Contain => {
                let scale = (win_w / f64::from(video.0)).min(avail_hf / f64::from(video.1));
                let width = (f64::from(video.0) * scale).clamp(1.0, win_w);
                let height = (f64::from(video.1) * scale).clamp(1.0, avail_hf);
                let x = ((win_w - width) * 0.5).clamp(0.0, (win_w - width).max(0.0));
                let y = (top_f + (avail_hf - height) * 0.5)
                    .clamp(top_f, (top_f + avail_hf - height).max(top_f));
                let (x, y, width, height) = clamp_viewport_to_target(
                    x as f32,
                    y as f32,
                    width as f32,
                    height as f32,
                    window.0,
                    window.1,
                )?;
                Some(Self {
                    x,
                    y,
                    width,
                    height,
                    uv_x: 0.0,
                    uv_y: 0.0,
                    uv_w: 1.0,
                    uv_h: 1.0,
                })
            }
            VideoFitMode::Stretch => {
                let (x, y, width, height) = clamp_viewport_to_target(
                    0.0,
                    top_f as f32,
                    win_w as f32,
                    avail_hf as f32,
                    window.0,
                    window.1,
                )?;
                Some(Self {
                    x,
                    y,
                    width,
                    height,
                    uv_x: 0.0,
                    uv_y: 0.0,
                    uv_w: 1.0,
                    uv_h: 1.0,
                })
            }
            VideoFitMode::Cover => {
                let (x, y, width, height) = clamp_viewport_to_target(
                    0.0,
                    top_f as f32,
                    win_w as f32,
                    avail_hf as f32,
                    window.0,
                    window.1,
                )?;
                let win_aspect = win_w / avail_hf;
                let vid_aspect = f64::from(video.0) / f64::from(video.1);
                let (uv_x, uv_y, uv_w, uv_h) = if win_aspect > vid_aspect {
                    let dv = (vid_aspect / win_aspect).clamp(0.05, 1.0);
                    (0.0, ((1.0 - dv) * 0.5) as f32, 1.0, dv as f32)
                } else {
                    let du = (win_aspect / vid_aspect).clamp(0.05, 1.0);
                    (((1.0 - du) * 0.5) as f32, 0.0, du as f32, 1.0)
                };
                Some(Self {
                    x,
                    y,
                    width,
                    height,
                    uv_x,
                    uv_y,
                    uv_w,
                    uv_h,
                })
            }
        }
    }

    /// 黑边位置不发送远端移动；有效区域按 UV 视口精确映射到协议的绝对坐标（支持 Contain / Cover / Stretch）。
    pub fn pointer(self, x: f64, y: f64) -> Option<(u16, u16)> {
        let nx = (x - f64::from(self.x)) / f64::from(self.width);
        let ny = (y - f64::from(self.y)) / f64::from(self.height);
        if !(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny) {
            return None;
        }
        let u = (f64::from(self.uv_x) + nx * f64::from(self.uv_w)).clamp(0.0, 1.0);
        let v = (f64::from(self.uv_y) + ny * f64::from(self.uv_h)).clamp(0.0, 1.0);
        Some((
            (u * f64::from(u16::MAX)).round() as u16,
            (v * f64::from(u16::MAX)).round() as u16,
        ))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopBarHit {
    SplitApp,
    Drag,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DockButton {
    Back = 0,
    Recents = 1,
    Home = 2,
    ScreenOff = 3,
    Rotate = 4,
    AlwaysOnTop = 5,
    AppPanel = 6,
    Settings = 7,
}

impl DockButton {
    pub const COUNT: usize = 8;

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Back => "返回 (右键 / Esc)",
            Self::Recents => "多任务视图 (F3)",
            Self::Home => "回到桌面 (中键 / Home)",
            Self::ScreenOff => "息屏控机 (Ctrl+Alt+O)",
            Self::Rotate => "旋转屏幕 (Ctrl+Alt+R)",
            Self::AlwaysOnTop => "浮窗置顶 / 平铺切换 (Ctrl+Alt+T)",
            Self::AppPanel => "应用面板 · 小窗启动 App",
            Self::Settings => "串流与浮窗设置",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhoneDockState {
    pub visible: bool,
    pub top_height_px: u32,
    pub top_hovered: Option<TopBarHit>,
    pub top_pressed: Option<TopBarHit>,
    pub height_px: u32,
    pub hovered: Option<DockButton>,
    pub pressed: Option<DockButton>,
    pub screen_off: bool,
    pub always_on_top: bool,
    pub apps_open: bool,
    pub settings_open: bool,
    pub transfer_permille: Option<u16>,
}

impl PhoneDockState {
    pub fn effective_top_height(&self, window_h: u32) -> u32 {
        if self.visible
            && self.top_height_px > 0
            && window_h
                > self
                    .top_height_px
                    .saturating_add(self.height_px)
                    .saturating_add(64)
        {
            self.top_height_px
        } else {
            0
        }
    }

    pub fn effective_height(&self, window_h: u32) -> u32 {
        if !self.visible
            || self.height_px == 0
            || window_h
                <= self
                    .top_height_px
                    .saturating_add(self.height_px)
                    .saturating_add(32)
        {
            0
        } else {
            self.height_px
        }
    }

    pub fn hit_test_top(&self, window: (u32, u32), x: f64, y: f64) -> Option<TopBarHit> {
        let eff_top = self.effective_top_height(window.1);
        if eff_top == 0 || window.0 == 0 {
            return None;
        }
        if y < 0.0 || y >= f64::from(eff_top) || x < 0.0 || x >= f64::from(window.0) {
            return None;
        }
        let btn_w = (f64::from(eff_top) * 1.35).min(f64::from(window.0) * 0.30);
        if x < btn_w {
            Some(TopBarHit::SplitApp)
        } else if x >= f64::from(window.0) - btn_w {
            Some(TopBarHit::Close)
        } else {
            Some(TopBarHit::Drag)
        }
    }

    pub fn hit_test(&self, window: (u32, u32), x: f64, y: f64) -> Option<DockButton> {
        let eff_h = self.effective_height(window.1);
        if eff_h == 0 || window.0 == 0 {
            return None;
        }
        let top = f64::from(window.1 - eff_h);
        if y < top || y >= f64::from(window.1) || x < 0.0 || x >= f64::from(window.0) {
            return None;
        }
        let bar_w = f64::from(window.0).min(f64::from(eff_h) * 11.2);
        let left = (f64::from(window.0) - bar_w) * 0.5;
        let rel_x = x - left;
        if rel_x < 0.0 || rel_x >= bar_w {
            return None;
        }
        let idx = ((rel_x / bar_w) * (DockButton::COUNT as f64)).floor() as usize;
        match idx {
            0 => Some(DockButton::Back),
            1 => Some(DockButton::Recents),
            2 => Some(DockButton::Home),
            3 => Some(DockButton::ScreenOff),
            4 => Some(DockButton::Rotate),
            5 => Some(DockButton::AlwaysOnTop),
            6 => Some(DockButton::AppPanel),
            7 => Some(DockButton::Settings),
            _ => None,
        }
    }

    pub fn top_button_center_x(&self, window: (u32, u32), hit: TopBarHit) -> Option<f32> {
        let eff_top = self.effective_top_height(window.1);
        if eff_top == 0 || window.0 == 0 {
            return None;
        }
        let btn_w = ((eff_top as f32) * 1.35).min((window.0 as f32) * 0.30);
        Some(match hit {
            TopBarHit::SplitApp => btn_w * 0.5,
            TopBarHit::Drag => (window.0 as f32) * 0.5,
            TopBarHit::Close => (window.0 as f32) - btn_w * 0.5,
        })
    }

    pub fn dock_button_center_x(&self, window: (u32, u32), btn: DockButton) -> Option<f32> {
        let eff_h = self.effective_height(window.1);
        if eff_h == 0 || window.0 == 0 {
            return None;
        }
        let bar_w = (window.0 as f32).min((eff_h as f32) * 11.2);
        let left = ((window.0 as f32) - bar_w) * 0.5;
        let slot_w = bar_w / (DockButton::COUNT as f32);
        Some(left + (f32::from(btn as u8) + 0.5) * slot_w)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StreamBarButton {
    Fullscreen = 0,
    MouseCapture = 1,
    CycleDisplay = 2,
    FitResolution = 3,
    AudioMode = 4,
    AlwaysOnTop = 5,
    Disconnect = 6,
}

impl StreamBarButton {
    pub const COUNT: usize = 7;

    pub fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::Fullscreen),
            1 => Some(Self::MouseCapture),
            2 => Some(Self::CycleDisplay),
            3 => Some(Self::FitResolution),
            4 => Some(Self::AudioMode),
            5 => Some(Self::AlwaysOnTop),
            6 => Some(Self::Disconnect),
            _ => None,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Fullscreen => "切换全屏 (F11)",
            Self::MouseCapture => "相对鼠标锁定 (Ctrl+Alt+M)",
            Self::CycleDisplay => "切换远端显示器 (Ctrl+Alt+D)",
            Self::FitResolution => "适配窗口分辨率与缩放 (Ctrl+Alt+R)",
            Self::AudioMode => "切换声音输出模式 (Ctrl+Alt+A)",
            Self::AlwaysOnTop => "窗口置顶切换 (Ctrl+Alt+T)",
            Self::Disconnect => "断开连接",
        }
    }
}

/// 桌面串流窗口顶部居中的极简悬浮控制条（默认收起为细条，悬停展开为 7 键半透明胶囊）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamBarState {
    pub visible: bool,
    pub expanded: bool,
    /// 窗口 DPI 缩放百分比（100..=300），用于物理像素坐标计算。
    pub scale_pct: u16,
    pub hovered: Option<StreamBarButton>,
    pub pressed: Option<StreamBarButton>,
    pub fullscreen: bool,
    /// 0 = ViewerOnly, 1 = HostOnly(本端静音), 2 = Both
    pub audio_mode_idx: u8,
    pub always_on_top: bool,
}

impl StreamBarState {
    fn scale(&self) -> f32 {
        let pct = if self.scale_pct == 0 {
            100
        } else {
            self.scale_pct.clamp(100, 300)
        };
        f32::from(pct) / 100.0
    }

    fn can_show(&self, window: (u32, u32)) -> bool {
        self.visible && window.0 >= 320 && window.1 >= 200
    }

    /// 返回悬浮条绘制视口 `(x, y, w, h)`（物理像素）。
    pub fn render_rect(&self, window: (u32, u32)) -> Option<(f32, f32, f32, f32)> {
        if !self.can_show(window) {
            return None;
        }
        let s = self.scale();
        let win_w = window.0 as f32;
        if !self.expanded {
            let w = (96.0 * s).min(win_w);
            let h = (18.0 * s).min(window.1 as f32);
            let x = ((win_w - w) * 0.5).max(0.0);
            clamp_viewport_to_target(x, 0.0, w, h, window.0, window.1)
        } else {
            let max_w = (win_w - 16.0 * s).max(180.0 * s).min(win_w);
            let w = (264.0 * s).min(max_w);
            let h = (36.0 * s).min(window.1 as f32);
            let x = ((win_w - w) * 0.5).max(0.0);
            let y = (8.0 * s).min((window.1 as f32 - h).max(0.0));
            clamp_viewport_to_target(x, y, w, h, window.0, window.1)
        }
    }

    /// 收起状态下鼠标进入顶部居中窄热区时触发展开（不干扰远端全屏标签页/关闭按钮）。
    pub fn hits_expand_trigger(&self, window: (u32, u32), x: f64, y: f64) -> bool {
        if !self.can_show(window) {
            return false;
        }
        let s = f64::from(self.scale());
        let trigger_w = (112.0 * s).min(f64::from(window.0) * 0.35);
        let left = (f64::from(window.0) - trigger_w) * 0.5;
        x >= left && x <= left + trigger_w && y >= 0.0 && y <= 18.0 * s
    }

    /// 展开状态下允许鼠标停留在胶囊及上下小缓冲带内而不收起。
    pub fn contains_keep_open(&self, window: (u32, u32), x: f64, y: f64) -> bool {
        if !self.can_show(window) || !self.expanded {
            return false;
        }
        let Some((rx, ry, rw, rh)) = self.render_rect(window) else {
            return false;
        };
        let pad = 12.0 * f64::from(self.scale());
        x >= f64::from(rx) - pad
            && x <= f64::from(rx + rw) + pad
            && y >= 0.0
            && y <= f64::from(ry + rh) + pad
    }

    /// 鼠标是否落在展开胶囊可视化区域内（为 true 时消费点击，不穿透给远端桌面）。
    pub fn captures_pointer(&self, window: (u32, u32), x: f64, y: f64) -> bool {
        if !self.can_show(window) || !self.expanded {
            return false;
        }
        let Some((rx, ry, rw, rh)) = self.render_rect(window) else {
            return false;
        };
        x >= f64::from(rx)
            && x <= f64::from(rx + rw)
            && y >= f64::from(ry)
            && y <= f64::from(ry + rh)
    }

    pub fn hit_test(&self, window: (u32, u32), x: f64, y: f64) -> Option<StreamBarButton> {
        if !self.captures_pointer(window, x, y) {
            return None;
        }
        let (rx, _ry, rw, _rh) = self.render_rect(window)?;
        let pad_x = 8.0 * f64::from(self.scale());
        let inner_w = (f64::from(rw) - pad_x * 2.0).max(1.0);
        // 胶囊左右小圆角内边距自动吸附到首/尾按钮，避免边缘点击死区
        let rel_x = (x - (f64::from(rx) + pad_x)).clamp(0.0, inner_w - 1e-4);
        let idx = ((rel_x / inner_w) * (StreamBarButton::COUNT as f64))
            .floor()
            .clamp(0.0, (StreamBarButton::COUNT - 1) as f64) as usize;
        StreamBarButton::from_index(idx)
    }

    /// 返回展开胶囊中指定按钮的水平中心 X（物理像素），用于悬浮提示精准对齐。
    pub fn button_center_x(&self, window: (u32, u32), btn: StreamBarButton) -> Option<f32> {
        if !self.expanded {
            return None;
        }
        let (rx, _ry, rw, _rh) = self.render_rect(window)?;
        let pad_x = 8.0 * self.scale();
        let inner_w = (rw - pad_x * 2.0).max(1.0);
        let slot_w = inner_w / (StreamBarButton::COUNT as f32);
        Some(rx + pad_x + (f32::from(btn as u8) + 0.5) * slot_w)
    }

    /// 返回提示气泡贴靠在顶部控制条正下方的 Y 坐标（物理像素）。
    pub fn tooltip_anchor_y(&self, window: (u32, u32)) -> f32 {
        let s = self.scale();
        if let Some((_rx, ry, _rw, rh)) = self.render_rect(window) {
            ry + rh + 6.0 * s
        } else {
            14.0 * s
        }
    }
}

const SHADER: &str = r#"
struct VsOut { @builtin(position) pos: vec4f, @location(0) uv: vec2f };

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VsOut {
    var p = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let xy = p[vi];
    var out: VsOut;
    out.pos = vec4f(xy, 0.0, 1.0);
    // NDC y 向上，纹理 v=0 为图像首行 → 翻转
    out.uv = vec2f((xy.x + 1.0) * 0.5, 1.0 - (xy.y + 1.0) * 0.5);
    return out;
}

@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var tex_y: texture_2d<f32>;
@group(0) @binding(2) var tex_uv: texture_2d<f32>;
@group(1) @binding(0) var<uniform> uv_crop: vec4f;

fn yuv_to_rgb(y: f32, u: f32, v: f32) -> vec3f {
    // BT.709 limited → 全摆幅 RGB
    let yl = (y - 16.0 / 255.0) / (219.0 / 255.0);
    let ul = (u - 128.0 / 255.0) / (224.0 / 255.0);
    let vl = (v - 128.0 / 255.0) / (224.0 / 255.0);
    let r = yl + 1.5748 * vl;
    let g = yl - 0.1873 * ul - 0.4681 * vl;
    let b = yl + 1.8556 * ul;
    return clamp(vec3f(r, g, b), vec3f(0.0), vec3f(1.0));
}

fn catmull_weights(t: f32) -> vec4f {
    let t2 = t * t;
    let t3 = t2 * t;
    return vec4f(
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    );
}

fn load_y(p: vec2i, max_y: vec2i) -> f32 {
    return textureLoad(tex_y, clamp(p, vec2i(0), max_y), 0).r;
}

fn load_y_bil(p: vec2f, max_y: vec2i) -> f32 {
    let base = vec2i(floor(p));
    let f = p - vec2f(base);
    let y00 = load_y(base, max_y);
    let y10 = load_y(base + vec2i(1, 0), max_y);
    let y01 = load_y(base + vec2i(0, 1), max_y);
    let y11 = load_y(base + vec2i(1, 1), max_y);
    return mix(mix(y00, y10, f.x), mix(y01, y11, f.x), f.y);
}

// 4x4 Catmull-Rom bicubic + adaptive 5-tap clamped CAS for 1:1 / upscale,
// plus 4-tap supersampled box filter + clamped micro-sharpening for >1.25x downscale
// (critical for crisp text on high-DPI mobile streams displayed inside 1080p desktop windows).
// Uses textureLoad so both DMA-BUF EGL textures and CPU-uploaded planes behave identically.
fn sample_luma(uv: vec2f, step_xy: vec2f, step_px: f32) -> f32 {
    let max_y = max(vec2i(VISIBLE_SIZE) - vec2i(1), vec2i(0));
    let p = uv * VISIBLE_SIZE - 0.5;
    let base = vec2i(floor(p));
    let f = p - vec2f(base);

    let y00 = load_y(base, max_y);
    let y10 = load_y(base + vec2i(1, 0), max_y);
    let y01 = load_y(base + vec2i(0, 1), max_y);
    let y11 = load_y(base + vec2i(1, 1), max_y);
    let bil = mix(mix(y00, y10, f.x), mix(y01, y11, f.x), f.y);
    if (step_px > 1.25) {
        let half_span = clamp(step_xy * 0.25, vec2f(0.25), vec2f(1.25));
        let s00 = load_y_bil(p + vec2f(-half_span.x, -half_span.y), max_y);
        let s10 = load_y_bil(p + vec2f( half_span.x, -half_span.y), max_y);
        let s01 = load_y_bil(p + vec2f(-half_span.x,  half_span.y), max_y);
        let s11 = load_y_bil(p + vec2f( half_span.x,  half_span.y), max_y);
        let area = 0.25 * (s00 + s10 + s01 + s11);
        let min_s = min(bil, min(min(s00, s10), min(s01, s11)));
        let max_s = max(bil, max(max(s00, s10), max(s01, s11)));
        return clamp(area + (bil - area) * 0.22, min_s, max_s);
    }

    let wx = catmull_weights(f.x);
    let wy = catmull_weights(f.y);
    let xm1 = base.x - 1;
    let x0 = base.x;
    let x1 = base.x + 1;
    let x2 = base.x + 2;

    let row_m1 = load_y(vec2i(xm1, base.y - 1), max_y) * wx.x
               + load_y(vec2i(x0,  base.y - 1), max_y) * wx.y
               + load_y(vec2i(x1,  base.y - 1), max_y) * wx.z
               + load_y(vec2i(x2,  base.y - 1), max_y) * wx.w;
    let row_0  = load_y(vec2i(xm1, base.y), max_y) * wx.x
               + y00 * wx.y
               + y10 * wx.z
               + load_y(vec2i(x2,  base.y), max_y) * wx.w;
    let row_1  = load_y(vec2i(xm1, base.y + 1), max_y) * wx.x
               + y01 * wx.y
               + y11 * wx.z
               + load_y(vec2i(x2,  base.y + 1), max_y) * wx.w;
    let row_p2 = load_y(vec2i(xm1, base.y + 2), max_y) * wx.x
               + load_y(vec2i(x0,  base.y + 2), max_y) * wx.y
               + load_y(vec2i(x1,  base.y + 2), max_y) * wx.z
               + load_y(vec2i(x2,  base.y + 2), max_y) * wx.w;
    let raw_bicubic = row_m1 * wy.x + row_0 * wy.y + row_1 * wy.z + row_p2 * wy.w;
    let min2 = min(min(y00, y10), min(y01, y11));
    let max2 = max(max(y00, y10), max(y01, y11));
    let bicubic = clamp(raw_bicubic, min2 - 0.02, max2 + 0.02);

    let center = vec2i(round(p));
    let c = load_y(center, max_y);
    let n = load_y(center + vec2i(0, -1), max_y);
    let s = load_y(center + vec2i(0, 1), max_y);
    let w = load_y(center + vec2i(-1, 0), max_y);
    let e = load_y(center + vec2i(1, 0), max_y);
    let sharp = select(0.12, 0.30, step_px < 0.95);
    let min5 = min(c, min(min(n, s), min(w, e)));
    let max5 = max(c, max(max(n, s), max(w, e)));
    let cas = clamp(c + (4.0 * c - n - s - w - e) * (0.25 * sharp), min5, max5);
    let sharpened = clamp(bicubic + (cas - c), min(min2, min5), max(max2, max5));

    let down_blend = clamp((step_px - 1.05) / 0.20, 0.0, 1.0);
    return mix(sharpened, bil, down_blend);
}

// 4:2:0 H.264/MPEG-2 chroma siting: x = left (-0.25 chroma texels), y = center (-0.5).
// Clamp to visible chroma dims so aligned storage padding (e.g. 1088) never bleeds in.
fn sample_chroma(uv: vec2f) -> vec2f {
    let vis_uv = VISIBLE_SIZE * 0.5;
    let max_i = max(vec2i(vis_uv) - vec2i(1), vec2i(0));
    let p = vec2f(uv.x * vis_uv.x - 0.25, uv.y * vis_uv.y - 0.5);
    let base = vec2i(floor(p));
    let f = p - vec2f(base);
    let i00 = clamp(base, vec2i(0), max_i);
    let i10 = clamp(base + vec2i(1, 0), vec2i(0), max_i);
    let i01 = clamp(base + vec2i(0, 1), vec2i(0), max_i);
    let i11 = clamp(base + vec2i(1, 1), vec2i(0), max_i);
    let s00 = textureLoad(tex_uv, i00, 0).rg;
    let s10 = textureLoad(tex_uv, i10, 0).rg;
    let s01 = textureLoad(tex_uv, i01, 0).rg;
    let s11 = textureLoad(tex_uv, i11, 0).rg;
    return mix(mix(s00, s10, f.x), mix(s01, s11, f.x), f.y);
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4f {
    let mapped_uv = uv_crop.xy + in.uv * uv_crop.zw;
    // Compute derivatives in uniform control flow before branching in sample_luma.
    let src_p = mapped_uv * VISIBLE_SIZE;
    let step_xy = vec2f(fwidth(src_p.x), fwidth(src_p.y));
    let step_px = max(step_xy.x, step_xy.y);
    let y = sample_luma(mapped_uv, step_xy, step_px);
    let uv = sample_chroma(mapped_uv);
    return vec4f(yuv_to_rgb(y, uv.x, uv.y), 1.0);
}
"#;

const DOCK_SHADER: &str = r#"
struct DockUniform {
    size: vec2f,
    hovered_idx: f32,
    pressed_idx: f32,
    screen_off: f32,
    always_on_top: f32,
    transfer_prog: f32,
    bar_kind: f32,
    apps_open: f32,
    settings_open: f32,
    pad0: f32,
    pad1: f32,
};

struct DockVsOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> DockVsOut {
    var p = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let xy = p[vi];
    var out: DockVsOut;
    out.pos = vec4f(xy, 0.0, 1.0);
    out.uv = vec2f((xy.x + 1.0) * 0.5, 1.0 - (xy.y + 1.0) * 0.5);
    return out;
}

@group(0) @binding(0) var<uniform> u: DockUniform;

fn sd_round_box(p: vec2f, b: vec2f, r: f32) -> f32 {
    let q = abs(p) - b + vec2f(r);
    return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn sd_segment(p: vec2f, a: vec2f, b: vec2f) -> f32 {
    let pa = p - a;
    let ba = b - a;
    let h = clamp(dot(pa, ba) / max(dot(ba, ba), 1e-6), 0.0, 1.0);
    return length(pa - ba * h);
}

fn sd_circle(p: vec2f, r: f32) -> f32 {
    return length(p) - r;
}

fn icon_sd(idx: i32, p: vec2f, r: f32) -> f32 {
    if (idx == 0) {
        // Back: '<' chevron
        let d1 = sd_segment(p, vec2f(0.28 * r, -0.58 * r), vec2f(-0.34 * r, 0.0));
        let d2 = sd_segment(p, vec2f(-0.34 * r, 0.0), vec2f(0.28 * r, 0.58 * r));
        return min(d1, d2) - 0.11 * r;
    } else if (idx == 1) {
        // Recents: rounded square outline
        return abs(sd_round_box(p, vec2f(0.50 * r), 0.15 * r)) - 0.10 * r;
    } else if (idx == 2) {
        // Home: ring
        return abs(sd_circle(p, 0.56 * r)) - 0.11 * r;
    } else if (idx == 3) {
        // ScreenOff: crescent moon
        let d_outer = sd_circle(p, 0.58 * r);
        let d_cut = sd_circle(p - vec2f(0.28 * r, -0.22 * r), 0.46 * r);
        return max(d_outer, -d_cut);
    } else if (idx == 4) {
        // Rotate: circular arc + arrow tip
        let ring = abs(sd_circle(p, 0.52 * r)) - 0.10 * r;
        let cut = sd_segment(p, vec2f(0.0, 0.0), vec2f(0.8 * r, -0.45 * r)) - 0.24 * r;
        let arc = max(ring, -cut);
        let tip1 = sd_segment(p, vec2f(0.46 * r, -0.14 * r), vec2f(0.22 * r, -0.48 * r)) - 0.09 * r;
        let tip2 = sd_segment(p, vec2f(0.46 * r, -0.14 * r), vec2f(0.68 * r, -0.34 * r)) - 0.09 * r;
        return min(arc, min(tip1, tip2));
    } else if (idx == 5) {
        // AlwaysOnTop: pushpin / upward pin glyph
        let stem = sd_segment(p, vec2f(0.0, 0.58 * r), vec2f(0.0, -0.48 * r)) - 0.10 * r;
        let cap1 = sd_segment(p, vec2f(-0.38 * r, -0.10 * r), vec2f(0.0, -0.50 * r)) - 0.10 * r;
        let cap2 = sd_segment(p, vec2f(0.38 * r, -0.10 * r), vec2f(0.0, -0.50 * r)) - 0.10 * r;
        let base = sd_segment(p, vec2f(-0.36 * r, -0.58 * r), vec2f(0.36 * r, -0.58 * r)) - 0.09 * r;
        return min(min(stem, base), min(cap1, cap2));
    } else if (idx == 6) {
        // AppPanel: 2x2 rounded app grid
        let q = abs(p) - vec2f(0.32 * r, 0.32 * r);
        return sd_round_box(q, vec2f(0.19 * r, 0.19 * r), 0.06 * r);
    } else {
        // Settings: crisp 8-tooth gear
        let ang = atan2(p.y, p.x);
        let step = 0.78539816;
        let u_ang = ang + 3.14159265 + step * 0.5;
        let sector = u_ang - floor(u_ang / step) * step;
        let a = abs(sector - step * 0.5);
        let dist = length(p);
        let tp = vec2f(dist * cos(a), dist * sin(a));
        let tooth = sd_round_box(tp - vec2f(0.47 * r, 0.0), vec2f(0.17 * r, 0.11 * r), 0.04 * r);
        let body = sd_circle(p, 0.45 * r);
        let hole = sd_circle(p, 0.21 * r);
        return max(min(body, tooth), -hole);
    }
}

fn stream_icon_sd(idx: i32, p: vec2f, r: f32, audio_mode: i32) -> f32 {
    let st = max(0.11 * r, 0.85);
    if (idx == 0) {
        // Fullscreen: 4 corner L-brackets
        let q = abs(p);
        let h_seg = sd_segment(q, vec2f(0.24 * r, 0.56 * r), vec2f(0.56 * r, 0.56 * r)) - st;
        let v_seg = sd_segment(q, vec2f(0.56 * r, 0.24 * r), vec2f(0.56 * r, 0.56 * r)) - st;
        return min(h_seg, v_seg);
    } else if (idx == 1) {
        // Relative mouse capture: crosshair reticle
        let ring = abs(sd_circle(p, 0.44 * r)) - st * 0.9;
        let t_n = sd_segment(p, vec2f(0.0, -0.68 * r), vec2f(0.0, -0.26 * r)) - st * 0.85;
        let t_s = sd_segment(p, vec2f(0.0, 0.26 * r), vec2f(0.0, 0.68 * r)) - st * 0.85;
        let t_w = sd_segment(p, vec2f(-0.68 * r, 0.0), vec2f(-0.26 * r, 0.0)) - st * 0.85;
        let t_e = sd_segment(p, vec2f(0.26 * r, 0.0), vec2f(0.68 * r, 0.0)) - st * 0.85;
        return min(ring, min(min(t_n, t_s), min(t_w, t_e)));
    } else if (idx == 2) {
        // Cycle display: monitor outline + stand
        let frame = abs(sd_round_box(p - vec2f(0.0, -0.08 * r), vec2f(0.58 * r, 0.40 * r), 0.10 * r)) - st * 0.85;
        let neck = sd_segment(p, vec2f(0.0, 0.34 * r), vec2f(0.0, 0.56 * r)) - st * 0.85;
        let foot = sd_segment(p, vec2f(-0.28 * r, 0.58 * r), vec2f(0.28 * r, 0.58 * r)) - st * 0.85;
        return min(frame, min(neck, foot));
    } else if (idx == 3) {
        // Fit resolution & scale: diagonal double-headed arrow
        let shaft = sd_segment(p, vec2f(-0.48 * r, -0.48 * r), vec2f(0.48 * r, 0.48 * r)) - st * 0.9;
        let tl1 = sd_segment(p, vec2f(-0.52 * r, -0.52 * r), vec2f(-0.14 * r, -0.52 * r)) - st * 0.9;
        let tl2 = sd_segment(p, vec2f(-0.52 * r, -0.52 * r), vec2f(-0.52 * r, -0.14 * r)) - st * 0.9;
        let br1 = sd_segment(p, vec2f(0.52 * r, 0.52 * r), vec2f(0.14 * r, 0.52 * r)) - st * 0.9;
        let br2 = sd_segment(p, vec2f(0.52 * r, 0.52 * r), vec2f(0.52 * r, 0.14 * r)) - st * 0.9;
        return min(shaft, min(min(tl1, tl2), min(br1, br2)));
    } else if (idx == 4) {
        // Audio mode: speaker cone + waves (or mute slash when HostOnly == 1)
        let box_s = sd_round_box(p - vec2f(-0.44 * r, 0.0), vec2f(0.16 * r, 0.22 * r), 0.04 * r);
        let cone_t = sd_segment(p, vec2f(-0.30 * r, -0.18 * r), vec2f(0.04 * r, -0.46 * r)) - st * 0.85;
        let cone_b = sd_segment(p, vec2f(-0.30 * r, 0.18 * r), vec2f(0.04 * r, 0.46 * r)) - st * 0.85;
        let cone_r = sd_segment(p, vec2f(0.04 * r, -0.46 * r), vec2f(0.04 * r, 0.46 * r)) - st * 0.85;
        var d = min(box_s, min(cone_t, min(cone_b, cone_r)));
        if (audio_mode == 1) {
            // HostOnly (local muted): diagonal slash
            let slash = sd_segment(p, vec2f(-0.56 * r, -0.56 * r), vec2f(0.58 * r, 0.58 * r)) - st * 0.95;
            d = min(d, slash);
        } else {
            let w1 = max(abs(sd_circle(p - vec2f(0.06 * r, 0.0), 0.30 * r)) - st * 0.8, -(p.x - 0.16 * r));
            d = min(d, w1);
            if (audio_mode == 2) {
                let w2 = max(abs(sd_circle(p - vec2f(0.06 * r, 0.0), 0.54 * r)) - st * 0.8, -(p.x - 0.24 * r));
                d = min(d, w2);
            }
        }
        return d;
    } else if (idx == 5) {
        // AlwaysOnTop: pushpin
        return icon_sd(5, p, r);
    } else {
        // Disconnect: crisp 'X'
        let d1 = sd_segment(p, vec2f(-0.44 * r, -0.44 * r), vec2f(0.44 * r, 0.44 * r)) - st;
        let d2 = sd_segment(p, vec2f(0.44 * r, -0.44 * r), vec2f(-0.44 * r, 0.44 * r)) - st;
        return min(d1, d2);
    }
}

@fragment
fn fs(in: DockVsOut) -> @location(0) vec4f {
    let px = in.uv * u.size;

    // Desktop StreamBar collapsed slim floating tab with subtle chevron (bar_kind == 2.0)
    if (u.bar_kind > 1.5 && u.bar_kind < 2.5) {
        let center = vec2f(u.size.x * 0.5, u.size.y * 0.42);
        let half = vec2f(u.size.x * 0.40, max(u.size.y * 0.34, 4.5));
        let d = sd_round_box(px - center, half, half.y);
        let fill_m = 1.0 - smoothstep(-0.7, 0.7, d);
        let border_m = 1.0 - smoothstep(0.0, 1.25, abs(d));
        let cp = px - center;
        let ch_w = min(u.size.x * 0.08, 6.0);
        let ch_h = max(half.y * 0.34, 2.0);
        let ch_st = max(half.y * 0.16, 0.9);
        let c1 = sd_segment(cp, vec2f(-ch_w, -ch_h * 0.45), vec2f(0.0, ch_h * 0.65)) - ch_st;
        let c2 = sd_segment(cp, vec2f(0.0, ch_h * 0.65), vec2f(ch_w, -ch_h * 0.45)) - ch_st;
        let chev_m = 1.0 - smoothstep(-0.65, 0.65, min(c1, c2));
        var col = vec3f(0.06, 0.09, 0.14);
        var alpha = fill_m * 0.62;
        col = mix(col, vec3f(0.32, 0.42, 0.58), border_m * 0.75);
        alpha = max(alpha, border_m * 0.55);
        col = mix(col, vec3f(0.86, 0.92, 1.0), chev_m * 0.92);
        alpha = max(alpha, chev_m * 0.90);
        if (alpha <= 0.004) {
            return vec4f(0.0, 0.0, 0.0, 0.0);
        }
        return vec4f(col, clamp(alpha, 0.0, 1.0));
    }

    // Desktop StreamBar expanded 7-button translucent capsule (bar_kind == 3.0)
    if (u.bar_kind >= 2.5) {
        let center = u.size * 0.5;
        let half = u.size * 0.5 - vec2f(1.0, 1.0);
        let radius = min(half.y, 12.0 * (u.size.y / 36.0));
        let d_cap = sd_round_box(px - center, half, radius);
        let cap_mask = 1.0 - smoothstep(-0.75, 0.75, d_cap);
        if (cap_mask <= 0.004) {
            return vec4f(0.0, 0.0, 0.0, 0.0);
        }
        var col = vec3f(0.062, 0.082, 0.122);
        var out_alpha = 0.88 * cap_mask;
        let border_mask = 1.0 - smoothstep(0.0, 1.25, abs(d_cap));
        col = mix(col, vec3f(0.22, 0.28, 0.39), border_mask * 0.85);

        let pad_x = (8.0 / 36.0) * u.size.y;
        let inner_w = max(u.size.x - pad_x * 2.0, 1.0);
        let slot_w = inner_w / 7.0;
        let rel_x = px.x - pad_x;
        if (rel_x >= 0.0 && rel_x < inner_w) {
            let idx = clamp(i32(floor(rel_x / slot_w)), 0, 6);
            let b_center = vec2f(pad_x + (f32(idx) + 0.5) * slot_w, u.size.y * 0.5);
            let local = px - b_center;
            let pill_half = vec2f(max(slot_w * 0.40, 10.0), max(u.size.y * 0.36, 9.0));
            let pill_d = sd_round_box(local, pill_half, pill_half.y * 0.48);

            let is_hovered = i32(round(u.hovered_idx)) == idx;
            let is_pressed = i32(round(u.pressed_idx)) == idx;
            let audio_mode = i32(round(u.transfer_prog));
            let is_active =
                (idx == 0 && u.screen_off > 0.5) ||
                (idx == 4 && audio_mode == 2) ||
                (idx == 5 && u.always_on_top > 0.5);

            if (is_pressed || is_hovered || is_active) {
                let m = 1.0 - smoothstep(-0.85, 0.85, pill_d);
                var pill_bg = vec3f(0.14, 0.20, 0.31);
                if (idx == 6) {
                    pill_bg = select(vec3f(0.80, 0.20, 0.26), vec3f(0.62, 0.14, 0.20), is_pressed);
                } else if (is_pressed) {
                    pill_bg = vec3f(0.14, 0.36, 0.56);
                } else if (is_active) {
                    pill_bg = select(vec3f(0.08, 0.27, 0.34), vec3f(0.24, 0.22, 0.09), idx == 4);
                }
                col = mix(col, pill_bg, m);
                out_alpha = max(out_alpha, m * 0.96 * cap_mask);
            }

            let icon_r = max(u.size.y * 0.24, 6.0);
            let d_icon = stream_icon_sd(idx, local, icon_r, audio_mode);
            let icon_a = 1.0 - smoothstep(-0.7, 0.7, d_icon);
            var fg = vec3f(0.82, 0.87, 0.95);
            if (idx == 6 && (is_hovered || is_pressed)) {
                fg = vec3f(1.0, 1.0, 1.0);
            } else if (idx == 0 && u.screen_off > 0.5) {
                fg = vec3f(0.20, 0.83, 0.60);
            } else if (idx == 4 && audio_mode == 1) {
                fg = vec3f(0.54, 0.60, 0.70);
            } else if (idx == 4 && audio_mode == 2) {
                fg = vec3f(0.98, 0.78, 0.26);
            } else if (idx == 5 && u.always_on_top > 0.5) {
                fg = vec3f(0.22, 0.78, 0.98);
            } else if (is_hovered || is_pressed) {
                fg = vec3f(1.0, 1.0, 1.0);
            }
            col = mix(col, fg, icon_a);
            out_alpha = max(out_alpha, icon_a * cap_mask);
        }
        return vec4f(col, out_alpha);
    }

    var bg = vec3f(0.055, 0.082, 0.145);

    if (u.bar_kind > 0.5) {
        if (px.y >= u.size.y - 1.5) {
            return vec4f(0.14, 0.20, 0.31, 1.0);
        }
        let eff_h = max(u.size.y, 1.0);
        let pill_center = vec2f(u.size.x * 0.5, eff_h * 0.5);
        let pill_half = vec2f(clamp(u.size.x * 0.068, 18.0, 28.0), max(eff_h * 0.085, 2.2));
        let d_pill = sd_round_box(px - pill_center, pill_half, pill_half.y);
        let pill_alpha = 1.0 - smoothstep(-0.75, 0.75, d_pill);
        let drag_hover = i32(round(u.hovered_idx)) == 10;
        let pill_col = select(vec3f(0.55, 0.63, 0.76), vec3f(0.92, 0.96, 1.0), drag_hover);
        bg = mix(bg, pill_col, pill_alpha);

        let btn_w = min(eff_h * 1.35, u.size.x * 0.30);
        if (u.size.x > btn_w * 2.0 + 16.0) {
            let split_center = vec2f(btn_w * 0.5, eff_h * 0.5);
            let sl = px - split_center;
            let split_half = vec2f(max(btn_w * 0.36, 10.0), max(eff_h * 0.34, 8.0));
            let d_sbox = sd_round_box(sl, split_half, split_half.y * 0.45);
            let split_hover = i32(round(u.hovered_idx)) == 12;
            let split_press = i32(round(u.pressed_idx)) == 12;
            if (split_press || split_hover) {
                let m = 1.0 - smoothstep(-1.0, 1.0, d_sbox);
                let s_bg = select(vec3f(0.11, 0.28, 0.44), vec3f(0.16, 0.42, 0.68), split_press);
                bg = mix(bg, s_bg, m);
            }
            let r = max(eff_h * 0.21, 4.6);
            let stroke = max(r * 0.16, 0.9);
            let b_left = sd_segment(sl, vec2f(-r, -0.55 * r), vec2f(-r, r)) - stroke;
            let b_bot = sd_segment(sl, vec2f(-r, r), vec2f(0.55 * r, r)) - stroke;
            let b_top = sd_segment(sl, vec2f(-r, -0.55 * r), vec2f(0.05 * r, -0.55 * r)) - stroke;
            let b_right = sd_segment(sl, vec2f(0.55 * r, 0.15 * r), vec2f(0.55 * r, r)) - stroke;
            let arr_shaft = sd_segment(sl, vec2f(-0.15 * r, 0.15 * r), vec2f(0.85 * r, -0.85 * r)) - stroke;
            let arr_h1 = sd_segment(sl, vec2f(0.30 * r, -0.85 * r), vec2f(0.85 * r, -0.85 * r)) - stroke;
            let arr_h2 = sd_segment(sl, vec2f(0.85 * r, -0.30 * r), vec2f(0.85 * r, -0.85 * r)) - stroke;
            let d_split = min(
                min(min(b_left, b_bot), min(b_top, b_right)),
                min(arr_shaft, min(arr_h1, arr_h2)),
            );
            let split_alpha = 1.0 - smoothstep(-0.7, 0.7, d_split);
            let split_fg = select(vec3f(0.68, 0.78, 0.92), vec3f(0.45, 0.88, 1.0), split_hover || split_press);
            bg = mix(bg, split_fg, split_alpha);
        }

        let close_w = btn_w;
        if (u.size.x > close_w + 16.0) {
            let close_center = vec2f(u.size.x - close_w * 0.5, eff_h * 0.5);
            let close_local = px - close_center;
            let close_half = vec2f(max(close_w * 0.36, 10.0), max(eff_h * 0.34, 8.0));
            let d_box = sd_round_box(close_local, close_half, close_half.y * 0.45);
            let close_hover = i32(round(u.hovered_idx)) == 11;
            let close_press = i32(round(u.pressed_idx)) == 11;
            if (close_press || close_hover) {
                let m = 1.0 - smoothstep(-1.0, 1.0, d_box);
                let c_bg = select(vec3f(0.82, 0.20, 0.26), vec3f(0.64, 0.14, 0.20), close_press);
                bg = mix(bg, c_bg, m);
            }
            let xr = max(eff_h * 0.19, 4.2);
            let stroke = max(xr * 0.18, 0.9);
            let d1 = sd_segment(close_local, vec2f(-xr, -xr), vec2f(xr, xr)) - stroke;
            let d2 = sd_segment(close_local, vec2f(xr, -xr), vec2f(-xr, xr)) - stroke;
            let x_alpha = 1.0 - smoothstep(-0.7, 0.7, min(d1, d2));
            let x_fg = select(vec3f(0.70, 0.76, 0.86), vec3f(1.0, 1.0, 1.0), close_hover || close_press);
            bg = mix(bg, x_fg, x_alpha);
        }
        return vec4f(bg, 1.0);
    }

    // 顶部细分隔线或文件拖拽传输进度条
    if (px.y <= 2.5) {
        if (u.transfer_prog >= 0.0 && px.x <= u.size.x * u.transfer_prog) {
            return vec4f(0.22, 0.74, 0.97, 1.0);
        }
        return vec4f(0.14, 0.20, 0.31, 1.0);
    }

    let eff_h = max(u.size.y, 1.0);
    let bar_w = min(u.size.x, eff_h * 11.2);
    let left = (u.size.x - bar_w) * 0.5;
    let slot_w = bar_w / 8.0;
    let rel_x = px.x - left;

    if (rel_x >= 0.0 && rel_x < bar_w) {
        let idx = clamp(i32(floor(rel_x / slot_w)), 0, 7);
        let center = vec2f(left + (f32(idx) + 0.5) * slot_w, eff_h * 0.52);
        let local = px - center;
        let pill_half = vec2f(max(slot_w * 0.40, 8.0), max(eff_h * 0.34, 9.0));
        let pill_d = sd_round_box(local, pill_half, pill_half.y * 0.55);

        let is_hovered = i32(round(u.hovered_idx)) == idx;
        let is_pressed = i32(round(u.pressed_idx)) == idx;
        let is_active =
            (idx == 3 && u.screen_off > 0.5) ||
            (idx == 5 && u.always_on_top > 0.5) ||
            (idx == 6 && u.apps_open > 0.5) ||
            (idx == 7 && u.settings_open > 0.5);

        if (is_pressed) {
            let m = 1.0 - smoothstep(-1.0, 1.0, pill_d);
            bg = mix(bg, vec3f(0.16, 0.38, 0.62), m);
        } else if (is_active) {
            let m = 1.0 - smoothstep(-1.0, 1.0, pill_d);
            let act_pill = select(vec3f(0.08, 0.26, 0.42), vec3f(0.22, 0.24, 0.08), idx == 3);
            bg = mix(bg, act_pill, m);
        } else if (is_hovered) {
            let m = 1.0 - smoothstep(-1.0, 1.0, pill_d);
            bg = mix(bg, vec3f(0.13, 0.19, 0.31), m);
        }

        let icon_r = min(max(eff_h * 0.21, 5.5), slot_w * 0.30);
        let d_icon = icon_sd(idx, local, icon_r);
        let icon_alpha = 1.0 - smoothstep(-0.7, 0.7, d_icon);
        var fg = vec3f(0.84, 0.89, 0.96);
        if (idx == 3 && u.screen_off > 0.5) {
            fg = vec3f(0.98, 0.80, 0.24);
        } else if (
            (idx == 5 && u.always_on_top > 0.5) ||
            (idx == 6 && u.apps_open > 0.5) ||
            (idx == 7 && u.settings_open > 0.5)
        ) {
            fg = vec3f(0.22, 0.78, 0.98);
        } else if (is_hovered || is_pressed) {
            fg = vec3f(1.0, 1.0, 1.0);
        }
        bg = mix(bg, fg, icon_alpha);
    }

    return vec4f(bg, 1.0);
}
"#;

/// BT.709 limited NV12 → BGRA, nearest chroma. Same matrix as the shader.
/// A CPU display adapter cannot run the WGSL path at interactive rates.
#[cfg(any(windows, test))]
fn nv12_limited_to_bgra(nv12: &[u8], width: usize, height: usize, out: &mut [u8]) {
    let y_len = width * height;
    debug_assert_eq!(nv12.len(), y_len * 3 / 2);
    debug_assert_eq!(out.len(), y_len * 4);
    let (y_plane, uv_plane) = nv12.split_at(y_len);
    for row in 0..height {
        let y_row = &y_plane[row * width..(row + 1) * width];
        let uv_row = &uv_plane[(row / 2) * width..(row / 2 + 1) * width];
        let dst = &mut out[row * width * 4..(row + 1) * width * 4];
        for x in 0..width {
            let y = i32::from(y_row[x]);
            let u = i32::from(uv_row[x & !1]);
            let v = i32::from(uv_row[(x & !1) + 1]);
            let c = (y - 16).max(0) * 298;
            let d = u - 128;
            let e = v - 128;
            let r = (c + 459 * e + 128) >> 8;
            let g = (c - 55 * d - 136 * e + 128) >> 8;
            let b = (c + 541 * d + 128) >> 8;
            let px = x * 4;
            dst[px] = b.clamp(0, 255) as u8;
            dst[px + 1] = g.clamp(0, 255) as u8;
            dst[px + 2] = r.clamp(0, 255) as u8;
            dst[px + 3] = 255;
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DockUniform {
    size: [f32; 2],
    hovered_idx: f32,
    pressed_idx: f32,
    screen_off: f32,
    always_on_top: f32,
    transfer_prog: f32,
    bar_kind: f32,
    apps_open: f32,
    settings_open: f32,
    pad0: f32,
    pad1: f32,
}

impl DockUniform {
    fn from_state(state: PhoneDockState, width: u32, height: u32) -> Self {
        Self {
            size: [width as f32, height as f32],
            hovered_idx: state.hovered.map_or(-1.0, |b| (b as u8) as f32),
            pressed_idx: state.pressed.map_or(-1.0, |b| (b as u8) as f32),
            screen_off: if state.screen_off { 1.0 } else { 0.0 },
            always_on_top: if state.always_on_top { 1.0 } else { 0.0 },
            transfer_prog: state
                .transfer_permille
                .map_or(-1.0, |pm| f32::from(pm.min(1000)) / 1000.0),
            bar_kind: 0.0,
            apps_open: if state.apps_open { 1.0 } else { 0.0 },
            settings_open: if state.settings_open { 1.0 } else { 0.0 },
            pad0: 0.0,
            pad1: 0.0,
        }
    }

    fn from_top_bar(state: PhoneDockState, width: u32, height: u32) -> Self {
        let top_hit_idx = |hit: Option<TopBarHit>| match hit {
            Some(TopBarHit::Drag) => 10.0,
            Some(TopBarHit::Close) => 11.0,
            Some(TopBarHit::SplitApp) => 12.0,
            None => -1.0,
        };
        let pressed_idx = match state.top_pressed {
            Some(TopBarHit::Close) => 11.0,
            Some(TopBarHit::SplitApp) => 12.0,
            _ => -1.0,
        };
        Self {
            size: [width as f32, height as f32],
            hovered_idx: top_hit_idx(state.top_hovered),
            pressed_idx,
            screen_off: 0.0,
            always_on_top: 0.0,
            transfer_prog: -1.0,
            bar_kind: 1.0,
            apps_open: 0.0,
            settings_open: 0.0,
            pad0: 0.0,
            pad1: 0.0,
        }
    }

    fn from_stream_bar(state: StreamBarState, width: f32, height: f32) -> Self {
        Self {
            size: [width, height],
            hovered_idx: state.hovered.map_or(-1.0, |b| (b as u8) as f32),
            pressed_idx: state.pressed.map_or(-1.0, |b| (b as u8) as f32),
            screen_off: if state.fullscreen { 1.0 } else { 0.0 },
            always_on_top: if state.always_on_top { 1.0 } else { 0.0 },
            transfer_prog: f32::from(state.audio_mode_idx),
            bar_kind: if state.expanded { 3.0 } else { 2.0 },
            apps_open: 0.0,
            settings_open: 0.0,
            pad0: 0.0,
            pad1: 0.0,
        }
    }

    fn as_bytes(&self) -> &[u8; 48] {
        // SAFETY: DockUniform 是 12 个 f32 的 #[repr(C)] 紧凑布局，共 48 字节、无未初始化填充。
        unsafe { &*(self as *const Self as *const [u8; 48]) }
    }
}

#[cfg(target_os = "linux")]
struct CachedDmabuf {
    _frame: media::DmabufFrame,
    _textures: [wgpu::Texture; 2],
    bind_group: wgpu::BindGroup,
}

pub struct WgpuPresenter {
    /// 持有窗口所有权（surface 生命周期绑定）；HUD 标题更新走 App 侧持有的 window
    _window: Arc<winit::window::Window>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup,
    bind_group_layout: wgpu::BindGroupLayout,
    uv_bind_group_layout: wgpu::BindGroupLayout,
    uv_uniform_buf: wgpu::Buffer,
    uv_bind_group: wgpu::BindGroup,
    fit_mode: VideoFitMode,
    sampler: wgpu::Sampler,
    tex_y: wgpu::Texture,
    tex_uv: wgpu::Texture,
    dock_pipeline: wgpu::RenderPipeline,
    dock_uniform_buf: wgpu::Buffer,
    dock_bind_group: wgpu::BindGroup,
    top_uniform_buf: wgpu::Buffer,
    top_bind_group: wgpu::BindGroup,
    stream_bar_uniform_buf: wgpu::Buffer,
    stream_bar_bind_group: wgpu::BindGroup,
    hud_overlay: overlay::HudOverlay,
    phone_panel_overlay: phone_panel::PhonePanelOverlay,
    phone_dock: PhoneDockState,
    phone_panel: Option<PhonePanelState>,
    stream_bar: StreamBarState,
    hud_hint: Option<HudHintState>,
    has_cpu_frame: bool,
    #[cfg(target_os = "linux")]
    last_dmabuf: Option<CachedDmabuf>,
    width: u32,
    height: u32,
    dmabuf: bool,
    /// WARP/Basic Render spends hundreds of milliseconds inside swapchain
    /// acquire for one 1080p shader. GDI is the path the desktop itself uses.
    software_blit: bool,
    #[cfg(windows)]
    software_hwnd: isize,
    #[cfg(windows)]
    software_bgra: Vec<u8>,
    #[cfg(target_os = "linux")]
    pending: std::collections::VecDeque<PendingImport>,
}

fn build_dock_resources(
    device: &wgpu::Device,
    surface_format: wgpu::TextureFormat,
) -> (
    wgpu::RenderPipeline,
    wgpu::Buffer,
    wgpu::BindGroup,
    wgpu::Buffer,
    wgpu::BindGroup,
    wgpu::Buffer,
    wgpu::BindGroup,
) {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("phone-dock"),
        source: wgpu::ShaderSource::Wgsl(DOCK_SHADER.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("phone-dock-bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: std::num::NonZeroU64::new(48),
            },
            count: None,
        }],
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("phone-dock-pl"),
        bind_group_layouts: &[&bgl],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("phone-dock-pipe"),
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
    let make_ubo = |label: &str| {
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: 48,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buf.as_entire_binding(),
            }],
        });
        (buf, bg)
    };
    let (uniform_buf, bind_group) = make_ubo("phone-dock-ubo");
    let (top_uniform_buf, top_bind_group) = make_ubo("phone-top-ubo");
    let (stream_bar_uniform_buf, stream_bar_bind_group) = make_ubo("stream-bar-ubo");
    (
        pipeline,
        uniform_buf,
        bind_group,
        top_uniform_buf,
        top_bind_group,
        stream_bar_uniform_buf,
        stream_bar_bind_group,
    )
}

fn build_nv12_resources(
    device: &wgpu::Device,
    surface_format: wgpu::TextureFormat,
    bgl: &wgpu::BindGroupLayout,
    uv_bgl: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    w: u32,
    h: u32,
) -> (
    wgpu::RenderPipeline,
    wgpu::Texture,
    wgpu::Texture,
    wgpu::BindGroup,
) {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("nv709"),
        source: wgpu::ShaderSource::Wgsl(
            format!("const VISIBLE_SIZE: vec2f = vec2f({w}.0, {h}.0);\n{SHADER}").into(),
        ),
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("nv709-pl"),
        bind_group_layouts: &[bgl, uv_bgl],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("nv709-pipe"),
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
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        multiview: None,
        cache: None,
    });
    let tex_desc = |format, tw, th| wgpu::TextureDescriptor {
        label: Some("nv12-plane"),
        size: wgpu::Extent3d {
            width: tw,
            height: th,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let tex_y = device.create_texture(&tex_desc(wgpu::TextureFormat::R8Unorm, w, h));
    // NV12 色度平面是半宽（4:2:0）：纹理必须建 w/2 × h/2；建成 w 宽会把上传限制在左半，
    // 右半 UV 恒 0 → 整片纯绿（v2 绿屏事故根因）
    let tex_uv = device.create_texture(&tex_desc(wgpu::TextureFormat::Rg8Unorm, w / 2, h / 2));
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("nv709-bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(
                    &tex_y.create_view(&Default::default()),
                ),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(
                    &tex_uv.create_view(&Default::default()),
                ),
            },
        ],
    });
    (pipeline, tex_y, tex_uv, bind_group)
}

fn choose_surface_format(formats: &[wgpu::TextureFormat]) -> Option<wgpu::TextureFormat> {
    formats
        .iter()
        .copied()
        // 着色器已经输出显示域 RGB；使用 sRGB surface 会再做一次线性→sRGB 编码，
        // 使深色画面明显变亮。优先线性格式；仅在平台没有线性格式时回退。
        .find(|format| !format.is_srgb())
        .or_else(|| formats.first().copied())
}

fn choose_present_mode(modes: &[wgpu::PresentMode]) -> wgpu::PresentMode {
    if modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else if modes.contains(&wgpu::PresentMode::FifoRelaxed) {
        wgpu::PresentMode::FifoRelaxed
    } else if modes.contains(&wgpu::PresentMode::Fifo) {
        wgpu::PresentMode::Fifo
    } else {
        modes.first().copied().unwrap_or(wgpu::PresentMode::Fifo)
    }
}

impl WgpuPresenter {
    pub fn new(window: Arc<winit::window::Window>, width: u16, height: u16) -> Result<Self> {
        Self::with_dmabuf(window, width, height, false)
    }

    /// Explicit EGL import mode; unsupported backends/layouts return errors.
    pub fn with_dmabuf(
        window: Arc<winit::window::Window>,
        width: u16,
        height: u16,
        dmabuf: bool,
    ) -> Result<Self> {
        anyhow::ensure!(
            !dmabuf || cfg!(target_os = "linux"),
            "DMA-BUF presentation requires Linux"
        );
        anyhow::ensure!(
            width >= 2 && height >= 2 && width % 2 == 0 && height % 2 == 0,
            "NV12 dimensions must be positive and even"
        );
        let (w, h) = (u32::from(width), u32::from(height));
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: if dmabuf {
                wgpu::Backends::GL
            } else {
                wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all())
            },
            ..Default::default()
        });
        let surface = instance
            .create_surface(window.clone())
            .context("创建 surface")?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .context("枚举 GPU 适配器")?;
        let info = adapter.get_info();
        eprintln!("[display] adapter: {info:?}; DMA-BUF={dmabuf}");
        anyhow::ensure!(
            !dmabuf || info.device_type != wgpu::DeviceType::Cpu,
            "DMA-BUF presentation requires a hardware GPU adapter"
        );
        #[cfg(windows)]
        let (software_blit, software_hwnd) = cpu_gdi_target(&window, info.device_type, dmabuf);
        #[cfg(not(windows))]
        let software_blit = false;
        if software_blit {
            eprintln!("[display] CPU adapter: GDI blit, skipping the software rasterizer");
        }
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("loopback"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                ..Default::default()
            },
            None,
        ))
        .context("创建逻辑设备")?;

        let caps = surface.get_capabilities(&adapter);
        let format = choose_surface_format(&caps.formats).context("surface 没有可用格式")?;
        let present_mode = choose_present_mode(&caps.present_modes);
        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &surface_config);

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("nv709-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    // 纹理声明为非可过滤（NV12 平面采样无需插值），sampler 声明须一致
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("nv709-samp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let uv_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("nv709-uv-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: std::num::NonZeroU64::new(16),
                },
                count: None,
            }],
        });
        let uv_uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("nv709-uv-ubo"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let init_uv: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
        let init_uv_bytes: [u8; 16] = unsafe { std::mem::transmute(init_uv) };
        queue.write_buffer(&uv_uniform_buf, 0, &init_uv_bytes);
        let uv_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("nv709-uv-bg"),
            layout: &uv_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uv_uniform_buf.as_entire_binding(),
            }],
        });
        let (pipeline, tex_y, tex_uv, bind_group) =
            build_nv12_resources(&device, surface_config.format, &bgl, &uv_bgl, &sampler, w, h);
        let (
            dock_pipeline,
            dock_uniform_buf,
            dock_bind_group,
            top_uniform_buf,
            top_bind_group,
            stream_bar_uniform_buf,
            stream_bar_bind_group,
        ) = build_dock_resources(&device, surface_config.format);
        let hud_overlay = overlay::HudOverlay::new(&device, surface_config.format);
        let phone_panel_overlay =
            phone_panel::PhonePanelOverlay::new(&device, surface_config.format);

        Ok(Self {
            _window: window,
            surface,
            surface_config,
            device,
            queue,
            pipeline,
            bind_group,
            bind_group_layout: bgl,
            uv_bind_group_layout: uv_bgl,
            uv_uniform_buf,
            uv_bind_group,
            fit_mode: VideoFitMode::Contain,
            sampler,
            tex_y,
            tex_uv,
            dock_pipeline,
            dock_uniform_buf,
            dock_bind_group,
            top_uniform_buf,
            top_bind_group,
            stream_bar_uniform_buf,
            stream_bar_bind_group,
            hud_overlay,
            phone_panel_overlay,
            phone_dock: PhoneDockState::default(),
            phone_panel: None,
            stream_bar: StreamBarState::default(),
            hud_hint: None,
            has_cpu_frame: false,
            #[cfg(target_os = "linux")]
            last_dmabuf: None,
            width: w,
            height: h,
            dmabuf,
            software_blit,
            #[cfg(windows)]
            software_hwnd,
            #[cfg(windows)]
            software_bgra: if software_blit {
                vec![0u8; (w as usize) * (h as usize) * 4]
            } else {
                Vec::new()
            },
            #[cfg(target_os = "linux")]
            pending: Default::default(),
        })
    }

    pub fn set_fit_mode(&mut self, mode: VideoFitMode) {
        self.fit_mode = mode;
    }

    pub fn fit_mode(&self) -> VideoFitMode {
        self.fit_mode
    }

    pub fn set_phone_dock(&mut self, dock: PhoneDockState) {
        self.phone_dock = dock;
    }

    pub fn phone_dock(&self) -> PhoneDockState {
        self.phone_dock
    }

    pub fn set_phone_panel(&mut self, panel: Option<PhonePanelState>) {
        self.phone_panel = panel;
    }

    pub fn phone_panel(&self) -> Option<&PhonePanelState> {
        self.phone_panel.as_ref()
    }

    pub fn set_stream_bar(&mut self, bar: StreamBarState) {
        self.stream_bar = bar;
    }

    pub fn stream_bar(&self) -> StreamBarState {
        self.stream_bar
    }

    pub fn set_hud_hint(&mut self, hint: Option<HudHintState>) {
        self.hud_hint = hint;
    }

    pub fn hud_hint(&self) -> Option<&HudHintState> {
        self.hud_hint.as_ref()
    }

    /// Keep the swapchain extent aligned with the window's physical pixel size.
    pub fn resize(&mut self, width: u32, height: u32) {
        if self.software_blit || width == 0 || height == 0 {
            return;
        }
        if self.surface_config.width == width && self.surface_config.height == height {
            return;
        }
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(&self.device, &self.surface_config);
    }

    /// Dynamically resize video plane textures and shader crop after remote display
    /// or resolution switches without recreating the viewer window.
    pub fn reconfigure_video(&mut self, width: u16, height: u16) -> Result<()> {
        anyhow::ensure!(
            width >= 2 && height >= 2 && width % 2 == 0 && height % 2 == 0,
            "NV12 dimensions must be positive and even"
        );
        let (w, h) = (u32::from(width), u32::from(height));
        if (w, h) == (self.width, self.height) {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            self.last_dmabuf = None;
            if !self.pending.is_empty() {
                self.device.poll(wgpu::Maintain::Wait);
                self.pending.clear();
            }
        }
        self.has_cpu_frame = false;
        if !self.software_blit {
            let (pipeline, tex_y, tex_uv, bind_group) = build_nv12_resources(
                &self.device,
                self.surface_config.format,
                &self.bind_group_layout,
                &self.uv_bind_group_layout,
                &self.sampler,
                w,
                h,
            );
            self.pipeline = pipeline;
            self.tex_y = tex_y;
            self.tex_uv = tex_uv;
            self.bind_group = bind_group;
        }
        #[cfg(windows)]
        if self.software_blit {
            self.software_bgra
                .resize((w as usize) * (h as usize) * 4, 0);
        }
        self.width = w;
        self.height = h;
        Ok(())
    }

    /// 仅重绘缓存的最近一帧与手机底部控制栏（用于静态画面下的悬停高亮或窗口调整）。
    pub fn redraw_cached(&mut self) -> Result<bool> {
        if self.software_blit {
            #[cfg(windows)]
            if self.has_cpu_frame {
                let dock_h = self.phone_dock.effective_height(self._window.inner_size().height);
                gdi_stretch(
                    self.software_hwnd,
                    self.width,
                    self.height,
                    dock_h,
                    &self.software_bgra,
                )?;
                return Ok(true);
            }
            return Ok(false);
        }
        #[cfg(target_os = "linux")]
        if self.dmabuf {
            let Some(cached) = self.last_dmabuf.take() else {
                return Ok(false);
            };
            let Some(target) = self.acquire_surface_opt()? else {
                self.last_dmabuf = Some(cached);
                return Ok(false);
            };
            let res = self.render(target, Some(&cached.bind_group));
            self.last_dmabuf = Some(cached);
            res?;
            return Ok(true);
        }
        if !self.has_cpu_frame {
            return Ok(false);
        }
        let Some(target) = self.acquire_surface_opt()? else {
            return Ok(false);
        };
        self.render(target, None)?;
        Ok(true)
    }

    /// Commit one black frame so a Wayland compositor maps the window before video arrives.
    pub fn present_clear(&mut self) -> Result<()> {
        if self.software_blit {
            #[cfg(windows)]
            return gdi_fill_black(self.software_hwnd);
            #[cfg(not(windows))]
            unreachable!("software blit is only selected on Windows");
        }
        let Some(frame) = self.acquire_surface_opt()? else {
            return Ok(());
        };
        let surf_w = frame.texture.width();
        let surf_h = frame.texture.height();
        let top_h = self.phone_dock.effective_top_height(surf_h);
        let dock_h = self.phone_dock.effective_height(surf_h);
        if top_h > 0 && surf_w > 0 {
            let ubo = DockUniform::from_top_bar(self.phone_dock, surf_w, top_h);
            self.queue.write_buffer(&self.top_uniform_buf, 0, ubo.as_bytes());
        }
        if dock_h > 0 && surf_w > 0 {
            let ubo = DockUniform::from_state(self.phone_dock, surf_w, dock_h);
            self.queue.write_buffer(&self.dock_uniform_buf, 0, ubo.as_bytes());
        }
        let stream_bar_rect = self.stream_bar.render_rect((surf_w, surf_h));
        if let Some((_, _, rw, rh)) = stream_bar_rect {
            let ubo = DockUniform::from_stream_bar(self.stream_bar, rw, rh);
            self.queue
                .write_buffer(&self.stream_bar_uniform_buf, 0, ubo.as_bytes());
        }
        let panel_rect = self.phone_panel_overlay.prepare(
            &self.device,
            &self.queue,
            self.phone_panel.as_ref(),
            surf_w,
            surf_h,
        );
        let hud_rect = self.hud_overlay.prepare(
            &self.device,
            &self.queue,
            self.hud_hint.as_ref(),
            surf_w,
            surf_h,
        );
        let view = frame.texture.create_view(&Default::default());
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("clear"),
            });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if top_h > 0 && surf_w > 0 {
                if let Some((vx, vy, vw, vh)) =
                    clamp_viewport_to_target(0.0, 0.0, surf_w as f32, top_h as f32, surf_w, surf_h)
                {
                    pass.set_pipeline(&self.dock_pipeline);
                    pass.set_bind_group(0, &self.top_bind_group, &[]);
                    pass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                    pass.draw(0..3, 0..1);
                }
            }
            if dock_h > 0 && surf_w > 0 {
                if let Some((vx, vy, vw, vh)) = clamp_viewport_to_target(
                    0.0,
                    (surf_h.saturating_sub(dock_h)) as f32,
                    surf_w as f32,
                    dock_h as f32,
                    surf_w,
                    surf_h,
                ) {
                    pass.set_pipeline(&self.dock_pipeline);
                    pass.set_bind_group(0, &self.dock_bind_group, &[]);
                    pass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                    pass.draw(0..3, 0..1);
                }
            }
            if let Some((rx, ry, rw, rh)) = stream_bar_rect
                .and_then(|(x, y, w, h)| clamp_viewport_to_target(x, y, w, h, surf_w, surf_h))
            {
                pass.set_pipeline(&self.dock_pipeline);
                pass.set_bind_group(0, &self.stream_bar_bind_group, &[]);
                pass.set_viewport(rx, ry, rw, rh, 0.0, 1.0);
                pass.draw(0..3, 0..1);
            }
            if let Some(rect) = panel_rect {
                self.phone_panel_overlay.draw(&mut pass, rect);
            }
            if let Some(rect) = hud_rect {
                self.hud_overlay.draw(&mut pass, rect);
            }
        }
        self.queue.submit(Some(enc.finish()));
        self._window.pre_present_notify();
        frame.present();
        Ok(())
    }

    /// Acquire a target before selecting or uploading a decoded frame. Decode
    /// continues through any swapchain wait; only the latest frame is uploaded.
    /// The callback marks selection after preparation, before upload/submission.
    pub fn present_latest(
        &mut self,
        mailbox: &PresentationMailbox<(GpuFrame, FrameMeta)>,
        selected: impl FnOnce(FrameMeta),
    ) -> Result<Option<FrameMeta>> {
        if self.software_blit {
            let Some((frame, meta)) = mailbox.take_latest() else {
                return Ok(None);
            };
            selected(meta);
            #[cfg(windows)]
            self.blit_gdi(&frame)?;
            #[cfg(not(windows))]
            {
                let _ = frame;
                unreachable!("software blit is only selected on Windows");
            }
            #[cfg(windows)]
            return Ok(Some(meta));
        }
        if mailbox.counters().pending_frames == 0 {
            return Ok(None);
        }
        // Acquire a swapchain target without holding the mailbox lock so newer
        // frames can supersede stale ones during any wait. A transient Timeout
        // (e.g. Wayland occluded/off-screen window) keeps the newest frame queued.
        let Some(target) = self.acquire_surface_opt()? else {
            return Ok(None);
        };
        let Some((frame, meta)) = mailbox.take_latest() else {
            return Ok(None);
        };
        selected(meta);
        self.present_to(&frame, target)?;
        Ok(Some(meta))
    }

    fn acquire_surface(&mut self) -> Result<wgpu::SurfaceTexture> {
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(err @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated)) => {
                eprintln!("[display] surface {:?}; reconfiguring", err);
                self.surface.configure(&self.device, &self.surface_config);
                self.surface
                    .get_current_texture()
                    .with_context(|| format!("重配后获取呈现表面失败：{err:?}"))?
            }
            Err(err) => return Err(anyhow::anyhow!("获取呈现表面失败：{err:?}")),
        };
        Ok(frame)
    }

    fn acquire_surface_opt(&mut self) -> Result<Option<wgpu::SurfaceTexture>> {
        match self.surface.get_current_texture() {
            Ok(frame) => Ok(Some(frame)),
            Err(wgpu::SurfaceError::Timeout) => Ok(None),
            Err(err @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated)) => {
                eprintln!("[display] surface {:?}; reconfiguring", err);
                self.surface.configure(&self.device, &self.surface_config);
                match self.surface.get_current_texture() {
                    Ok(frame) => Ok(Some(frame)),
                    Err(wgpu::SurfaceError::Timeout | wgpu::SurfaceError::Outdated) => Ok(None),
                    Err(retry_err) => Err(anyhow::anyhow!(
                        "重配后获取呈现表面失败：{retry_err:?}"
                    )),
                }
            }
            Err(err) => Err(anyhow::anyhow!("获取呈现表面失败：{err:?}")),
        }
    }

    fn render(
        &mut self,
        frame: wgpu::SurfaceTexture,
        bind_group: Option<&wgpu::BindGroup>,
    ) -> Result<wgpu::SubmissionIndex> {
        let surf_w = frame.texture.width();
        let surf_h = frame.texture.height();
        let top_h = self.phone_dock.effective_top_height(surf_h);
        let dock_h = self.phone_dock.effective_height(surf_h);
        let viewport = VideoViewport::fit_with_insets_mode(
            (self.width, self.height),
            (surf_w, surf_h),
            top_h,
            dock_h,
            self.fit_mode,
        )
        .context("计算视频视口")?;
        let uv_crop: [f32; 4] = [viewport.uv_x, viewport.uv_y, viewport.uv_w, viewport.uv_h];
        let uv_bytes: [u8; 16] = unsafe { std::mem::transmute(uv_crop) };
        self.queue.write_buffer(&self.uv_uniform_buf, 0, &uv_bytes);
        if top_h > 0 && surf_w > 0 {
            let ubo = DockUniform::from_top_bar(self.phone_dock, surf_w, top_h);
            self.queue.write_buffer(&self.top_uniform_buf, 0, ubo.as_bytes());
        }
        if dock_h > 0 && surf_w > 0 {
            let ubo = DockUniform::from_state(self.phone_dock, surf_w, dock_h);
            self.queue.write_buffer(&self.dock_uniform_buf, 0, ubo.as_bytes());
        }
        let stream_bar_rect = self.stream_bar.render_rect((surf_w, surf_h));
        if let Some((_, _, rw, rh)) = stream_bar_rect {
            let ubo = DockUniform::from_stream_bar(self.stream_bar, rw, rh);
            self.queue
                .write_buffer(&self.stream_bar_uniform_buf, 0, ubo.as_bytes());
        }
        let panel_rect = self.phone_panel_overlay.prepare(
            &self.device,
            &self.queue,
            self.phone_panel.as_ref(),
            surf_w,
            surf_h,
        );
        let hud_rect = self.hud_overlay.prepare(
            &self.device,
            &self.queue,
            self.hud_hint.as_ref(),
            surf_w,
            surf_h,
        );
        let video_bg = bind_group.unwrap_or(&self.bind_group);
        let view = frame.texture.create_view(&Default::default());
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("loopback-enc"),
            });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("loopback-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some((vx, vy, vw, vh)) = clamp_viewport_to_target(
                viewport.x,
                viewport.y,
                viewport.width,
                viewport.height,
                surf_w,
                surf_h,
            ) {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, video_bg, &[]);
                pass.set_bind_group(1, &self.uv_bind_group, &[]);
                pass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                pass.draw(0..3, 0..1);
            }
            if top_h > 0 && surf_w > 0 {
                if let Some((vx, vy, vw, vh)) =
                    clamp_viewport_to_target(0.0, 0.0, surf_w as f32, top_h as f32, surf_w, surf_h)
                {
                    pass.set_pipeline(&self.dock_pipeline);
                    pass.set_bind_group(0, &self.top_bind_group, &[]);
                    pass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                    pass.draw(0..3, 0..1);
                }
            }
            if dock_h > 0 && surf_w > 0 {
                if let Some((vx, vy, vw, vh)) = clamp_viewport_to_target(
                    0.0,
                    (surf_h.saturating_sub(dock_h)) as f32,
                    surf_w as f32,
                    dock_h as f32,
                    surf_w,
                    surf_h,
                ) {
                    pass.set_pipeline(&self.dock_pipeline);
                    pass.set_bind_group(0, &self.dock_bind_group, &[]);
                    pass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                    pass.draw(0..3, 0..1);
                }
            }
            if let Some((rx, ry, rw, rh)) = stream_bar_rect
                .and_then(|(x, y, w, h)| clamp_viewport_to_target(x, y, w, h, surf_w, surf_h))
            {
                pass.set_pipeline(&self.dock_pipeline);
                pass.set_bind_group(0, &self.stream_bar_bind_group, &[]);
                pass.set_viewport(rx, ry, rw, rh, 0.0, 1.0);
                pass.draw(0..3, 0..1);
            }
            if let Some(rect) = panel_rect {
                self.phone_panel_overlay.draw(&mut pass, rect);
            }
            if let Some(rect) = hud_rect {
                self.hud_overlay.draw(&mut pass, rect);
            }
        }
        let submission = self.queue.submit(Some(enc.finish()));
        self._window.pre_present_notify();
        frame.present();
        Ok(submission)
    }
    fn present_to(
        &mut self,
        frame: &GpuFrame,
        target: wgpu::SurfaceTexture,
    ) -> Result<PresentStats> {
        let (fw, fh) = frame.dims();
        if (u32::from(fw), u32::from(fh)) != (self.width, self.height) {
            self.reconfigure_video(fw, fh)?;
        }
        #[cfg(target_os = "linux")]
        if let GpuFrame::Dmabuf(frame) = frame {
            anyhow::ensure!(self.dmabuf, "DMA-BUF requires explicit GPU import mode");
            self.reap_imports();
            let textures = dmabuf::import(&self.device, frame)?;
            let views = textures
                .each_ref()
                .map(|t| t.create_view(&Default::default()));
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("dmabuf-bindings"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&views[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&views[1]),
                    },
                ],
            });
            let submission = self.render(target, Some(&bind_group))?;
            let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let signal = done.clone();
            self.queue.on_submitted_work_done(move || {
                signal.store(true, std::sync::atomic::Ordering::Release)
            });
            self.pending.push_back(PendingImport {
                submission,
                done,
                _frame: frame.clone(),
                _textures: [textures[0].clone(), textures[1].clone()],
            });
            self.last_dmabuf = Some(CachedDmabuf {
                _frame: frame.clone(),
                _textures: textures,
                bind_group,
            });
            return Ok(PresentStats { submitted: true });
        }
        let media::GpuFrame::CpuNv12(nv) = frame else {
            anyhow::bail!("unsupported GPU frame");
        };
        anyhow::ensure!(
            !self.dmabuf,
            "GPU import mode requires DMA-BUF frames; CPU fallback is disabled"
        );
        let (w, h) = (self.width, self.height);
        let y_len = (w * h) as usize;
        anyhow::ensure!(nv.data.len() == y_len * 3 / 2, "NV12 字节长度不匹配");
        let y = &nv.data[..y_len];
        let uv = &nv.data[y_len..];
        // 紧凑 NV12 → 两个平面纹理（M0 上传路径；M1 dmabuf 导入取代）
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.tex_y,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            y,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.tex_uv,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            uv,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w),
                rows_per_image: Some(h / 2),
            },
            wgpu::Extent3d {
                width: w / 2,
                height: h / 2,
                depth_or_array_layers: 1,
            },
        );
        self.has_cpu_frame = true;
        self.render(target, None)?;
        Ok(PresentStats { submitted: true })
    }

    #[cfg(target_os = "linux")]
    fn reap_imports(&mut self) {
        self.device.poll(wgpu::Maintain::Poll);
        if self.pending.len() >= 3 {
            self.device.poll(wgpu::Maintain::WaitForSubmissionIndex(
                self.pending.front().unwrap().submission.clone(),
            ));
        }
        while self
            .pending
            .front()
            .is_some_and(|p| p.done.load(std::sync::atomic::Ordering::Acquire))
        {
            self.pending.pop_front();
        }
    }
}

#[cfg(windows)]
impl WgpuPresenter {
    fn blit_gdi(&mut self, frame: &media::GpuFrame) -> Result<()> {
        let media::GpuFrame::CpuNv12(nv) = frame else {
            anyhow::bail!("GDI present expects CPU NV12");
        };
        if (u32::from(nv.width), u32::from(nv.height)) != (self.width, self.height) {
            self.reconfigure_video(nv.width, nv.height)?;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        anyhow::ensure!(nv.data.len() == w * h * 3 / 2, "NV12 字节长度不匹配");
        nv12_limited_to_bgra(&nv.data, w, h, &mut self.software_bgra);
        self.has_cpu_frame = true;
        let dock_h = self.phone_dock.effective_height(self._window.inner_size().height);
        gdi_stretch(
            self.software_hwnd,
            self.width,
            self.height,
            dock_h,
            &self.software_bgra,
        )
    }
}

#[cfg(windows)]
fn cpu_gdi_target(
    window: &winit::window::Window,
    device_type: wgpu::DeviceType,
    dmabuf: bool,
) -> (bool, isize) {
    if dmabuf || device_type != wgpu::DeviceType::Cpu {
        return (false, 0);
    }
    match hwnd_of(window) {
        Some(hwnd) => (true, hwnd),
        None => {
            eprintln!("[display] CPU adapter but no Win32 window; keeping wgpu");
            (false, 0)
        }
    }
}

#[cfg(windows)]
fn hwnd_of(window: &winit::window::Window) -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get() as isize),
        _ => None,
    }
}

#[cfg(windows)]
fn gdi_stretch(hwnd: isize, width: u32, height: u32, bottom_inset: u32, bgra: &[u8]) -> Result<()> {
    let mut rect = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    anyhow::ensure!(
        unsafe { GetClientRect(hwnd, &mut rect) } != 0,
        "GetClientRect"
    );
    let dest_w = rect.right - rect.left;
    let dest_h = rect.bottom - rect.top;
    anyhow::ensure!(dest_w > 0 && dest_h > 0, "窗口客户区为空");
    let avail_h = (dest_h as u32).saturating_sub(bottom_inset).max(1);
    let viewport = VideoViewport::fit_with_bottom_inset(
        (width, height),
        (dest_w as u32, dest_h as u32),
        bottom_inset,
    )
    .context("GDI viewport")?;
    let hdc = unsafe { GetDC(hwnd) };
    anyhow::ensure!(hdc != 0, "GetDC");
    let info = BitmapInfoHeader {
        size: 40,
        width: width as i32,
        height: -(height as i32),
        planes: 1,
        bit_count: 32,
        compression: 0,
        size_image: (bgra.len() as u32),
        x_pels: 0,
        y_pels: 0,
        clr_used: 0,
        clr_important: 0,
    };
    unsafe {
        if bottom_inset > 0 && (avail_h as i32) < dest_h {
            PatBlt(
                hdc,
                0,
                avail_h as i32,
                dest_w,
                dest_h - avail_h as i32,
                0x0000_0042,
            );
        }
        SetStretchBltMode(hdc, 3);
        let written = StretchDIBits(
            hdc,
            viewport.x.round() as i32,
            viewport.y.round() as i32,
            viewport.width.round() as i32,
            viewport.height.round() as i32,
            0,
            0,
            width as i32,
            height as i32,
            bgra.as_ptr().cast(),
            &info,
            0,
            0x00CC_0020,
        );
        ReleaseDC(hwnd, hdc);
        anyhow::ensure!(written != 0, "StretchDIBits");
    }
    Ok(())
}

#[cfg(windows)]
fn gdi_fill_black(hwnd: isize) -> Result<()> {
    let mut rect = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    anyhow::ensure!(
        unsafe { GetClientRect(hwnd, &mut rect) } != 0,
        "GetClientRect"
    );
    let hdc = unsafe { GetDC(hwnd) };
    anyhow::ensure!(hdc != 0, "GetDC");
    unsafe {
        PatBlt(
            hdc,
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            0x0000_0042,
        );
        ReleaseDC(hwnd, hdc);
    }
    Ok(())
}

#[cfg(windows)]
#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels: i32,
    y_pels: i32,
    clr_used: u32,
    clr_important: u32,
}

#[cfg(windows)]
#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
}

#[cfg(windows)]
#[link(name = "gdi32")]
extern "system" {
    fn StretchDIBits(
        hdc: isize,
        x_dest: i32,
        y_dest: i32,
        dest_w: i32,
        dest_h: i32,
        x_src: i32,
        y_src: i32,
        src_w: i32,
        src_h: i32,
        bits: *const core::ffi::c_void,
        bmi: *const BitmapInfoHeader,
        usage: u32,
        rop: u32,
    ) -> i32;
    fn SetStretchBltMode(hdc: isize, mode: i32) -> i32;
    fn PatBlt(hdc: isize, x: i32, y: i32, w: i32, h: i32, rop: u32) -> i32;
}

impl Drop for WgpuPresenter {
    fn drop(&mut self) {
        // Surface leases must outlive all sampling, even on close/error paths.
        #[cfg(target_os = "linux")]
        {
            self.last_dmabuf = None;
            if !self.pending.is_empty() {
                self.device.poll(wgpu::Maintain::Wait);
                self.pending.clear();
            }
        }
        self.has_cpu_frame = false;
    }
}

impl Presenter for WgpuPresenter {
    fn present(&mut self, frame: &GpuFrame) -> Result<PresentStats> {
        if self.software_blit {
            #[cfg(windows)]
            {
                self.blit_gdi(frame)?;
                return Ok(PresentStats { submitted: true });
            }
            #[cfg(not(windows))]
            {
                let _ = frame;
                unreachable!("software blit is only selected on Windows");
            }
        }
        let target = self.acquire_surface()?;
        self.present_to(frame, target)
    }

    fn alive(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        choose_present_mode, choose_surface_format, DockButton, PhoneDockState, StreamBarButton,
        StreamBarState, TopBarHit, VideoFitMode, VideoViewport,
    };

    #[test]
    fn prefers_mailbox_then_fifo_relaxed_over_fifo() {
        assert_eq!(
            choose_present_mode(&[
                wgpu::PresentMode::Fifo,
                wgpu::PresentMode::Mailbox,
                wgpu::PresentMode::Immediate,
            ]),
            wgpu::PresentMode::Mailbox
        );
        assert_eq!(
            choose_present_mode(&[
                wgpu::PresentMode::Fifo,
                wgpu::PresentMode::FifoRelaxed,
                wgpu::PresentMode::Immediate,
            ]),
            wgpu::PresentMode::FifoRelaxed
        );
        assert_eq!(
            choose_present_mode(&[wgpu::PresentMode::Fifo, wgpu::PresentMode::Immediate]),
            wgpu::PresentMode::Fifo
        );
        assert_eq!(
            choose_present_mode(&[wgpu::PresentMode::Fifo]),
            wgpu::PresentMode::Fifo
        );
    }

    #[test]
    fn limited_neutral_pixels_stay_gray() {
        let mut nv12 = vec![0u8; 2 * 2 * 3 / 2];
        nv12[..4].fill(16);
        nv12[4..].fill(128);
        let mut bgra = [0u8; 16];
        super::nv12_limited_to_bgra(&nv12, 2, 2, &mut bgra);
        assert!(bgra
            .chunks(4)
            .all(|px| px[0] <= 1 && px[1] <= 1 && px[2] <= 1));
        nv12[..4].fill(235);
        super::nv12_limited_to_bgra(&nv12, 2, 2, &mut bgra);
        assert!(bgra
            .chunks(4)
            .all(|px| px[0] >= 254 && px[1] >= 254 && px[2] >= 254));
    }

    #[test]
    fn prefers_linear_surface_format_for_display_domain_shader_output() {
        assert_eq!(
            choose_surface_format(&[
                wgpu::TextureFormat::Bgra8UnormSrgb,
                wgpu::TextureFormat::Bgra8Unorm,
            ]),
            Some(wgpu::TextureFormat::Bgra8Unorm)
        );
    }

    #[test]
    fn portrait_window_preserves_video_aspect() {
        let v = VideoViewport::fit((1920, 1080), (1873, 2046)).unwrap();
        assert!((v.width / v.height - 16.0 / 9.0).abs() < 0.0001);
        assert_eq!(v.x, 0.0);
        assert!((v.y - (2046.0 - v.height) / 2.0).abs() < 0.001);
        assert_eq!(v.width, 1873.0);
    }

    #[test]
    fn wide_window_centers_video_and_maps_pointer() {
        let v = VideoViewport::fit((1920, 1080), (2560, 1080)).unwrap();
        assert_eq!(
            v,
            VideoViewport {
                x: 320.0,
                y: 0.0,
                width: 1920.0,
                height: 1080.0,
                uv_x: 0.0,
                uv_y: 0.0,
                uv_w: 1.0,
                uv_h: 1.0,
            }
        );
        assert_eq!(v.pointer(100.0, 500.0), None);
        assert_eq!(v.pointer(320.0, 0.0), Some((0, 0)));
        assert_eq!(v.pointer(1280.0, 540.0), Some((32768, 32768)));
        assert_eq!(v.pointer(2240.0, 1080.0), Some((65535, 65535)));
    }

    #[test]
    fn matching_aspect_and_minimized_windows() {
        assert_eq!(
            VideoViewport::fit((1920, 1080), (1280, 720)).unwrap(),
            VideoViewport {
                x: 0.0,
                y: 0.0,
                width: 1280.0,
                height: 720.0,
                uv_x: 0.0,
                uv_y: 0.0,
                uv_w: 1.0,
                uv_h: 1.0,
            }
        );
        assert!(VideoViewport::fit((1920, 1080), (0, 720)).is_none());
        assert!(VideoViewport::fit((0, 1080), (1280, 720)).is_none());
    }

    #[test]
    fn fit_modes_cover_and_stretch_eliminate_black_bars_and_map_pointer() {
        // 16:9 video in ultra-wide 2560x1080 window
        let cover = VideoViewport::fit_with_insets_mode(
            (1920, 1080),
            (2560, 1080),
            0,
            0,
            VideoFitMode::Cover,
        )
        .unwrap();
        assert_eq!(cover.x, 0.0);
        assert_eq!(cover.y, 0.0);
        assert_eq!(cover.width, 2560.0);
        assert_eq!(cover.height, 1080.0);
        assert_eq!(cover.uv_x, 0.0);
        assert_eq!(cover.uv_w, 1.0);
        // Video is taller than 21:9 window -> vertical center crop: uv_h = (16/9)/(2560/1080) = 0.75
        assert!((cover.uv_h - 0.75).abs() < 0.001);
        assert!((cover.uv_y - 0.125).abs() < 0.001);
        // Top-left corner of window maps to (0, 12.5% of height), center maps to (50%, 50%)
        let tl = cover.pointer(0.0, 0.0).unwrap();
        assert_eq!(tl.0, 0);
        assert!((i32::from(tl.1) - (0.125 * 65535.0) as i32).abs() <= 2);
        assert_eq!(cover.pointer(1280.0, 540.0), Some((32768, 32768)));

        let stretch = VideoViewport::fit_with_insets_mode(
            (1920, 1080),
            (2560, 1080),
            0,
            0,
            VideoFitMode::Stretch,
        )
        .unwrap();
        assert_eq!(stretch.width, 2560.0);
        assert_eq!(stretch.height, 1080.0);
        assert_eq!(stretch.uv_w, 1.0);
        assert_eq!(stretch.uv_h, 1.0);
        assert_eq!(stretch.pointer(0.0, 0.0), Some((0, 0)));
        assert_eq!(stretch.pointer(2560.0, 1080.0), Some((65535, 65535)));
    }

    #[test]
    fn viewport_never_overflows_surface_bounds_on_float_rounding() {
        // 1920x1080 -> 1728x972 (1080p 显示器 90% 窗口) 曾在 f32 乘法下算出
        // x=-6.1e-5, w=1728.0001 触发 wgpu set_viewport 校验 panic。
        let cases = [
            ((1920, 1080), (1728, 972), 0, 0),
            ((1920, 1080), (1729, 973), 0, 0),
            ((2560, 1440), (2304, 1296), 0, 0),
            ((3840, 2160), (1728, 972), 0, 0),
            ((1088, 2400), (350, 842), 28, 44),
            ((864, 1920), (347, 841), 28, 44),
            ((1080, 2400), (450, 1072), 28, 44),
            ((1366, 768), (1229, 691), 0, 0),
        ];
        for (video, win, top, bot) in cases {
            let v = VideoViewport::fit_with_insets(video, win, top, bot).unwrap();
            assert!(v.x >= 0.0, "x < 0 for {video:?} in {win:?}: {v:?}");
            assert!(v.y >= top as f32, "y < top for {video:?} in {win:?}: {v:?}");
            assert!(v.width > 0.0 && v.height > 0.0, "empty viewport: {v:?}");
            assert!(
                v.x + v.width <= win.0 as f32,
                "x+w > target_w for {video:?} in {win:?}: {v:?}"
            );
            assert!(
                v.y + v.height <= win.1 as f32,
                "y+h > target_h for {video:?} in {win:?}: {v:?}"
            );
        }
        let exact = VideoViewport::fit((1920, 1080), (1728, 972)).unwrap();
        assert_eq!(exact.x, 0.0);
        assert_eq!(exact.y, 0.0);
        assert_eq!(exact.width, 1728.0);
        assert_eq!(exact.height, 972.0);
    }

    #[test]
    fn bottom_inset_reserves_dock_height_and_hit_tests_eight_buttons() {
        // 450x1044 窗口扣除 44px 底栏 -> 可用视口恰好 450x1000（无黑边）
        let vp = VideoViewport::fit_with_bottom_inset((1080, 2400), (450, 1044), 44).unwrap();
        assert_eq!(vp.x, 0.0);
        assert_eq!(vp.y, 0.0);
        assert!((vp.width - 450.0).abs() < 0.01);
        assert!((vp.height - 1000.0).abs() < 0.01);
        assert_eq!(vp.pointer(225.0, 1020.0), None);

        let dock = PhoneDockState {
            visible: true,
            height_px: 44,
            ..Default::default()
        };
        assert_eq!(dock.hit_test((450, 1044), 225.0, 999.0), None);
        // 450px 宽被 8 等分，每格 56.25px；第 2、3 格已互换为 Recents / Home，末尾新增 AppPanel / Settings
        assert_eq!(dock.hit_test((450, 1044), 28.0, 1022.0), Some(DockButton::Back));
        assert_eq!(dock.hit_test((450, 1044), 84.0, 1022.0), Some(DockButton::Recents));
        assert_eq!(dock.hit_test((450, 1044), 140.0, 1022.0), Some(DockButton::Home));
        assert_eq!(dock.hit_test((450, 1044), 197.0, 1022.0), Some(DockButton::ScreenOff));
        assert_eq!(dock.hit_test((450, 1044), 253.0, 1022.0), Some(DockButton::Rotate));
        assert_eq!(dock.hit_test((450, 1044), 309.0, 1022.0), Some(DockButton::AlwaysOnTop));
        assert_eq!(dock.hit_test((450, 1044), 365.0, 1022.0), Some(DockButton::AppPanel));
        assert_eq!(dock.hit_test((450, 1044), 422.0, 1022.0), Some(DockButton::Settings));
    }

    #[test]
    fn top_and_bottom_insets_center_video_and_hit_test_top_bar() {
        let vp = VideoViewport::fit_with_insets((1080, 2400), (450, 1072), 28, 44).unwrap();
        assert_eq!(vp.x, 0.0);
        assert_eq!(vp.y, 28.0);
        assert!((vp.width - 450.0).abs() < 0.01);
        assert!((vp.height - 1000.0).abs() < 0.01);
        assert_eq!(vp.pointer(225.0, 14.0), None);
        assert_eq!(vp.pointer(225.0, 28.0), Some((32768, 0)));

        let dock = PhoneDockState {
            visible: true,
            top_height_px: 28,
            height_px: 44,
            ..Default::default()
        };
        assert_eq!(dock.effective_top_height(1072), 28);
        assert_eq!(dock.hit_test_top((450, 1072), 14.0, 14.0), Some(TopBarHit::SplitApp));
        assert_eq!(dock.hit_test_top((450, 1072), 225.0, 14.0), Some(TopBarHit::Drag));
        assert_eq!(dock.hit_test_top((450, 1072), 435.0, 14.0), Some(TopBarHit::Close));
        assert_eq!(dock.hit_test_top((450, 1072), 225.0, 30.0), None);
    }

    #[test]
    fn stream_bar_trigger_expand_and_hit_tests_seven_buttons() {
        let win = (1920, 1080);
        let collapsed = StreamBarState {
            visible: true,
            expanded: false,
            scale_pct: 100,
            ..Default::default()
        };
        assert!(collapsed.hits_expand_trigger(win, 960.0, 6.0));
        assert!(!collapsed.hits_expand_trigger(win, 40.0, 6.0));
        assert!(!collapsed.captures_pointer(win, 960.0, 6.0));
        assert_eq!(collapsed.hit_test(win, 960.0, 20.0), None);

        let expanded = StreamBarState {
            visible: true,
            expanded: true,
            scale_pct: 100,
            ..Default::default()
        };
        let (rx, ry, rw, rh) = expanded.render_rect(win).unwrap();
        assert!((rx - (1920.0 - rw) * 0.5).abs() < 0.01);
        assert!(expanded.contains_keep_open(win, 960.0, 2.0));
        assert!(expanded.captures_pointer(win, 960.0, f64::from(ry + rh * 0.5)));
        assert!(!expanded.contains_keep_open(win, 960.0, f64::from(ry + rh + 24.0)));

        let pad_x = 8.0;
        let inner_w = f64::from(rw) - pad_x * 2.0;
        let slot_w = inner_w / 7.0;
        let cy = f64::from(ry + rh * 0.5);
        for (i, expected) in [
            StreamBarButton::Fullscreen,
            StreamBarButton::MouseCapture,
            StreamBarButton::CycleDisplay,
            StreamBarButton::FitResolution,
            StreamBarButton::AudioMode,
            StreamBarButton::AlwaysOnTop,
            StreamBarButton::Disconnect,
        ]
        .into_iter()
        .enumerate()
        {
            let cx = f64::from(rx) + pad_x + (i as f64 + 0.5) * slot_w;
            assert_eq!(expanded.hit_test(win, cx, cy), Some(expected));
            let b_cx = expanded.button_center_x(win, expected).unwrap();
            assert!((f64::from(b_cx) - cx).abs() < 0.05);
        }
        // 左右圆角内边距自动吸附首尾按钮，无点击死区
        assert_eq!(
            expanded.hit_test(win, f64::from(rx) + 2.0, cy),
            Some(StreamBarButton::Fullscreen)
        );
        assert_eq!(
            expanded.hit_test(win, f64::from(rx + rw) - 2.0, cy),
            Some(StreamBarButton::Disconnect)
        );
        assert!(expanded.tooltip_anchor_y(win) > ry + rh);
    }
}

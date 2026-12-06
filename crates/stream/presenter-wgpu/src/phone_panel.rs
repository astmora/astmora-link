//! 手机串流浮窗内置 GPU 面板：应用面板（快速小窗启动 App）与串流设置面板。
//!
//! 仅在面板状态/悬停/滚动或窗口尺寸变化时重栅格化一次 RGBA8 纹理，空闲零开销；
//! 命中测试与绘制共用同一套布局几何，保证点击区域与视觉像素严格对齐。

use crate::overlay::{
    blend_pixel, find_glyph, load_system_fonts, sd_round_box, smoothstep, OVERLAY_SHADER,
};
use crate::VideoFitMode;
use ab_glyph::{Font, FontVec, PxScale, ScaleFont};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneAppItem {
    pub pkg: String,
    pub label: String,
    pub system: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneVirtualSession {
    pub pkg: String,
    pub label: String,
    pub display_id: i32,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhonePanelMode {
    Apps,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhonePanelHit {
    Background,
    Close,
    DetachTopApp,
    RefreshApps,
    SearchBox,
    ClearSearch,
    ToggleSystemApps,
    OpenSession(usize),
    CloseSession(usize),
    LaunchApp(usize),
    SetFps(u32),
    SetBitrateMbps(u32),
    SetAudioMode(u8),
    SetFitMode(VideoFitMode),
    TogglePerfHud,
    ToggleAlwaysOnTop,
    ToggleScreenOff,
    OpenAndroidSettings,
    OpenAppsPanel,
    ResetInputs,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PhonePanelState {
    pub mode: PhonePanelMode,
    pub scale_pct: u16,
    pub top_inset_px: u32,
    pub bottom_inset_px: u32,
    pub hovered: Option<PhonePanelHit>,
    pub pressed: Option<PhonePanelHit>,
    pub apps: Vec<PhoneAppItem>,
    pub sessions: Vec<PhoneVirtualSession>,
    pub query: String,
    pub show_system: bool,
    pub apps_loading: bool,
    pub apps_error: Option<String>,
    pub launching_pkg: Option<String>,
    pub scroll_px: i32,
    pub dims: (u16, u16),
    pub target_fps: u32,
    pub target_bitrate_mbps: u32,
    pub audio_mode_idx: u8,
    pub fit_mode: VideoFitMode,
    pub show_perf_hud: bool,
    pub always_on_top: bool,
    pub screen_off: bool,
}

impl PhonePanelState {
    /// 按当前搜索词与“第三方/全部”筛选条件返回匹配应用在 `self.apps` 中的下标列表。
    pub fn filtered_app_indices(&self) -> Vec<usize> {
        let q = self.query.trim().to_lowercase();
        self.apps
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                if !self.show_system && a.system {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                a.label.to_lowercase().contains(&q) || a.pkg.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn hit_test(&self, window: (u32, u32), x: f64, y: f64) -> Option<PhonePanelHit> {
        let layout = compute_layout(self, window.0, window.1)?;
        let fx = x as f32;
        let fy = y as f32;
        if !layout.panel.contains(fx, fy) {
            return None;
        }
        let lx = fx - layout.panel.x;
        let ly = fy - layout.panel.y;
        for &(rect, hit) in layout.hits.iter().rev() {
            if rect.contains(lx, ly) {
                return Some(hit);
            }
        }
        Some(PhonePanelHit::Background)
    }

    pub fn max_scroll_px(&self, window: (u32, u32)) -> i32 {
        compute_layout(self, window.0, window.1)
            .map(|l| l.max_scroll_px)
            .unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug)]
struct Rect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Rect {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }

    fn right(self) -> f32 {
        self.x + self.w
    }

    fn bottom(self) -> f32 {
        self.y + self.h
    }

    fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }

    fn intersect(self, other: Rect) -> Option<Rect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
        } else {
            None
        }
    }
}

struct PanelLayout {
    /// 窗口物理像素坐标系下的面板外框
    panel: Rect,
    /// 面板局部坐标系下各可点击控件（按绘制顺序，命中测试逆序扫描）
    hits: Vec<(Rect, PhonePanelHit)>,
    /// 内容区可滚动视口（仅 Apps 模式有）
    scroll_clip: Option<Rect>,
    /// 已钳制的滚动偏移（物理像素）
    clamped_scroll: i32,
    /// 最大可滚动物理像素
    max_scroll_px: i32,
    /// 内容总高度（物理像素）
    content_height: f32,
    /// 过滤后的应用下标列表（仅 Apps 模式有）
    filtered_indices: Vec<usize>,
    /// Apps 模式：header / search / sessions / app cards 的预计算几何
    apps_geom: Option<AppsGeom>,
    /// Settings 模式：分组控件几何
    settings_geom: Option<SettingsGeom>,
    scale: f32,
}

struct AppsGeom {
    header_h: f32,
    detach_btn: Rect,
    refresh_btn: Rect,
    close_btn: Rect,
    search_rect: Rect,
    clear_btn: Option<Rect>,
    filter_btn: Rect,
    sessions_header_y: Option<f32>,
    session_rows: Vec<(usize, Rect, Rect)>, // (sess_idx, row_rect, close_btn_rect)
    apps_header_y: Option<f32>,
    app_cards: Vec<(usize, usize, Rect)>, // (filtered_pos, app_idx, card_rect)
}

struct SettingsGeom {
    header_h: f32,
    close_btn: Rect,
    rows: Vec<SettingsRow>,
    toggles: Vec<(Rect, PhonePanelHit, &'static str, bool)>,
    actions: Vec<(Rect, PhonePanelHit, &'static str, bool)>,
}

struct SettingsRow {
    label: &'static str,
    label_y: f32,
    pills: Vec<(Rect, PhonePanelHit, &'static str, bool)>,
}

fn scale_factor(scale_pct: u16) -> f32 {
    f32::from(if scale_pct == 0 {
        100
    } else {
        scale_pct.clamp(100, 300)
    }) / 100.0
}

fn compute_layout(state: &PhonePanelState, surf_w: u32, surf_h: u32) -> Option<PanelLayout> {
    if surf_w < 180 || surf_h < 200 {
        return None;
    }
    let s = scale_factor(state.scale_pct);
    let sw = surf_w as f32;
    let sh = surf_h as f32;
    let top_inset = state.top_inset_px as f32;
    let bot_inset = state.bottom_inset_px as f32;
    let avail_h = (sh - top_inset - bot_inset - 14.0 * s).max(0.0);
    if avail_h < 120.0 * s.min(1.5) {
        return None;
    }

    let margin_x = (10.0 * s).round();
    let max_w = (sw - margin_x * 2.0).max(160.0);
    let pad = (12.0 * s).round();

    match state.mode {
        PhonePanelMode::Apps => {
            let panel_w = max_w.min((430.0 * s).round()).round();
            let panel_h = avail_h.min((540.0 * s).round()).max((220.0 * s).min(avail_h)).round();
            let panel_x = ((sw - panel_w) * 0.5).round();
            let panel_y = (sh - bot_inset - 8.0 * s - panel_h).max(top_inset + 6.0 * s).round();
            let panel = Rect::new(panel_x, panel_y, panel_w, panel_h);

            let header_h = (40.0 * s).round();
            let btn_h = (24.0 * s).round();
            let btn_y = ((header_h - btn_h) * 0.5).round();
            let close_w = (26.0 * s).round();
            let refresh_w = (44.0 * s).round();
            let detach_w = (68.0 * s).round();
            let gap = (6.0 * s).round();

            let close_btn = Rect::new(panel_w - pad - close_w, btn_y, close_w, btn_h);
            let refresh_btn = Rect::new(close_btn.x - gap - refresh_w, btn_y, refresh_w, btn_h);
            let detach_btn = Rect::new(refresh_btn.x - gap - detach_w, btn_y, detach_w, btn_h);

            let search_y = header_h + (8.0 * s).round();
            let search_h = (30.0 * s).round();
            let filter_w = (76.0 * s).round();
            let search_w = (panel_w - pad * 2.0 - filter_w - gap).max(80.0);
            let search_rect = Rect::new(pad, search_y, search_w, search_h);
            let clear_btn = (!state.query.is_empty()).then(|| {
                let cw = (22.0 * s).round();
                Rect::new(
                    search_rect.right() - cw - (4.0 * s).round(),
                    search_y + ((search_h - cw) * 0.5).round(),
                    cw,
                    cw,
                )
            });
            let filter_btn = Rect::new(search_rect.right() + gap, search_y, filter_w, search_h);

            let scroll_top = search_rect.bottom() + (10.0 * s).round();
            let scroll_bot = (panel_h - pad).max(scroll_top + 20.0);
            let scroll_clip = Rect::new(pad, scroll_top, panel_w - pad * 2.0, scroll_bot - scroll_top);

            let filtered = state.filtered_app_indices();

            // 先在未滚动的局部坐标系中计算内容高度
            let scrollbar_reserve = (6.0 * s).round();
            let content_w = (scroll_clip.w - scrollbar_reserve).max(100.0);
            let mut cy = 0.0f32;
            let mut sessions_header_y = None;
            let mut raw_sessions = Vec::new();

            if !state.sessions.is_empty() {
                sessions_header_y = Some(cy);
                cy += (20.0 * s).round();
                let row_h = (34.0 * s).round();
                let close_sess_w = (34.0 * s).round();
                for (si, _) in state.sessions.iter().enumerate() {
                    let row_rect = Rect::new(scroll_clip.x, cy, content_w, row_h);
                    let close_r = Rect::new(
                        row_rect.right() - close_sess_w - (4.0 * s).round(),
                        cy + (5.0 * s).round(),
                        close_sess_w,
                        row_h - (10.0 * s).round(),
                    );
                    raw_sessions.push((si, row_rect, close_r));
                    cy += row_h + (6.0 * s).round();
                }
                cy += (4.0 * s).round();
            }

            let mut apps_header_y = None;
            let mut raw_apps = Vec::new();
            if !filtered.is_empty() {
                apps_header_y = Some(cy);
                cy += (20.0 * s).round();
                let cols: usize = if content_w >= 260.0 * s { 2 } else { 1 };
                let col_gap = (8.0 * s).round();
                let row_gap = (8.0 * s).round();
                let card_w = ((content_w - col_gap * (cols as f32 - 1.0)) / cols as f32).floor();
                let card_h = (40.0 * s).round();
                for (fidx, &app_idx) in filtered.iter().enumerate() {
                    let col = fidx % cols;
                    let row = fidx / cols;
                    let cx = scroll_clip.x + (col as f32) * (card_w + col_gap);
                    let ry = cy + (row as f32) * (card_h + row_gap);
                    raw_apps.push((fidx, app_idx, Rect::new(cx, ry, card_w, card_h)));
                }
                let total_rows = (filtered.len() + cols - 1) / cols;
                cy += (total_rows as f32) * (card_h + row_gap);
            }

            let content_height = cy;
            let max_scroll_px = (content_height - scroll_clip.h).max(0.0).ceil() as i32;
            let clamped_scroll = state.scroll_px.clamp(0, max_scroll_px);
            let scroll_f = clamped_scroll as f32;

            let mut hits = Vec::with_capacity(8 + raw_sessions.len() * 2 + raw_apps.len());
            hits.push((detach_btn, PhonePanelHit::DetachTopApp));
            hits.push((refresh_btn, PhonePanelHit::RefreshApps));
            hits.push((close_btn, PhonePanelHit::Close));
            hits.push((search_rect, PhonePanelHit::SearchBox));
            if let Some(cb) = clear_btn {
                hits.push((cb, PhonePanelHit::ClearSearch));
            }
            hits.push((filter_btn, PhonePanelHit::ToggleSystemApps));

            let mut session_rows = Vec::with_capacity(raw_sessions.len());
            for (si, mut rr, mut cr) in raw_sessions {
                rr.y = scroll_clip.y + rr.y - scroll_f;
                cr.y = scroll_clip.y + cr.y - scroll_f;
                if let Some(clipped) = rr.intersect(scroll_clip) {
                    hits.push((clipped, PhonePanelHit::OpenSession(si)));
                }
                if let Some(clipped) = cr.intersect(scroll_clip) {
                    hits.push((clipped, PhonePanelHit::CloseSession(si)));
                }
                session_rows.push((si, rr, cr));
            }

            let mut app_cards = Vec::with_capacity(raw_apps.len());
            for (fidx, aidx, mut cr) in raw_apps {
                cr.y = scroll_clip.y + cr.y - scroll_f;
                if let Some(clipped) = cr.intersect(scroll_clip) {
                    hits.push((clipped, PhonePanelHit::LaunchApp(fidx)));
                }
                app_cards.push((fidx, aidx, cr));
            }

            Some(PanelLayout {
                panel,
                hits,
                scroll_clip: Some(scroll_clip),
                clamped_scroll,
                max_scroll_px,
                content_height,
                filtered_indices: filtered,
                apps_geom: Some(AppsGeom {
                    header_h,
                    detach_btn,
                    refresh_btn,
                    close_btn,
                    search_rect,
                    clear_btn,
                    filter_btn,
                    sessions_header_y: sessions_header_y.map(|y| scroll_clip.y + y - scroll_f),
                    session_rows,
                    apps_header_y: apps_header_y.map(|y| scroll_clip.y + y - scroll_f),
                    app_cards,
                }),
                settings_geom: None,
                scale: s,
            })
        }
        PhonePanelMode::Settings => {
            let panel_w = max_w.min((376.0 * s).round()).round();
            let header_h = (40.0 * s).round();
            let row_h = (30.0 * s).round();
            let row_gap = (10.0 * s).round();
            let label_w = (54.0 * s).round();
            let pill_gap = (6.0 * s).round();

            let mut cy = header_h + (12.0 * s).round();
            let mut rows = Vec::new();
            let mut hits = Vec::new();

            let close_w = (26.0 * s).round();
            let close_h = (24.0 * s).round();
            let close_btn = Rect::new(
                panel_w - pad - close_w,
                ((header_h - close_h) * 0.5).round(),
                close_w,
                close_h,
            );
            hits.push((close_btn, PhonePanelHit::Close));

            let build_row = |label: &'static str,
                             items: &[(&'static str, PhonePanelHit, bool)],
                             y: f32,
                             hits: &mut Vec<(Rect, PhonePanelHit)>|
             -> SettingsRow {
                let x0 = pad + label_w;
                let total_w = (panel_w - pad - x0).max(80.0);
                let n = items.len().max(1) as f32;
                let pw = ((total_w - pill_gap * (n - 1.0)) / n).floor();
                let mut pills = Vec::with_capacity(items.len());
                for (i, &(text, hit, active)) in items.iter().enumerate() {
                    let r = Rect::new(x0 + (i as f32) * (pw + pill_gap), y, pw, row_h);
                    hits.push((r, hit));
                    pills.push((r, hit, text, active));
                }
                SettingsRow {
                    label,
                    label_y: y,
                    pills,
                }
            };

            let fps_items = [
                ("30", PhonePanelHit::SetFps(30), state.target_fps <= 45),
                (
                    "60",
                    PhonePanelHit::SetFps(60),
                    state.target_fps > 45 && state.target_fps <= 75,
                ),
                (
                    "90",
                    PhonePanelHit::SetFps(90),
                    state.target_fps > 75 && state.target_fps <= 105,
                ),
                ("120", PhonePanelHit::SetFps(120), state.target_fps > 105),
            ];
            rows.push(build_row("帧率", &fps_items, cy, &mut hits));
            cy += row_h + row_gap;

            let br_items = [
                ("6M", PhonePanelHit::SetBitrateMbps(6), state.target_bitrate_mbps <= 9),
                (
                    "12M",
                    PhonePanelHit::SetBitrateMbps(12),
                    state.target_bitrate_mbps > 9 && state.target_bitrate_mbps <= 16,
                ),
                (
                    "20M",
                    PhonePanelHit::SetBitrateMbps(20),
                    state.target_bitrate_mbps > 16 && state.target_bitrate_mbps <= 26,
                ),
                ("32M", PhonePanelHit::SetBitrateMbps(32), state.target_bitrate_mbps > 26),
            ];
            rows.push(build_row("码率", &br_items, cy, &mut hits));
            cy += row_h + row_gap;

            let audio_items = [
                ("本机", PhonePanelHit::SetAudioMode(0), state.audio_mode_idx == 0),
                ("手机", PhonePanelHit::SetAudioMode(1), state.audio_mode_idx == 1),
                ("双端", PhonePanelHit::SetAudioMode(2), state.audio_mode_idx == 2),
            ];
            rows.push(build_row("声音", &audio_items, cy, &mut hits));
            cy += row_h + row_gap;

            let fit_items = [
                ("完整", PhonePanelHit::SetFitMode(VideoFitMode::Contain), state.fit_mode == VideoFitMode::Contain),
                ("裁边", PhonePanelHit::SetFitMode(VideoFitMode::Cover), state.fit_mode == VideoFitMode::Cover),
                ("拉伸", PhonePanelHit::SetFitMode(VideoFitMode::Stretch), state.fit_mode == VideoFitMode::Stretch),
            ];
            rows.push(build_row("画面", &fit_items, cy, &mut hits));
            cy += row_h + (12.0 * s).round();

            // 开关行（3 个紧凑开关芯片）
            let toggle_h = (30.0 * s).round();
            let inner_w = panel_w - pad * 2.0;
            let tw = ((inner_w - pill_gap * 2.0) / 3.0).floor();
            let toggle_specs = [
                (PhonePanelHit::TogglePerfHud, "性能HUD", state.show_perf_hud),
                (PhonePanelHit::ToggleAlwaysOnTop, "窗口置顶", state.always_on_top),
                (PhonePanelHit::ToggleScreenOff, "息屏控机", state.screen_off),
            ];
            let mut toggles = Vec::with_capacity(3);
            for (i, &(hit, label, active)) in toggle_specs.iter().enumerate() {
                let r = Rect::new(pad + (i as f32) * (tw + pill_gap), cy, tw, toggle_h);
                hits.push((r, hit));
                toggles.push((r, hit, label, active));
            }
            cy += toggle_h + (10.0 * s).round();

            // 底部快捷动作行（小窗打开手机设置 / 应用面板 / 重置键鼠）
            let act_h = (32.0 * s).round();
            let act_w_main = ((inner_w - pill_gap * 2.0) * 0.44).floor();
            let act_w_side = ((inner_w - pill_gap * 2.0 - act_w_main) * 0.5).floor();
            let r_android_set = Rect::new(pad, cy, act_w_main, act_h);
            let r_apps = Rect::new(r_android_set.right() + pill_gap, cy, act_w_side, act_h);
            let r_reset = Rect::new(r_apps.right() + pill_gap, cy, inner_w - act_w_main - act_w_side - pill_gap * 2.0, act_h);
            hits.push((r_android_set, PhonePanelHit::OpenAndroidSettings));
            hits.push((r_apps, PhonePanelHit::OpenAppsPanel));
            hits.push((r_reset, PhonePanelHit::ResetInputs));
            let actions = vec![
                (r_android_set, PhonePanelHit::OpenAndroidSettings, "小窗手机设置", true),
                (r_apps, PhonePanelHit::OpenAppsPanel, "应用面板", false),
                (r_reset, PhonePanelHit::ResetInputs, "重置键鼠", false),
            ];
            cy += act_h + pad;

            let panel_h = cy.min(avail_h).round();
            let panel_x = ((sw - panel_w) * 0.5).round();
            let panel_y = (sh - bot_inset - 8.0 * s - panel_h).max(top_inset + 6.0 * s).round();
            let panel = Rect::new(panel_x, panel_y, panel_w, panel_h);

            Some(PanelLayout {
                panel,
                hits,
                scroll_clip: None,
                clamped_scroll: 0,
                max_scroll_px: 0,
                content_height: cy,
                filtered_indices: Vec::new(),
                apps_geom: None,
                settings_geom: Some(SettingsGeom {
                    header_h,
                    close_btn,
                    rows,
                    toggles,
                    actions,
                }),
                scale: s,
            })
        }
    }
}

struct Canvas {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

impl Canvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            rgba: vec![0u8; (w as usize) * (h as usize) * 4],
        }
    }

    fn fill_round_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        fill: [u8; 4],
        border: Option<[u8; 4]>,
        clip: Option<Rect>,
    ) {
        let bounds = match clip {
            Some(c) => match rect.intersect(c) {
                Some(b) => b,
                None => return,
            },
            None => rect,
        };
        let x0 = (bounds.x.floor() as i32).max(0) as u32;
        let y0 = (bounds.y.floor() as i32).max(0) as u32;
        let x1 = (bounds.right().ceil() as i32).clamp(0, self.w as i32) as u32;
        let y1 = (bounds.bottom().ceil() as i32).clamp(0, self.h as i32) as u32;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let cx = rect.x + rect.w * 0.5;
        let cy = rect.y + rect.h * 0.5;
        let bx = rect.w * 0.5;
        let by = rect.h * 0.5;
        let r = radius.min(bx).min(by).max(0.0);
        let fill_a = f32::from(fill[3]) / 255.0;
        let border_a = border.map(|b| f32::from(b[3]) / 255.0).unwrap_or(0.0);

        for py in y0..y1 {
            let fy = py as f32 + 0.5 - cy;
            let row_off = (py as usize) * (self.w as usize) * 4;
            for px in x0..x1 {
                let fx = px as f32 + 0.5 - cx;
                let d = sd_round_box(fx, fy, bx, by, r);
                if d > 1.25 {
                    continue;
                }
                let idx = row_off + (px as usize) * 4;
                let fm = 1.0 - smoothstep(-0.75, 0.75, d);
                if fm > 0.002 && fill_a > 0.002 {
                    blend_pixel(&mut self.rgba[idx..idx + 4], fill[0], fill[1], fill[2], fm * fill_a);
                }
                if let Some(bc) = border {
                    let bm = 1.0 - smoothstep(0.0, 1.15, (d + 0.5).abs());
                    if bm > 0.002 && border_a > 0.002 {
                        blend_pixel(&mut self.rgba[idx..idx + 4], bc[0], bc[1], bc[2], bm * border_a);
                    }
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: [u8; 4], clip: Option<Rect>) {
        let rect = Rect::new(cx - radius - 1.0, cy - radius - 1.0, (radius + 1.0) * 2.0, (radius + 1.0) * 2.0);
        let bounds = match clip {
            Some(c) => match rect.intersect(c) {
                Some(b) => b,
                None => return,
            },
            None => rect,
        };
        let x0 = (bounds.x.floor() as i32).max(0) as u32;
        let y0 = (bounds.y.floor() as i32).max(0) as u32;
        let x1 = (bounds.right().ceil() as i32).clamp(0, self.w as i32) as u32;
        let y1 = (bounds.bottom().ceil() as i32).clamp(0, self.h as i32) as u32;
        let ca = f32::from(color[3]) / 255.0;
        for py in y0..y1 {
            let dy = py as f32 + 0.5 - cy;
            let row_off = (py as usize) * (self.w as usize) * 4;
            for px in x0..x1 {
                let dx = px as f32 + 0.5 - cx;
                let d = (dx * dx + dy * dy).sqrt() - radius;
                if d > 1.0 {
                    continue;
                }
                let m = 1.0 - smoothstep(-0.7, 0.7, d);
                if m > 0.002 {
                    let idx = row_off + (px as usize) * 4;
                    blend_pixel(&mut self.rgba[idx..idx + 4], color[0], color[1], color[2], m * ca);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        fonts: &[FontVec],
        text: &str,
        x: f32,
        center_y: f32,
        max_w: f32,
        px_size: f32,
        color: [u8; 3],
        centered: bool,
        clip: Option<Rect>,
    ) -> f32 {
        if fonts.is_empty() || text.is_empty() || max_w <= 4.0 {
            return 0.0;
        }
        let px_scale = PxScale::from(px_size);
        let primary = fonts[0].as_scaled(px_scale);
        let ascent = primary.ascent();
        let descent = primary.descent();
        let ellipsis_w = find_glyph(fonts, '…')
            .map(|(fi, gid)| fonts[fi].as_scaled(px_scale).h_advance(gid))
            .unwrap_or(px_size * 0.65);

        let mut placed = Vec::with_capacity(text.chars().count());
        let mut pen_x = 0.0f32;
        let mut prev: Option<(usize, ab_glyph::GlyphId)> = None;
        let mut truncated = false;

        for ch in text.chars() {
            if ch == '\n' || ch == '\r' {
                continue;
            }
            let Some((fi, gid)) = find_glyph(fonts, ch) else {
                pen_x += px_size * 0.4;
                prev = None;
                continue;
            };
            let sf = fonts[fi].as_scaled(px_scale);
            let kern = match prev {
                Some((pfi, pgid)) if pfi == fi => sf.kern(pgid, gid),
                _ => 0.0,
            };
            let adv = sf.h_advance(gid);
            if pen_x + kern + adv > max_w {
                truncated = true;
                break;
            }
            pen_x += kern;
            placed.push((fi, gid, pen_x));
            pen_x += adv;
            prev = Some((fi, gid));
        }

        if truncated {
            while let Some(&(_, _, gx)) = placed.last() {
                if gx + ellipsis_w <= max_w {
                    break;
                }
                pen_x = gx;
                placed.pop();
            }
            if let Some((fi, gid)) = find_glyph(fonts, '…') {
                placed.push((fi, gid, pen_x));
                pen_x += ellipsis_w;
            }
        }

        let start_x = if centered {
            x + (max_w - pen_x).max(0.0) * 0.5
        } else {
            x
        };
        let baseline_y = center_y + (ascent + descent) * 0.5;
        let (clip_x0, clip_y0, clip_x1, clip_y1) = match clip {
            Some(c) => (
                c.x.floor() as i32,
                c.y.floor() as i32,
                c.right().ceil() as i32,
                c.bottom().ceil() as i32,
            ),
            None => (0, 0, self.w as i32, self.h as i32),
        };

        for (fi, gid, gx) in placed {
            let glyph = gid.with_scale_and_position(
                px_scale,
                ab_glyph::point(start_x + gx, baseline_y),
            );
            if let Some(outlined) = fonts[fi].outline_glyph(glyph) {
                let bb = outlined.px_bounds();
                let ox = bb.min.x as i32;
                let oy = bb.min.y as i32;
                outlined.draw(|rx, ry, cov| {
                    let px = ox + rx as i32;
                    let py = oy + ry as i32;
                    if px >= clip_x0
                        && py >= clip_y0
                        && px < clip_x1
                        && py < clip_y1
                        && px >= 0
                        && py >= 0
                        && (px as u32) < self.w
                        && (py as u32) < self.h
                    {
                        let idx = ((py as usize) * (self.w as usize) + (px as usize)) * 4;
                        blend_pixel(&mut self.rgba[idx..idx + 4], color[0], color[1], color[2], cov);
                    }
                });
            }
        }
        pen_x
    }
}

fn avatar_color(pkg: &str) -> [u8; 4] {
    const PALETTE: &[[u8; 3]] = &[
        [16, 152, 118], // emerald
        [37, 128, 212], // sky
        [114, 92, 214], // indigo
        [204, 92, 124], // rose
        [214, 134, 42], // amber
        [20, 154, 166], // teal
        [156, 86, 206], // violet
        [198, 102, 66], // terracotta
    ];
    let mut h: u32 = 2166136261;
    for b in pkg.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    let c = PALETTE[(h as usize) % PALETTE.len()];
    [c[0], c[1], c[2], 235]
}

fn button_colors(hovered: bool, pressed: bool, active: bool, danger: bool) -> ([u8; 4], [u8; 4], [u8; 3]) {
    if danger && (hovered || pressed) {
        let bg = if pressed { [165, 36, 52, 245] } else { [205, 52, 68, 240] };
        return (bg, [242, 108, 122, 220], [255, 255, 255]);
    }
    if pressed {
        return ([24, 96, 152, 250], [72, 178, 245, 240], [255, 255, 255]);
    }
    if active {
        return ([14, 104, 156, 242], [56, 189, 248, 235], [255, 255, 255]);
    }
    if hovered {
        return ([36, 54, 82, 242], [74, 112, 162, 225], [255, 255, 255]);
    }
    ([23, 34, 52, 235], [48, 66, 94, 190], [216, 228, 244])
}

/// 将手机应用面板或设置面板栅格化为 RGBA8 纹理，返回 `(rect_in_window, tw, th, rgba)`。
pub fn rasterize_phone_panel(
    state: &PhonePanelState,
    surf_w: u32,
    surf_h: u32,
) -> Option<((f32, f32, f32, f32), u32, u32, Vec<u8>)> {
    let layout = compute_layout(state, surf_w, surf_h)?;
    let fonts = load_system_fonts();
    let tw = (layout.panel.w.round() as u32).max(16);
    let th = (layout.panel.h.round() as u32).max(16);
    let s = layout.scale;
    let mut c = Canvas::new(tw, th);

    // 面板外框底板
    c.fill_round_rect(
        Rect::new(0.0, 0.0, tw as f32, th as f32),
        (14.0 * s).round(),
        [11, 17, 29, 244],
        Some([56, 82, 118, 225]),
        None,
    );

    let is_hov = |h: PhonePanelHit| state.hovered == Some(h);
    let is_pre = |h: PhonePanelHit| state.pressed == Some(h);

    if let Some(geom) = &layout.apps_geom {
        // 顶部标题栏分隔线
        c.fill_round_rect(
            Rect::new(0.0, geom.header_h - 1.0, tw as f32, 1.0),
            0.0,
            [38, 54, 78, 190],
            None,
            None,
        );
        let pad = (12.0 * s).round();
        let title_max_w = (geom.detach_btn.x - pad - 6.0 * s).max(40.0);
        c.draw_text(
            fonts,
            if state.apps_loading && state.apps.is_empty() {
                "应用面板 · 加载中…"
            } else {
                "应用面板 · 小窗"
            },
            pad,
            geom.header_h * 0.5,
            title_max_w,
            13.5 * s,
            [240, 246, 255],
            false,
            None,
        );

        // 顶部按钮：[前台小窗] [刷新] [×]
        let (dbg, dbd, dfg) = button_colors(
            is_hov(PhonePanelHit::DetachTopApp),
            is_pre(PhonePanelHit::DetachTopApp),
            true,
            false,
        );
        c.fill_round_rect(geom.detach_btn, 6.0 * s, dbg, Some(dbd), None);
        c.draw_text(
            fonts,
            "前台小窗",
            geom.detach_btn.x,
            geom.detach_btn.y + geom.detach_btn.h * 0.5,
            geom.detach_btn.w,
            11.0 * s,
            dfg,
            true,
            None,
        );

        let (rbg, rbd, rfg) = button_colors(
            is_hov(PhonePanelHit::RefreshApps),
            is_pre(PhonePanelHit::RefreshApps),
            false,
            false,
        );
        c.fill_round_rect(geom.refresh_btn, 6.0 * s, rbg, Some(rbd), None);
        c.draw_text(
            fonts,
            "刷新",
            geom.refresh_btn.x,
            geom.refresh_btn.y + geom.refresh_btn.h * 0.5,
            geom.refresh_btn.w,
            11.0 * s,
            rfg,
            true,
            None,
        );

        let (cbg, cbd, cfg) = button_colors(
            is_hov(PhonePanelHit::Close),
            is_pre(PhonePanelHit::Close),
            false,
            true,
        );
        c.fill_round_rect(geom.close_btn, 6.0 * s, cbg, Some(cbd), None);
        c.draw_text(
            fonts,
            "×",
            geom.close_btn.x,
            geom.close_btn.y + geom.close_btn.h * 0.5,
            geom.close_btn.w,
            14.5 * s,
            cfg,
            true,
            None,
        );

        // 搜索框
        let search_border = if is_hov(PhonePanelHit::SearchBox) || !state.query.is_empty() {
            [56, 168, 232, 220]
        } else {
            [48, 66, 94, 200]
        };
        c.fill_round_rect(
            geom.search_rect,
            8.0 * s,
            [16, 24, 38, 245],
            Some(search_border),
            None,
        );
        let text_pad = (9.0 * s).round();
        let search_text_w = geom
            .clear_btn
            .map(|cb| cb.x - geom.search_rect.x - text_pad - 4.0 * s)
            .unwrap_or(geom.search_rect.w - text_pad * 2.0)
            .max(20.0);
        if state.query.is_empty() {
            c.draw_text(
                fonts,
                "搜索应用（直接打字筛选）…",
                geom.search_rect.x + text_pad,
                geom.search_rect.y + geom.search_rect.h * 0.5,
                search_text_w,
                12.0 * s,
                [128, 145, 172],
                false,
                None,
            );
        } else {
            let shown = format!("{}|", state.query);
            c.draw_text(
                fonts,
                &shown,
                geom.search_rect.x + text_pad,
                geom.search_rect.y + geom.search_rect.h * 0.5,
                search_text_w,
                12.5 * s,
                [242, 248, 255],
                false,
                None,
            );
        }
        if let Some(cb) = geom.clear_btn {
            let (bg, bd, fg) = button_colors(
                is_hov(PhonePanelHit::ClearSearch),
                is_pre(PhonePanelHit::ClearSearch),
                false,
                false,
            );
            c.fill_round_rect(cb, 5.0 * s, bg, Some(bd), None);
            c.draw_text(
                fonts,
                "×",
                cb.x,
                cb.y + cb.h * 0.5,
                cb.w,
                12.0 * s,
                fg,
                true,
                None,
            );
        }

        // 第三方 / 全部切换按钮
        let sys_cnt = state.apps.iter().filter(|a| a.system).count();
        let user_cnt = state.apps.len().saturating_sub(sys_cnt);
        let filter_label = if state.show_system {
            format!("全部 {}", state.apps.len())
        } else {
            format!("第三方 {user_cnt}")
        };
        let (fbg, fbd, ffg) = button_colors(
            is_hov(PhonePanelHit::ToggleSystemApps),
            is_pre(PhonePanelHit::ToggleSystemApps),
            state.show_system,
            false,
        );
        c.fill_round_rect(geom.filter_btn, 8.0 * s, fbg, Some(fbd), None);
        c.draw_text(
            fonts,
            &filter_label,
            geom.filter_btn.x,
            geom.filter_btn.y + geom.filter_btn.h * 0.5,
            geom.filter_btn.w,
            11.5 * s,
            ffg,
            true,
            None,
        );

        let clip = layout.scroll_clip;

        // 空状态 / 错误 / 加载提示
        if let Some(clip_r) = clip {
            if let Some(err) = &state.apps_error {
                c.fill_round_rect(
                    Rect::new(clip_r.x, clip_r.y + 4.0 * s, clip_r.w, 46.0 * s),
                    8.0 * s,
                    [78, 36, 20, 210],
                    Some([192, 118, 52, 210]),
                    Some(clip_r),
                );
                c.draw_text(
                    fonts,
                    err,
                    clip_r.x + 10.0 * s,
                    clip_r.y + 27.0 * s,
                    clip_r.w - 20.0 * s,
                    11.5 * s,
                    [254, 215, 170],
                    false,
                    Some(clip_r),
                );
            } else if state.apps.is_empty() && state.sessions.is_empty() {
                let msg = if state.apps_loading {
                    "正在从手机获取应用列表…"
                } else {
                    "暂无可启动应用，点击右上角「刷新」重试"
                };
                c.draw_text(
                    fonts,
                    msg,
                    clip_r.x,
                    clip_r.y + clip_r.h * 0.42,
                    clip_r.w,
                    12.5 * s,
                    [150, 166, 192],
                    true,
                    Some(clip_r),
                );
            } else if layout.filtered_indices.is_empty() && state.sessions.is_empty() {
                c.draw_text(
                    fonts,
                    "未匹配到应用，试试清空搜索词或切换「全部」",
                    clip_r.x,
                    clip_r.y + clip_r.h * 0.42,
                    clip_r.w,
                    12.0 * s,
                    [150, 166, 192],
                    true,
                    Some(clip_r),
                );
            }
        }

        // 运行中的小窗列表
        if let Some(hy) = geom.sessions_header_y {
            let hdr = format!("运行中的小窗 ({})", state.sessions.len());
            c.draw_text(
                fonts,
                &hdr,
                pad,
                hy + 8.0 * s,
                tw as f32 - pad * 2.0,
                11.0 * s,
                [96, 214, 168],
                false,
                clip,
            );
        }
        for &(si, row_r, close_r) in &geom.session_rows {
            if let Some(clip_r) = clip {
                if row_r.intersect(clip_r).is_none() {
                    continue;
                }
            }
            let Some(sess) = state.sessions.get(si) else {
                continue;
            };
            let hit = PhonePanelHit::OpenSession(si);
            let (bg, bd, fg) = button_colors(is_hov(hit), is_pre(hit), false, false);
            c.fill_round_rect(row_r, 8.0 * s, bg, Some(bd), clip);
            c.fill_circle(
                row_r.x + 12.0 * s,
                row_r.y + row_r.h * 0.5,
                3.5 * s,
                [52, 211, 153, 255],
                clip,
            );
            let label = format!("{}  :{}", sess.label, sess.port);
            let label_w = (close_r.x - row_r.x - 26.0 * s).max(20.0);
            c.draw_text(
                fonts,
                &label,
                row_r.x + 22.0 * s,
                row_r.y + row_r.h * 0.5,
                label_w,
                12.0 * s,
                fg,
                false,
                clip,
            );
            let chit = PhonePanelHit::CloseSession(si);
            let (cbg, cbd, cfg) = button_colors(is_hov(chit), is_pre(chit), false, true);
            c.fill_round_rect(close_r, 5.0 * s, cbg, Some(cbd), clip);
            c.draw_text(
                fonts,
                "关",
                close_r.x,
                close_r.y + close_r.h * 0.5,
                close_r.w,
                11.0 * s,
                cfg,
                true,
                clip,
            );
        }

        // 应用网格卡片
        if let Some(hy) = geom.apps_header_y {
            let hdr = format!("点击即独立小窗打开 ({})", layout.filtered_indices.len());
            c.draw_text(
                fonts,
                &hdr,
                pad,
                hy + 8.0 * s,
                tw as f32 - pad * 2.0,
                11.0 * s,
                [146, 164, 192],
                false,
                clip,
            );
        }
        for &(fidx, aidx, card_r) in &geom.app_cards {
            if let Some(clip_r) = clip {
                if card_r.intersect(clip_r).is_none() {
                    continue;
                }
            }
            let Some(app) = state.apps.get(aidx) else {
                continue;
            };
            let hit = PhonePanelHit::LaunchApp(fidx);
            let launching = state.launching_pkg.as_deref() == Some(app.pkg.as_str());
            let (bg, bd, fg) = button_colors(is_hov(hit), is_pre(hit), launching, false);
            c.fill_round_rect(card_r, 9.0 * s, bg, Some(bd), clip);

            // 左侧圆角首字图标徽章
            let av_sz = (24.0 * s).round();
            let av_r = Rect::new(
                card_r.x + (8.0 * s).round(),
                card_r.y + ((card_r.h - av_sz) * 0.5).round(),
                av_sz,
                av_sz,
            );
            c.fill_round_rect(av_r, 6.0 * s, avatar_color(&app.pkg), None, clip);
            let initial: String = app
                .label
                .chars()
                .find(|ch| !ch.is_whitespace())
                .map(|ch| ch.to_uppercase().to_string())
                .unwrap_or_else(|| "A".to_string());
            c.draw_text(
                fonts,
                &initial,
                av_r.x,
                av_r.y + av_r.h * 0.5,
                av_r.w,
                12.0 * s,
                [255, 255, 255],
                true,
                clip,
            );

            // 应用名称
            let tx = av_r.right() + (8.0 * s).round();
            let tw_txt = (card_r.right() - tx - (6.0 * s).round()).max(16.0);
            let txt = if launching {
                format!("启动 {}…", app.label)
            } else {
                app.label.clone()
            };
            c.draw_text(
                fonts,
                &txt,
                tx,
                card_r.y + card_r.h * 0.5,
                tw_txt,
                12.2 * s,
                fg,
                false,
                clip,
            );
        }

        // 右侧细滚动条
        if let Some(clip_r) = clip {
            if layout.max_scroll_px > 0 && layout.content_height > clip_r.h {
                let ratio = (clip_r.h / layout.content_height).clamp(0.12, 1.0);
                let thumb_h = (clip_r.h * ratio).max(22.0 * s);
                let frac = layout.clamped_scroll as f32 / (layout.max_scroll_px as f32).max(1.0);
                let thumb_y = clip_r.y + (clip_r.h - thumb_h) * frac;
                let bar_w = (3.5 * s).max(2.5);
                c.fill_round_rect(
                    Rect::new(clip_r.right() - bar_w, thumb_y, bar_w, thumb_h),
                    bar_w * 0.5,
                    [110, 142, 186, 175],
                    None,
                    Some(clip_r),
                );
            }
        }
    } else if let Some(geom) = &layout.settings_geom {
        c.fill_round_rect(
            Rect::new(0.0, geom.header_h - 1.0, tw as f32, 1.0),
            0.0,
            [38, 54, 78, 190],
            None,
            None,
        );
        let pad = (12.0 * s).round();
        let hdr = if state.dims.0 > 0 && state.dims.1 > 0 {
            format!("串流设置 · {}×{}", state.dims.0, state.dims.1)
        } else {
            "串流与浮窗设置".to_string()
        };
        c.draw_text(
            fonts,
            &hdr,
            pad,
            geom.header_h * 0.5,
            (geom.close_btn.x - pad - 8.0 * s).max(40.0),
            13.5 * s,
            [240, 246, 255],
            false,
            None,
        );
        let (cbg, cbd, cfg) = button_colors(
            is_hov(PhonePanelHit::Close),
            is_pre(PhonePanelHit::Close),
            false,
            true,
        );
        c.fill_round_rect(geom.close_btn, 6.0 * s, cbg, Some(cbd), None);
        c.draw_text(
            fonts,
            "×",
            geom.close_btn.x,
            geom.close_btn.y + geom.close_btn.h * 0.5,
            geom.close_btn.w,
            14.5 * s,
            cfg,
            true,
            None,
        );

        for row in &geom.rows {
            c.draw_text(
                fonts,
                row.label,
                pad,
                row.label_y + 15.0 * s,
                50.0 * s,
                12.0 * s,
                [156, 174, 200],
                false,
                None,
            );
            for &(r, hit, text, active) in &row.pills {
                let (bg, bd, fg) = button_colors(is_hov(hit), is_pre(hit), active, false);
                c.fill_round_rect(r, 7.0 * s, bg, Some(bd), None);
                c.draw_text(
                    fonts,
                    text,
                    r.x,
                    r.y + r.h * 0.5,
                    r.w,
                    12.0 * s,
                    fg,
                    true,
                    None,
                );
            }
        }

        for &(r, hit, label, active) in &geom.toggles {
            let (bg, bd, fg) = button_colors(is_hov(hit), is_pre(hit), active, false);
            c.fill_round_rect(r, 7.0 * s, bg, Some(bd), None);
            let txt = if active {
                format!("● {label}")
            } else {
                label.to_string()
            };
            c.draw_text(
                fonts,
                &txt,
                r.x,
                r.y + r.h * 0.5,
                r.w,
                11.5 * s,
                fg,
                true,
                None,
            );
        }

        for &(r, hit, label, primary) in &geom.actions {
            let (bg, bd, fg) = button_colors(is_hov(hit), is_pre(hit), primary, false);
            c.fill_round_rect(r, 8.0 * s, bg, Some(bd), None);
            c.draw_text(
                fonts,
                label,
                r.x,
                r.y + r.h * 0.5,
                r.w,
                11.8 * s,
                fg,
                true,
                None,
            );
        }
    }

    let rect = crate::clamp_viewport_to_target(
        layout.panel.x,
        layout.panel.y,
        tw as f32,
        th as f32,
        surf_w,
        surf_h,
    )?;
    Some((rect, tw, th, c.rgba))
}

pub(crate) struct PhonePanelOverlay {
    pipeline: wgpu::RenderPipeline,
    bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    cached_key: Option<(PhonePanelState, u32, u32)>,
    cached_tex: Option<((f32, f32, f32, f32), wgpu::Texture, wgpu::BindGroup)>,
}

impl PhonePanelOverlay {
    pub fn new(device: &wgpu::Device, surface_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("phone-panel-overlay"),
            source: wgpu::ShaderSource::Wgsl(OVERLAY_SHADER.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("phone-panel-bgl"),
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
            label: Some("phone-panel-pl"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("phone-panel-pipe"),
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
            label: Some("phone-panel-samp"),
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
        state: Option<&PhonePanelState>,
        surf_w: u32,
        surf_h: u32,
    ) -> Option<(f32, f32, f32, f32)> {
        let Some(state) = state else {
            self.cached_key = None;
            self.cached_tex = None;
            return None;
        };
        let key = (state.clone(), surf_w, surf_h);
        if self.cached_key.as_ref() != Some(&key) {
            self.cached_key = Some(key);
            let Some((rect, tw, th, rgba)) = rasterize_phone_panel(state, surf_w, surf_h) else {
                self.cached_tex = None;
                return None;
            };
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("phone-panel-tex"),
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
                label: Some("phone-panel-bg"),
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
            self.cached_tex = Some((rect, tex, bg));
        }
        self.cached_tex.as_ref().map(|(rect, _, _)| *rect)
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, rect: (f32, f32, f32, f32)) {
        let Some((_, _, bg)) = self.cached_tex.as_ref() else {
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

    fn sample_apps_state() -> PhonePanelState {
        PhonePanelState {
            mode: PhonePanelMode::Apps,
            scale_pct: 100,
            top_inset_px: 28,
            bottom_inset_px: 44,
            hovered: None,
            pressed: None,
            apps: vec![
                PhoneAppItem {
                    pkg: "com.tencent.mm".into(),
                    label: "微信".into(),
                    system: false,
                },
                PhoneAppItem {
                    pkg: "com.ss.android.ugc.aweme".into(),
                    label: "抖音".into(),
                    system: false,
                },
                PhoneAppItem {
                    pkg: "com.android.settings".into(),
                    label: "设置".into(),
                    system: true,
                },
            ],
            sessions: vec![PhoneVirtualSession {
                pkg: "com.tencent.mm".into(),
                label: "微信".into(),
                display_id: 2,
                port: 16891,
            }],
            query: String::new(),
            show_system: false,
            apps_loading: false,
            apps_error: None,
            launching_pkg: None,
            scroll_px: 0,
            dims: (1080, 2400),
            target_fps: 60,
            target_bitrate_mbps: 20,
            audio_mode_idx: 0,
            fit_mode: VideoFitMode::Contain,
            show_perf_hud: false,
            always_on_top: true,
            screen_off: false,
        }
    }

    #[test]
    fn apps_panel_filters_system_and_query_and_rasterizes_cleanly() {
        let mut st = sample_apps_state();
        assert_eq!(st.filtered_app_indices(), vec![0, 1]);
        st.show_system = true;
        assert_eq!(st.filtered_app_indices(), vec![0, 1, 2]);
        st.query = "微信".into();
        assert_eq!(st.filtered_app_indices(), vec![0]);

        let (rect, w, h, rgba) =
            rasterize_phone_panel(&st, 420, 900).expect("apps panel should rasterize");
        assert!(w >= 200 && h >= 200);
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
        // Clicking outside panel top returns None
        assert_eq!(st.hit_test((420, 900), 210.0, f64::from(rect.1 - 10.0)), None);
        // Clicking inside panel returns Some hit
        assert!(st
            .hit_test((420, 900), f64::from(rect.0 + 20.0), f64::from(rect.1 + 20.0))
            .is_some());
    }

    #[test]
    fn settings_panel_hit_tests_fps_and_android_settings_action() {
        let mut st = sample_apps_state();
        st.mode = PhonePanelMode::Settings;
        let layout = compute_layout(&st, 420, 900).expect("settings layout");
        let fps90 = layout
            .hits
            .iter()
            .find(|(_, h)| *h == PhonePanelHit::SetFps(90))
            .expect("90fps button");
        assert_eq!(
            st.hit_test(
                (420, 900),
                (layout.panel.x + fps90.0.x + 4.0) as f64,
                (layout.panel.y + fps90.0.y + 4.0) as f64
            ),
            Some(PhonePanelHit::SetFps(90))
        );
        let open_set = layout
            .hits
            .iter()
            .find(|(_, h)| *h == PhonePanelHit::OpenAndroidSettings)
            .expect("open android settings button");
        assert_eq!(
            st.hit_test(
                (420, 900),
                (layout.panel.x + open_set.0.x + 4.0) as f64,
                (layout.panel.y + open_set.0.y + 4.0) as f64
            ),
            Some(PhonePanelHit::OpenAndroidSettings)
        );
        let (_, w, h, rgba) =
            rasterize_phone_panel(&st, 420, 900).expect("settings panel should rasterize");
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
    }
}

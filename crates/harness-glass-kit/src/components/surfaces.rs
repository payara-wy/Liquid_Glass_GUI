//! 容器、模态与全屏转场家族组件（1:1 复刻 `liquidglass.onemorethink.dev/docs`）：
//! 7. `GlassCard` — 通用磨砂/彩色玻璃容器 + Weather / Schedule（双行反向滚动彩色胶囊跑马灯）+ Activity / Batteries / NowPlaying 主屏组件
//! 17. `GlassDialog` — 暗幕 Scrim + 原位中心缩放弹簧上浮（无位移错位）+ `alert` 窄模式 + `GlassDialogIcon` + 嵌入式 `GlassCheckbox` + 表单输入框 + 2/3 按钮 Apple HIG 堆叠页脚（同心 38px 外圆角）
//! 19. `GlassToaster` / `GlassToast` — 通知中心多条堆栈（收起叠牌 vs 展开列表 + Show less / Clear 玻璃顶栏）+ 6 种类型（Default/Success/Info/Warning/Error/Loading）+ 滑动消除 + `GlassGather` 页面引力倾斜涟漪
//! 20. `GlassDateReel` — `DateTime`/`Date`/`Time` 三模式 + 精确 20°/行 3D 圆柱投影 + 惯性滑行阻尼 + 年份/AM-PM 有限端橡皮筋超拉回弹 + 超界红字校验 + `minute_step`
//! 21. `GlassSweep` — `sweepPage` + `pullPage` 全三阶段转场（Gather 倾斜 → Strike & 四色折射波 → Release）+ 全部 6 套官方色板（Kit/Green/Ocean/Sunset/Candy/Mono）与自定义 4 色

use smithay_liquid_glass::{GlassStyle, SweepWaveParams};
use tiny_skia::{Color, GradientStop, Point};

use crate::canvas::{IconKind, KitPainter};
use crate::physics::{
    date_reel_overdrag, lerp, smoothstep, GlassGather, Spring1D, POP_SPRING,
};
use crate::theme::{rgba_from_rgb, ControlSize, GlassFrameBuilder, RectF};

use super::buttons::{ButtonVariant, GlassButton};
use super::controls::GlassCheckbox;

/// #7 `GlassCard` 预设内容样式（同时支持 `Custom` 通用玻璃卡片容器）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardPreset {
    Weather,
    Schedule,
    ActivityRing,
    Batteries,
    NowPlaying,
    Custom,
}

/// #7 `GlassCard` — 高曲率磨砂/彩色折射卡片（支持 `material`/`tint`/`blur`/`corner_radius`/`live` 移动背景）
#[derive(Debug, Clone)]
pub struct GlassCard {
    pub preset: CardPreset,
    pub rect: RectF,
    pub material: ButtonVariant,
    /// Clear 模式覆色度（`None` = 浅色 0.36 / 暗色 0.24；上游标准可设至 0.85/0.62）
    pub tint: Option<f32>,
    pub blur: f32,
    pub corner_radius: f32,
    pub live: bool,
    /// 背景彩色胶囊跑马灯滚动相位
    pub scroll_phase: f32,
}

impl GlassCard {
    pub fn new(preset: CardPreset, rect: RectF) -> Self {
        Self {
            preset,
            rect,
            material: ButtonVariant::Clear { tint: 0.30 },
            tint: None,
            blur: 1.5,
            corner_radius: 28.0,
            live: true,
            scroll_phase: 0.0,
        }
    }

    pub fn with_optics(mut self, tint: f32, blur: f32, corner_radius: f32) -> Self {
        self.tint = Some(tint.clamp(0.0, 1.0));
        self.blur = blur.max(0.0);
        self.corner_radius = corner_radius;
        self
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if self.live {
            self.scroll_phase += dt * 0.8;
            true
        } else {
            false
        }
    }

    /// 绘制上游 `/docs/card` 标志性的「双行反向滚动彩色胶囊跑马灯」底层背景（供卡片四边穹顶折射弯曲）
    pub fn paint_marquee_pills_underlay(
        frame: &mut GlassFrameBuilder,
        stage: RectF,
        phase: f32,
    ) {
        let colours = [
            Color::from_rgba8(10, 132, 255, 225),
            Color::from_rgba8(255, 107, 61, 225),
            Color::from_rgba8(48, 209, 88, 225),
            Color::from_rgba8(255, 55, 95, 225),
            Color::from_rgba8(255, 214, 10, 225),
            Color::from_rgba8(191, 90, 242, 225),
        ];
        let pill_w = 88.0;
        let pill_h = 40.0;
        let gap = 12.0;
        let stride = pill_w + gap;
        let mid_y = stage.y + stage.h * 0.5;

        for (row_idx, (y, dir, shift)) in [
            (mid_y - pill_h - 6.0, 1.0f32, 0usize),
            (mid_y + 6.0, -1.0f32, 3usize),
        ]
        .iter()
        .enumerate()
        {
            let offset = ((phase * 36.0 * dir) % stride + stride) % stride;
            let mut x = stage.x - stride + offset;
            let mut k = 0usize;
            while x < stage.x + stage.w + stride {
                let cx = x + pill_w * 0.5;
                // 边缘平滑淡入淡出
                let edge_l = ((cx - stage.x) / (stage.w * 0.14)).clamp(0.0, 1.0);
                let edge_r = ((stage.x + stage.w - cx) / (stage.w * 0.14)).clamp(0.0, 1.0);
                let fade = edge_l.min(edge_r);
                if fade > 0.05 {
                    let base = colours[(k + shift + row_idx) % colours.len()];
                    let col = Color::from_rgba8(
                        (base.red() * 255.0).round() as u8,
                        (base.green() * 255.0).round() as u8,
                        (base.blue() * 255.0).round() as u8,
                        ((base.alpha() * 255.0) * fade).round() as u8,
                    );
                    let clamped_x0 = x.max(stage.x);
                    let clamped_x1 = (x + pill_w).min(stage.x + stage.w);
                    if clamped_x1 > clamped_x0 + 4.0 {
                        KitPainter::fill_rounded_rect(
                            frame.underlay,
                            RectF::new(clamped_x0, *y, clamped_x1 - clamped_x0, pill_h),
                            pill_h * 0.5,
                            col,
                        );
                    }
                }
                x += stride;
                k += 1;
            }
        }
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let light = frame.palette.is_light();
        let r = self.rect;
        let dx = self.scroll_phase.sin() * 24.0;

        // 1. 仅 Weather / Schedule 自带经典色块；Widget / Custom 依赖外部彩底或跑马灯背景
        match self.preset {
            CardPreset::Weather => {
                KitPainter::fill_circle(
                    frame.underlay,
                    r.x + r.w - 44.0 + dx * 0.4,
                    r.y + 44.0,
                    38.0,
                    Color::from_rgba8(255, 134, 58, 228),
                );
                KitPainter::fill_circle(
                    frame.underlay,
                    r.x + 52.0 - dx * 0.4,
                    r.y + r.h - 46.0,
                    40.0,
                    Color::from_rgba8(38, 166, 255, 215),
                );
                KitPainter::fill_rounded_rect(
                    frame.underlay,
                    RectF::new(r.x + 4.0, r.y + r.h * 0.50, r.w - 8.0, 18.0),
                    9.0,
                    Color::from_rgba8(255, 206, 86, 170),
                );
            }
            CardPreset::Schedule => {
                KitPainter::fill_gradient_rounded_rect(
                    frame.underlay,
                    RectF::new(r.x - 16.0, r.y + 24.0, r.w + 32.0, 36.0),
                    18.0,
                    Point::from_xy(r.x, r.y),
                    Point::from_xy(r.x + r.w, r.y),
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(99, 102, 241, 215)),
                        GradientStop::new(0.55, Color::from_rgba8(236, 72, 153, 210)),
                        GradientStop::new(1.0, Color::from_rgba8(251, 146, 60, 215)),
                    ],
                );
                KitPainter::fill_circle(
                    frame.underlay,
                    r.x + r.w * 0.72 + dx,
                    r.y + r.h - 14.0,
                    50.0,
                    Color::from_rgba8(16, 185, 129, 210),
                );
            }
            CardPreset::ActivityRing
            | CardPreset::Batteries
            | CardPreset::NowPlaying
            | CardPreset::Custom => {}
        }

        // 2. 卡片液态玻璃本体（不随指针缩放；强边缘折射 + 柔和磨砂）
        let mut style = match self.material {
            ButtonVariant::Clear { .. } => GlassStyle::field_or_surface(
                self.corner_radius,
                frame.palette.clear_glass_tint(),
                self.tint.unwrap_or(if light { 0.30 } else { 0.22 }),
                self.blur,
                light,
            ),
            ButtonVariant::Tinted { rgb } => {
                let mut s = GlassStyle::crystal_tinted_button(r.h.min(r.w), rgb, 0.0);
                s.corner_radius = self.corner_radius;
                s.corner_radii = [self.corner_radius; 4];
                s
            }
        };
        style.blur_edge = 2.2;
        style.refraction_px = 26.0;
        style.dispersion = 0.14;
        style.inner_shading = 0.82;
        if frame.has_inner_layer() {
            style.inner_depth = 0.56;
        }
        frame.push_glass(r, style);

        // 3. 卡片图标/表环/专辑图入「玻璃夹层 (inner)」，文字保持在顶层清晰 overlay
        match self.preset {
            CardPreset::Weather => {
                KitPainter::draw_icon(
                    frame.icon_layer(),
                    IconKind::SunCloud,
                    r.x + 34.0,
                    r.y + 34.0,
                    26.0,
                    Color::from_rgba8(255, 255, 255, 245),
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "Istanbul",
                    r.x + 54.0,
                    r.y + 20.0,
                    r.w - 118.0,
                    15.0,
                    true,
                    frame.palette.ink_primary,
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "Cloudy · H:19° L:15°",
                    r.x + 54.0,
                    r.y + 39.0,
                    r.w - 108.0,
                    11.8,
                    false,
                    frame.palette.ink_secondary,
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "16°",
                    r.x + r.w - 60.0,
                    r.y + 18.0,
                    54.0,
                    28.0,
                    true,
                    frame.palette.ink_primary,
                );
                KitPainter::stroke_line(
                    frame.overlay,
                    r.x + 18.0,
                    r.y + 72.0,
                    r.x + r.w - 18.0,
                    r.y + 72.0,
                    1.0,
                    frame.palette.divider,
                );
                let slots = [("Now", "16°"), ("13:00", "18°"), ("14:00", "19°"), ("15:00", "17°")];
                let sw = (r.w - 36.0) / slots.len() as f32;
                for (i, (time, temp)) in slots.iter().enumerate() {
                    let sx = r.x + 18.0 + i as f32 * sw;
                    frame.painter.draw_text_centered(
                        frame.overlay,
                        time,
                        RectF::new(sx, r.y + 82.0, sw, 20.0),
                        11.0,
                        false,
                        frame.palette.ink_secondary,
                    );
                    frame.painter.draw_text_centered(
                        frame.overlay,
                        temp,
                        RectF::new(sx, r.y + 104.0, sw, 24.0),
                        14.0,
                        true,
                        frame.palette.ink_primary,
                    );
                }
            }
            CardPreset::Schedule => {
                frame.painter.draw_text_left(
                    frame.overlay,
                    "Wednesday",
                    r.x + 20.0,
                    r.y + 18.0,
                    r.w - 76.0,
                    14.5,
                    true,
                    frame.palette.ink_primary,
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "9",
                    r.x + r.w - 38.0,
                    r.y + 14.0,
                    30.0,
                    26.0,
                    true,
                    frame.palette.ink_primary,
                );
                let tasks = [
                    ("Design review", "10:00 · Studio", frame.palette.accent_blue),
                    ("Team standup", "14:30 · Room 4", frame.palette.accent_orange),
                ];
                for (i, (title, note, rgb)) in tasks.iter().enumerate() {
                    let ry = r.y + 62.0 + i as f32 * 40.0;
                    KitPainter::fill_rounded_rect(
                        frame.icon_layer(),
                        RectF::new(r.x + 20.0, ry, 4.0, 28.0),
                        2.0,
                        rgba_from_rgb(*rgb, 245),
                    );
                    frame.painter.draw_text_left(
                        frame.overlay,
                        title,
                        r.x + 32.0,
                        ry - 1.0,
                        r.w - 48.0,
                        13.0,
                        true,
                        frame.palette.ink_primary,
                    );
                    frame.painter.draw_text_left(
                        frame.overlay,
                        note,
                        r.x + 32.0,
                        ry + 15.0,
                        r.w - 48.0,
                        11.2,
                        false,
                        frame.palette.ink_secondary,
                    );
                }
            }
            CardPreset::ActivityRing => {
                let ring_cx = r.x + 42.0;
                let ring_cy = r.y + 42.0;
                let ring_r = 24.0;
                let pink = frame.palette.accent_pink;
                KitPainter::stroke_circle(
                    frame.icon_layer(),
                    ring_cx,
                    ring_cy,
                    ring_r,
                    6.5,
                    rgba_from_rgb(pink, 56),
                );
                KitPainter::stroke_arc(
                    frame.icon_layer(),
                    ring_cx,
                    ring_cy,
                    ring_r,
                    -std::f32::consts::FRAC_PI_2,
                    std::f32::consts::TAU * 0.70,
                    6.5,
                    rgba_from_rgb(pink, 245),
                );
                KitPainter::draw_icon(
                    frame.icon_layer(),
                    IconKind::Flame,
                    ring_cx,
                    ring_cy,
                    15.0,
                    rgba_from_rgb(pink, 245),
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "420 / 600",
                    r.x + 16.0,
                    r.y + r.h - 46.0,
                    r.w - 32.0,
                    18.5,
                    true,
                    frame.palette.ink_primary,
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "MOVE · KCAL",
                    r.x + 16.0,
                    r.y + r.h - 24.0,
                    r.w - 32.0,
                    10.5,
                    true,
                    rgba_from_rgb(pink, 240),
                );
            }
            CardPreset::Batteries => {
                let devices = [
                    (IconKind::Smartphone, "Phone", 82u32, frame.palette.accent_green),
                    (IconKind::Headphones, "Earbuds", 64, frame.palette.accent_green),
                    (IconKind::Watch, "Watch", 18, frame.palette.accent_pink),
                ];
                let step_h = (r.h - 28.0) / devices.len() as f32;
                for (i, (ic, name, pct, col)) in devices.iter().enumerate() {
                    let y = r.y + 14.0 + i as f32 * step_h;
                    let ink_p = frame.palette.ink_primary;
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        *ic,
                        r.x + 22.0,
                        y + 8.0,
                        12.5,
                        ink_p,
                    );
                    frame.painter.draw_text_left(
                        frame.overlay,
                        name,
                        r.x + 34.0,
                        y + 1.0,
                        r.w - 86.0,
                        11.8,
                        true,
                        frame.palette.ink_primary,
                    );
                    let ps = format!("{pct}%");
                    let pw = frame.painter.measure_text_width(&ps, 11.2, false);
                    frame.painter.draw_text_left(
                        frame.overlay,
                        &ps,
                        r.x + r.w - 16.0 - pw,
                        y + 1.0,
                        pw + 6.0,
                        11.2,
                        false,
                        frame.palette.ink_secondary,
                    );
                    let bar = RectF::new(r.x + 16.0, y + 20.0, r.w - 32.0, 5.0);
                    KitPainter::fill_rounded_rect(frame.overlay, bar, 2.5, frame.palette.track_bg);
                    KitPainter::fill_rounded_rect(
                        frame.overlay,
                        RectF::new(bar.x, bar.y, bar.w * (*pct as f32 / 100.0), bar.h),
                        2.5,
                        rgba_from_rgb(*col, 240),
                    );
                }
            }
            CardPreset::NowPlaying => {
                let art = RectF::new(r.x + 16.0, r.y + (r.h - 72.0) * 0.5, 72.0, 72.0);
                KitPainter::fill_gradient_rounded_rect(
                    frame.icon_layer(),
                    art,
                    16.0,
                    Point::from_xy(art.x, art.y),
                    Point::from_xy(art.x + art.w, art.y + art.h),
                    vec![
                        GradientStop::new(0.0, Color::from_rgba8(255, 55, 95, 245)),
                        GradientStop::new(1.0, Color::from_rgba8(94, 92, 230, 245)),
                    ],
                );
                KitPainter::fill_circle(
                    frame.icon_layer(),
                    art.x + 22.0,
                    art.y + 22.0,
                    14.0,
                    Color::from_rgba8(255, 214, 10, 240),
                );
                let tx = art.x + art.w + 16.0;
                let tw = r.w - (tx - r.x) - 18.0;
                frame.painter.draw_text_left(
                    frame.overlay,
                    "NOW PLAYING",
                    tx,
                    art.y + 2.0,
                    tw,
                    10.2,
                    true,
                    frame.palette.ink_secondary,
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "Slow Liquid",
                    tx,
                    art.y + 18.0,
                    tw,
                    15.5,
                    true,
                    frame.palette.ink_primary,
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    "Glasswork",
                    tx,
                    art.y + 38.0,
                    tw,
                    12.0,
                    false,
                    frame.palette.ink_secondary,
                );
                let bar = RectF::new(tx, art.y + 58.0, tw, 4.5);
                KitPainter::fill_rounded_rect(frame.overlay, bar, 2.2, frame.palette.track_bg);
                KitPainter::fill_rounded_rect(
                    frame.overlay,
                    RectF::new(bar.x, bar.y, bar.w * 0.38, bar.h),
                    2.2,
                    frame.palette.ink_primary,
                );
            }
            CardPreset::Custom => {}
        }
    }
}

/// #17 `GlassDialog` — 暗幕 Scrim + 原位中心缩放弹簧上浮（无位移错位）+ Apple HIG 2/3 按钮页脚、Alert 图标、内嵌复选框与表单输入
#[derive(Debug, Clone)]
pub struct GlassDialog {
    pub scrim_rect: RectF,
    pub modal_rect: RectF,
    pub title: String,
    pub body: String,
    pub cancel_label: String,
    pub confirm_label: String,
    /// 可选第三项危险动作（提供后自动切换为 Apple HIG 3 按钮纵向堆叠页脚：Primary 顶 / Destructive 中 / Cancel 底）
    pub secondary_destructive_label: Option<String>,
    /// Alert 对话框顶部居中图标（`GlassDialogIcon`）
    pub icon: Option<IconKind>,
    /// 可选内嵌 `"Don't ask again"` 玻璃复选框状态
    pub dont_ask_again: Option<bool>,
    /// 可选表单胶囊输入框 `(value, placeholder)`（如 Rename Board）
    pub form_input: Option<(String, String)>,
    pub alert: bool,
    pub destructive: bool,
    pub stack_buttons: bool,
    pub open: bool,
    pub open_spring: Spring1D,
}

impl GlassDialog {
    pub fn new(
        scrim_rect: RectF,
        modal_rect: RectF,
        title: impl Into<String>,
        body: impl Into<String>,
        cancel_label: impl Into<String>,
        confirm_label: impl Into<String>,
        open: bool,
    ) -> Self {
        Self {
            scrim_rect,
            modal_rect,
            title: title.into(),
            body: body.into(),
            cancel_label: cancel_label.into(),
            confirm_label: confirm_label.into(),
            secondary_destructive_label: None,
            icon: None,
            dont_ask_again: None,
            form_input: None,
            alert: false,
            destructive: false,
            stack_buttons: false,
            open,
            open_spring: Spring1D::new(if open { 1.0 } else { 0.0 }, POP_SPRING),
        }
    }

    pub fn with_icon(mut self, icon: IconKind) -> Self {
        self.icon = Some(icon);
        self.alert = true;
        self
    }

    pub fn with_dont_ask_again(mut self, checked: bool) -> Self {
        self.dont_ask_again = Some(checked);
        self
    }

    pub fn with_form_input(
        mut self,
        value: impl Into<String>,
        placeholder: impl Into<String>,
    ) -> Self {
        self.form_input = Some((value.into(), placeholder.into()));
        self
    }

    pub fn with_three_stacked_actions(mut self, destructive_mid: impl Into<String>) -> Self {
        self.secondary_destructive_label = Some(destructive_mid.into());
        self.stack_buttons = true;
        self.alert = true;
        self
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        self.open_spring.set_target(if open { 1.0 } else { 0.0 });
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.open_spring.step(dt)
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let p_raw = self.open_spring.value;
        let p = p_raw.clamp(0.0, 1.0);
        if p <= 0.01 {
            return;
        }
        let light = frame.palette.is_light();

        // 1. 暗幕 Scrim（绘于 Underlay）
        let scrim_a = (frame.palette.scrim.alpha() * 255.0 * p).round() as u8;
        let scrim_col = Color::from_rgba8(
            (frame.palette.scrim.red() * 255.0).round() as u8,
            (frame.palette.scrim.green() * 255.0).round() as u8,
            (frame.palette.scrim.blue() * 255.0).round() as u8,
            scrim_a,
        );
        KitPainter::fill_rounded_rect(frame.underlay, self.scrim_rect, 22.0, scrim_col);

        // 2. 上游原位中心缩放（无垂直滑动，保证模态玻璃折射背景与底层零错位！）+ Apple HIG 同心外圆角
        let scale = lerp(0.92, 1.0, p_raw.clamp(0.0, 1.06));
        let r = self.modal_rect.scaled_from_center(scale, scale);
        let btn_h: f32 = if self.stack_buttons { 34.0 } else { 38.0 };
        let outer_pad: f32 = 14.0;
        let outer_radius = (outer_pad + btn_h * 0.5).clamp(24.0, 38.0);

        let mut style = GlassStyle::field_or_surface(
            outer_radius,
            frame.palette.clear_glass_tint(),
            if light { 0.72 } else { 0.34 },
            2.6,
            light,
        );
        style.shadow_bleed_px = 38.0;
        style.shadow_alpha = if light { 0.24 } else { 0.38 };
        if self.icon.is_some() && frame.has_inner_layer() {
            style.inner_depth = 0.52;
        }
        frame.push_glass(r, style);

        // 3. 可选顶部 Alert 图标入「玻璃夹层 (inner)」，标题与正文留在顶层清晰 overlay
        let mut cur_y = r.y + 20.0;
        if let Some(ic) = self.icon {
            let ic_r = RectF::new(r.x + 22.0, cur_y, 30.0, 30.0);
            let accent = if self.destructive {
                frame.palette.accent_red
            } else {
                frame.palette.accent_blue
            };
            KitPainter::fill_rounded_rect(frame.icon_layer(), ic_r, 9.0, rgba_from_rgb(accent, 36));
            let (ix, iy) = ic_r.center();
            KitPainter::draw_icon(frame.icon_layer(), ic, ix, iy, 16.0, rgba_from_rgb(accent, 240));
            cur_y += 38.0;
        }

        frame.painter.draw_text_left(
            frame.overlay,
            &self.title,
            r.x + 22.0,
            cur_y,
            r.w - 44.0,
            16.5,
            true,
            frame.palette.ink_primary,
        );
        cur_y += 26.0;

        frame.painter.draw_text_left(
            frame.overlay,
            &self.body,
            r.x + 22.0,
            cur_y,
            r.w - 44.0,
            12.5,
            false,
            frame.palette.ink_secondary,
        );
        cur_y += 38.0;

        if let Some((val, placeholder)) = &self.form_input {
            let field_r = RectF::new(r.x + 16.0, cur_y, r.w - 32.0, 36.0);
            let bg = if light {
                Color::from_rgba8(15, 23, 42, 20)
            } else {
                Color::from_rgba8(255, 255, 255, 24)
            };
            KitPainter::fill_rounded_rect(frame.overlay, field_r, 18.0, bg);
            KitPainter::stroke_rounded_rect(
                frame.overlay,
                field_r,
                18.0,
                1.2,
                rgba_from_rgb(frame.palette.accent_blue, 165),
            );
            let txt = if val.is_empty() { placeholder } else { val };
            frame.painter.draw_text_left(
                frame.overlay,
                txt,
                field_r.x + 16.0,
                field_r.y + 9.0,
                field_r.w - 32.0,
                13.5,
                false,
                if val.is_empty() {
                    frame.palette.ink_muted
                } else {
                    frame.palette.ink_primary
                },
            );
            cur_y += 44.0;
        }

        if let Some(checked) = self.dont_ask_again {
            let cb = GlassCheckbox::new((r.x + 22.0, cur_y), ControlSize::Sm, "Don't ask again", checked);
            cb.render(frame);
        }

        // 4. Apple HIG 页脚：2 按钮等宽并排（Cancel 左、Primary 右），或 3 按钮纵向堆叠（Primary 顶、Destructive 中、Cancel 底）
        if self.stack_buttons || self.secondary_destructive_label.is_some() {
            let gap = 7.0;
            let count = if self.secondary_destructive_label.is_some() { 3 } else { 2 };
            let total_h = count as f32 * btn_h + (count - 1) as f32 * gap;
            let mut by = r.y + r.h - outer_pad - total_h;
            let bw = r.w - outer_pad * 2.0;

            let primary_rgb = if self.destructive && self.secondary_destructive_label.is_none() {
                frame.palette.accent_red
            } else {
                frame.palette.accent_blue
            };
            GlassButton::tinted(
                &self.confirm_label,
                RectF::new(r.x + outer_pad, by, bw, btn_h),
                ControlSize::Sm,
                primary_rgb,
            )
            .render(frame);
            by += btn_h + gap;

            if let Some(mid_dest) = &self.secondary_destructive_label {
                GlassButton::tinted(
                    mid_dest,
                    RectF::new(r.x + outer_pad, by, bw, btn_h),
                    ControlSize::Sm,
                    frame.palette.accent_red,
                )
                .render(frame);
                by += btn_h + gap;
            }

            GlassButton::clear(
                &self.cancel_label,
                RectF::new(r.x + outer_pad, by, bw, btn_h),
                ControlSize::Sm,
                if light { 0.50 } else { 0.20 },
            )
            .render(frame);
        } else {
            let gap = 10.0;
            let bw = (r.w - outer_pad * 2.0 - gap) * 0.5;
            let btn_y = r.y + r.h - btn_h - outer_pad;
            let cancel_rect = RectF::new(r.x + outer_pad, btn_y, bw, btn_h);
            let primary_rect = RectF::new(cancel_rect.x + bw + gap, btn_y, bw, btn_h);

            GlassButton::clear(
                &self.cancel_label,
                cancel_rect,
                ControlSize::Md,
                if light { 0.48 } else { 0.20 },
            )
            .render(frame);
            let primary_rgb = if self.destructive {
                frame.palette.accent_red
            } else {
                frame.palette.accent_blue
            };
            GlassButton::tinted(&self.confirm_label, primary_rect, ControlSize::Md, primary_rgb)
                .render(frame);
        }
    }
}

/// #19 `GlassToast` 6 种官方通知类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastKind {
    #[default]
    Default,
    Success,
    Info,
    Warning,
    Error,
    Loading,
}

/// #19 单条 `GlassToast`（兼容单条直接渲染，也可装入 `GlassToaster` 通知堆栈）
#[derive(Debug, Clone)]
pub struct GlassToast {
    pub rect: RectF,
    pub kind: ToastKind,
    pub message: String,
    pub description: String,
    pub action_label: String,
    pub cancel_label: String,
    /// 可选自定义发送者头像圆标 `(initials, rgb)`（如 Messages 示例）
    pub avatar: Option<(String, [f32; 3])>,
    pub visible: bool,
    pub swipe_dx: f32,
    pub spin_phase: f32,
    pub slide_spring: Spring1D,
}

impl GlassToast {
    pub fn new(
        rect: RectF,
        message: impl Into<String>,
        action_label: impl Into<String>,
        visible: bool,
    ) -> Self {
        Self {
            rect,
            kind: ToastKind::Success,
            message: message.into(),
            description: String::new(),
            action_label: action_label.into(),
            cancel_label: String::new(),
            avatar: None,
            visible,
            swipe_dx: 0.0,
            spin_phase: 0.0,
            slide_spring: Spring1D::new(if visible { 1.0 } else { 0.0 }, POP_SPRING),
        }
    }

    pub fn with_kind(mut self, kind: ToastKind) -> Self {
        self.kind = kind;
        self
    }

    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    pub fn with_avatar(mut self, initials: impl Into<String>, rgb: [f32; 3]) -> Self {
        self.avatar = Some((initials.into(), rgb));
        self
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.slide_spring.set_target(if visible { 1.0 } else { 0.0 });
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.spin_phase += dt * 5.4;
        self.slide_spring.step(dt) || self.kind == ToastKind::Loading
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        self.render_at(frame, self.rect, 1.0, 1.0);
    }

    fn render_at(&self, frame: &mut GlassFrameBuilder, base_rect: RectF, scale: f32, depth_vis: f32) {
        let p = self.slide_spring.value.clamp(0.0, 1.06);
        if p <= 0.02 || depth_vis <= 0.02 {
            return;
        }
        let light = frame.palette.is_light();
        let sc = lerp(0.84, 1.0, p) * scale;
        let mut r = base_rect.scaled_from_center(sc, sc);
        r.x += self.swipe_dx;

        let mut style = GlassStyle::field_or_surface(
            (r.h * 0.44).min(22.0),
            frame.palette.clear_glass_tint(),
            if light { 0.48 } else { 0.26 },
            2.2,
            light,
        );
        style.shadow_bleed_px = 26.0;
        style.shadow_alpha = if light { 0.16 } else { 0.28 };
        if frame.has_inner_layer() {
            style.inner_depth = 0.50;
        }
        frame.push_glass(r, style);

        let a = (p.clamp(0.0, 1.0) * depth_vis * 244.0).round() as u8;
        let cy = r.y + r.h * 0.5;
        let text_x;

        if let Some((initials, rgb)) = &self.avatar {
            KitPainter::fill_circle(
                frame.icon_layer(),
                r.x + 26.0,
                cy,
                14.0,
                rgba_from_rgb(*rgb, a),
            );
            let (painter, ipx) = frame.icon_painter();
            painter.draw_text_centered(
                ipx,
                initials,
                RectF::new(r.x + 12.0, cy - 10.0, 28.0, 20.0),
                11.0,
                true,
                Color::from_rgba8(255, 255, 255, a),
            );
            text_x = r.x + 48.0;
        } else {
            let palette = frame.palette;
            match self.kind {
                ToastKind::Default => {
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        IconKind::Bell,
                        r.x + 24.0,
                        cy,
                        14.0,
                        palette.ink_secondary,
                    );
                    text_x = r.x + 42.0;
                }
                ToastKind::Success => {
                    KitPainter::fill_circle(
                        frame.icon_layer(),
                        r.x + 24.0,
                        cy,
                        10.0,
                        rgba_from_rgb(palette.accent_green, a),
                    );
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        IconKind::Check,
                        r.x + 24.0,
                        cy,
                        10.5,
                        Color::from_rgba8(255, 255, 255, a),
                    );
                    text_x = r.x + 42.0;
                }
                ToastKind::Info => {
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        IconKind::Info,
                        r.x + 24.0,
                        cy,
                        16.0,
                        rgba_from_rgb(palette.accent_blue, a),
                    );
                    text_x = r.x + 42.0;
                }
                ToastKind::Warning => {
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        IconKind::Warning,
                        r.x + 24.0,
                        cy,
                        16.0,
                        rgba_from_rgb(palette.accent_orange, a),
                    );
                    text_x = r.x + 42.0;
                }
                ToastKind::Error => {
                    KitPainter::fill_circle(
                        frame.icon_layer(),
                        r.x + 24.0,
                        cy,
                        10.0,
                        rgba_from_rgb(palette.accent_red, a),
                    );
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        IconKind::CloseX,
                        r.x + 24.0,
                        cy,
                        9.5,
                        Color::from_rgba8(255, 255, 255, a),
                    );
                    text_x = r.x + 42.0;
                }
                ToastKind::Loading => {
                    KitPainter::stroke_arc(
                        frame.icon_layer(),
                        r.x + 24.0,
                        cy,
                        7.5,
                        self.spin_phase,
                        3.9,
                        2.0,
                        rgba_from_rgb(palette.accent_blue, a),
                    );
                    text_x = r.x + 42.0;
                }
            }
        }

        let action_w = if self.action_label.is_empty() { 0.0 } else { 64.0 };
        let max_tw = (r.x + r.w - text_x - action_w - 14.0).max(40.0);
        let ink = Color::from_rgba8(
            (frame.palette.ink_primary.red() * 255.0).round() as u8,
            (frame.palette.ink_primary.green() * 255.0).round() as u8,
            (frame.palette.ink_primary.blue() * 255.0).round() as u8,
            a,
        );
        let muted = Color::from_rgba8(
            (frame.palette.ink_secondary.red() * 255.0).round() as u8,
            (frame.palette.ink_secondary.green() * 255.0).round() as u8,
            (frame.palette.ink_secondary.blue() * 255.0).round() as u8,
            a,
        );

        if self.description.is_empty() {
            frame.painter.draw_text_left(
                frame.overlay,
                &self.message,
                text_x,
                r.y + (r.h - 15.0) * 0.5,
                max_tw,
                13.0,
                true,
                ink,
            );
        } else {
            frame.painter.draw_text_left(
                frame.overlay,
                &self.message,
                text_x,
                r.y + 8.0,
                max_tw,
                13.0,
                true,
                ink,
            );
            frame.painter.draw_text_left(
                frame.overlay,
                &self.description,
                text_x,
                r.y + 25.0,
                max_tw,
                11.2,
                false,
                muted,
            );
        }

        if !self.action_label.is_empty() && depth_vis > 0.7 {
            let act_r = RectF::new(
                r.x + r.w - action_w - 8.0,
                r.y + (r.h - 28.0) * 0.5,
                action_w,
                28.0,
            );
            GlassButton::clear(&self.action_label, act_r, ControlSize::Sm, 0.22).render(frame);
        }
    }
}

/// #19 `GlassToaster` — 完整通知中心堆栈（收起叠牌 peek 10px vs 展开列表 + Show less / Clear 顶栏 + 页面 `GlassGather` 引力倾斜涟漪）
#[derive(Debug, Clone)]
pub struct GlassToaster {
    pub anchor_rect: RectF,
    pub title: String,
    pub toasts: Vec<GlassToast>,
    pub max_visible: usize,
    pub expanded: bool,
    pub expand_spring: Spring1D,
    pub gather_enabled: bool,
    pub gather: GlassGather,
}

impl GlassToaster {
    pub fn new(anchor_rect: RectF, title: impl Into<String>, expanded: bool) -> Self {
        let (cx, cy) = anchor_rect.center();
        Self {
            anchor_rect,
            title: title.into(),
            toasts: Vec::new(),
            max_visible: 3,
            expanded,
            expand_spring: Spring1D::new(if expanded { 1.0 } else { 0.0 }, POP_SPRING),
            gather_enabled: true,
            gather: GlassGather::new([cx, cy]),
        }
    }

    pub fn push(&mut self, toast: GlassToast) {
        self.toasts.insert(0, toast);
        if self.gather_enabled {
            let (cx, cy) = self.anchor_rect.center();
            self.gather.trigger([cx, cy]);
        }
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
        self.expand_spring.set_target(if expanded { 1.0 } else { 0.0 });
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = self.expand_spring.step(dt) | self.gather.step(dt);
        for t in &mut self.toasts {
            moving |= t.step(dt);
        }
        moving
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        if self.gather_enabled && self.gather.active {
            frame.set_sweep(self.gather.to_wave_params());
        }
        if self.toasts.is_empty() {
            return;
        }
        let exp = self.expand_spring.value.clamp(0.0, 1.0);
        let light = frame.palette.is_light();
        let visible_count = self.toasts.len().min(self.max_visible);
        let card_h = self.anchor_rect.h;

        // 展开态顶栏：`title` + `Show less` + `Clear` 圆形/胶囊玻璃钮
        let mut list_top = self.anchor_rect.y;
        if exp > 0.25 && visible_count > 1 {
            let ha = (((exp - 0.25) / 0.75).clamp(0.0, 1.0) * 238.0).round() as u8;
            let ink = if light {
                Color::from_rgba8(18, 22, 28, ha)
            } else {
                Color::from_rgba8(244, 248, 255, ha)
            };
            if !self.title.is_empty() {
                frame.painter.draw_text_left(
                    frame.overlay,
                    &self.title,
                    self.anchor_rect.x + 6.0,
                    list_top + 4.0,
                    140.0,
                    13.0,
                    true,
                    ink,
                );
            }
            let clear_r = RectF::new(self.anchor_rect.x + self.anchor_rect.w - 56.0, list_top, 56.0, 24.0);
            let less_r = RectF::new(clear_r.x - 82.0, list_top, 76.0, 24.0);
            GlassButton::clear("Show less", less_r, ControlSize::Sm, if light { 0.34 } else { 0.18 })
                .render(frame);
            GlassButton::clear("Clear", clear_r, ControlSize::Sm, if light { 0.34 } else { 0.18 })
                .render(frame);
            list_top += 30.0 * exp;
        }

        // 从后往前绘制（最新一条 `i = 0` 在最前方）：
        // 收起态：后方条目仅露磨砂玻璃轮廓向下探出 11px（前景文字收起至展开时再淡入，避免透叠前排正文）
        for i in (0..visible_count).rev() {
            let depth = i as f32;
            let collapsed_y = list_top + depth * 11.0;
            let expanded_y = list_top + depth * (card_h + 8.0);
            let y = lerp(collapsed_y, expanded_y, exp);
            let scale = lerp(1.0 - depth * 0.055, 1.0, exp);
            let vis = if i == 0 { 1.0 } else { smoothstep(0.25, 0.85, exp) };
            let r = RectF::new(self.anchor_rect.x, y, self.anchor_rect.w, card_h);
            self.toasts[i].render_at(frame, r, scale, vis);
        }
    }
}

/// #20 `GlassDateReel` 模式（1:1 对齐 `mode: 'datetime' | 'date' | 'time'`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DateReelMode {
    #[default]
    DateTime,
    Date,
    Time,
}

/// #20 `GlassDateReel` — 精确 20°/行 3D 圆柱滚轮（`DateTime`/`Date`/`Time`、惯性滑行、有限端橡皮筋超拉、超界红字校验）
#[derive(Debug, Clone)]
pub struct GlassDateReel {
    pub rect: RectF,
    pub mode: DateReelMode,
    pub minute_step: u8,
    pub hour_cycle: u8,
    pub columns: Vec<Vec<String>>,
    /// 每列是否首尾循环（Month/Day/Hour/Minute = `true`；Year / AM-PM = `false` 有限端带橡皮筋回弹）
    pub loops: Vec<bool>,
    /// 每列当前连续浮点索引
    pub offsets: Vec<f32>,
    /// 每列角速度（行/秒，支持 flick 惯性滑行 + 落点校准）
    pub velocities: Vec<f32>,
    pub targets: Vec<usize>,
    /// `true` = 超出 `min`/`max` 或不可选日期，中央选中带文字转红
    pub out_of_range_invalid: bool,
    /// `true` = Vulkan 凸透镜折射水晶条；`false` = 上游平滑高亮带 + 锐利居中文字拷贝
    pub glass_lens_band: bool,
}

impl GlassDateReel {
    pub fn date_picker(rect: RectF) -> Self {
        Self::with_mode(rect, DateReelMode::Date, 5, 24)
    }

    pub fn with_mode(rect: RectF, mode: DateReelMode, minute_step: u8, hour_cycle: u8) -> Self {
        let months: Vec<String> = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();
        let days: Vec<String> = (1..=31).map(|d| format!("{d:02}")).collect();
        let years: Vec<String> = (2023..=2030).map(|y| format!("{y}")).collect();
        let step = minute_step.max(1);
        let minutes: Vec<String> = (0..60).step_by(step as usize).map(|m| format!("{m:02}")).collect();
        let hours: Vec<String> = if hour_cycle == 12 {
            (1..=12).map(|h| format!("{h:02}")).collect()
        } else {
            (0..24).map(|h| format!("{h:02}")).collect()
        };
        let ampm = vec!["AM".to_string(), "PM".to_string()];

        let (columns, loops, targets) = match mode {
            DateReelMode::Date => (vec![months, days, years], vec![true, true, false], vec![11, 8, 3]),
            DateReelMode::Time => {
                if hour_cycle == 12 {
                    (vec![hours, minutes, ampm], vec![true, true, false], vec![8, 0, 0])
                } else {
                    (vec![hours, minutes], vec![true, true], vec![9, 0])
                }
            }
            DateReelMode::DateTime => {
                if hour_cycle == 12 {
                    (
                        vec![months, days, years, hours, minutes, ampm],
                        vec![true, true, false, true, true, false],
                        vec![11, 8, 3, 8, 0, 0],
                    )
                } else {
                    (
                        vec![months, days, years, hours, minutes],
                        vec![true, true, false, true, true],
                        vec![11, 8, 3, 9, 0],
                    )
                }
            }
        };
        let offsets = targets.iter().map(|&t| t as f32).collect();
        let velocities = vec![0.0; columns.len()];
        Self {
            rect,
            mode,
            minute_step: step,
            hour_cycle,
            columns,
            loops,
            offsets,
            velocities,
            targets,
            out_of_range_invalid: false,
            glass_lens_band: true,
        }
    }

    /// 施加一次轻弹惯性初速度（行/秒）
    pub fn flick_column(&mut self, col: usize, velocity_rows_s: f32) {
        if let Some(v) = self.velocities.get_mut(col) {
            *v = velocity_rows_s;
        }
    }

    /// 令指定列平滑步进 `delta_rows` 行（点击滚轮上下半区或键盘上下键专用）
    pub fn step_column_by(&mut self, col: usize, delta_rows: isize) {
        if let (Some(items), Some(&does_loop), Some(tgt), Some(vel)) = (
            self.columns.get(col),
            self.loops.get(col),
            self.targets.get_mut(col),
            self.velocities.get_mut(col),
        ) {
            if items.is_empty() {
                return;
            }
            *vel = 0.0;
            let len = items.len() as isize;
            let next = *tgt as isize + delta_rows;
            *tgt = if does_loop {
                next.rem_euclid(len) as usize
            } else {
                next.clamp(0, len - 1) as usize
            };
        }
    }

    pub fn set_column_offset(&mut self, col: usize, offset: f32) {
        if let (Some(slot), Some(items), Some(&does_loop), Some(tgt)) = (
            self.offsets.get_mut(col),
            self.columns.get(col),
            self.loops.get(col),
            self.targets.get_mut(col),
        ) {
            if items.is_empty() {
                return;
            }
            let len_f = items.len() as f32;
            let max_i = items.len().saturating_sub(1) as f32;
            if does_loop {
                let norm = offset.rem_euclid(len_f);
                *slot = norm;
                *tgt = (norm.round() as isize).rem_euclid(items.len() as isize) as usize;
            } else {
                let clamped = date_reel_overdrag(offset, 0.0, max_i);
                *slot = clamped;
                *tgt = clamped.round().clamp(0.0, max_i) as usize;
            }
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for i in 0..self.columns.len() {
            let len = self.columns[i].len();
            if len == 0 {
                continue;
            }
            let len_f = len as f32;
            let max_i = len.saturating_sub(1) as f32;
            if self.velocities[i].abs() > 0.12 {
                self.offsets[i] += self.velocities[i] * dt;
                self.velocities[i] *= (-dt * 4.5).exp(); // 指数摩擦减速
                if self.loops[i] {
                    self.offsets[i] = self.offsets[i].rem_euclid(len_f);
                    self.targets[i] =
                        (self.offsets[i].round() as isize).rem_euclid(len as isize) as usize;
                } else {
                    self.offsets[i] = date_reel_overdrag(self.offsets[i], 0.0, max_i);
                    self.targets[i] = self.offsets[i].round().clamp(0.0, max_i) as usize;
                }
                moving = true;
            } else {
                self.velocities[i] = 0.0;
                let tgt = self.targets[i] as f32;
                let mut diff = tgt - self.offsets[i];
                if self.loops[i] {
                    if diff > len_f * 0.5 {
                        diff -= len_f;
                    } else if diff < -len_f * 0.5 {
                        diff += len_f;
                    }
                }
                if diff.abs() > 0.005 {
                    self.offsets[i] += diff * (1.0 - (-dt * 12.0).exp()); // 无超调临界落定
                    if self.loops[i] {
                        self.offsets[i] = self.offsets[i].rem_euclid(len_f);
                    }
                    moving = true;
                } else {
                    self.offsets[i] = tgt;
                }
            }
        }
        moving
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let light = frame.palette.is_light();
        let r = self.rect;
        let cy = r.y + r.h * 0.5;
        let drum_radius = r.h * 0.50;
        let lens_h = 40.0;
        // 严格对齐上游 `DATE_REEL`：每行旋转 20°（0.34906585 rad）
        let row_angle = 20.0_f32.to_radians();

        let housing_col = if light {
            Color::from_rgba8(255, 255, 255, 165)
        } else {
            Color::from_rgba8(24, 34, 52, 165)
        };
        KitPainter::fill_rounded_rect(frame.underlay, r, 24.0, housing_col);
        KitPainter::stroke_rounded_rect(frame.underlay, r, 24.0, 1.0, frame.palette.track_border);

        let band_rect = RectF::new(r.x + 12.0, cy - lens_h * 0.5, r.w - 24.0, lens_h);
        let band_rgb = if self.out_of_range_invalid {
            frame.palette.accent_red
        } else {
            frame.palette.accent_blue
        };
        KitPainter::fill_rounded_rect(
            frame.underlay,
            band_rect,
            lens_h * 0.5,
            rgba_from_rgb(band_rgb, if light { 26 } else { 42 }),
        );

        let col_count = self.columns.len().max(1);
        let pad_x = if col_count >= 5 { 26.0 } else { 20.0 };
        let col_w = (r.w - pad_x * 2.0) / col_count as f32;
        let clip = r.inset(8.0, 10.0);

        let base_font_sz = if col_count >= 5 { 14.5 } else { 16.5 };

        for (ci, items) in self.columns.iter().enumerate() {
            if items.is_empty() {
                continue;
            }
            let cx_col = r.x + pad_x + ci as f32 * col_w;
            let col_center_x = cx_col + col_w * 0.5;
            let off = self.offsets.get(ci).copied().unwrap_or(0.0);
            let does_loop = self.loops.get(ci).copied().unwrap_or(true);
            let center_idx = off.round() as isize;
            let len = items.len() as isize;

            for delta in -3..=3 {
                let raw_i = center_idx + delta;
                if !does_loop && (raw_i < 0 || raw_i >= len) {
                    continue;
                }
                let wrapped = ((raw_i % len) + len) % len;
                let label = &items[wrapped as usize];

                let rel = raw_i as f32 - off;
                let theta = rel * row_angle;
                let cos_t = theta.cos().max(0.0);
                if cos_t <= 0.15 {
                    continue;
                }
                let py = cy + theta.sin() * drum_radius;
                // 固定字号 + 固定字重，通过圆柱纵轴缩放 scale_y 实现 3D 透视，彻底根除横向 Hinting 抖动与粗细跳变！
                let scale_y = (0.50 + 0.50 * cos_t).clamp(0.45, 1.0);
                let center_mix = (1.0 - rel.abs() / 0.65).clamp(0.0, 1.0);
                let alpha = (lerp(cos_t.powf(2.0) * 215.0, 255.0, center_mix)).round() as u8;
                let ink = if self.out_of_range_invalid && center_mix > 0.35 {
                    rgba_from_rgb(frame.palette.accent_red, alpha)
                } else if light {
                    let r_ch = lerp(82.0, 14.0, center_mix).round() as u8;
                    let g_ch = lerp(92.0, 18.0, center_mix).round() as u8;
                    let b_ch = lerp(108.0, 26.0, center_mix).round() as u8;
                    Color::from_rgba8(r_ch, g_ch, b_ch, alpha)
                } else {
                    let r_ch = lerp(168.0, 248.0, center_mix).round() as u8;
                    let g_ch = lerp(184.0, 252.0, center_mix).round() as u8;
                    let b_ch = lerp(206.0, 255.0, center_mix).round() as u8;
                    Color::from_rgba8(r_ch, g_ch, b_ch, alpha)
                };

                frame.painter.draw_text_drum_row(
                    frame.underlay,
                    label,
                    col_center_x,
                    py,
                    base_font_sz,
                    true,
                    scale_y,
                    ink,
                    clip,
                );
            }
        }

        if self.glass_lens_band {
            let mut lens = GlassStyle::crystal_clear_button(
                lens_h,
                frame.palette.clear_glass_tint(),
                0.02,
                0.0,
            );
            lens.blur_lod = 0.0;
            lens.blur_edge = 0.0;
            lens.refraction_px = 6.5;
            lens.bevel_ratio = 0.22;
            lens.magnification = 0.0;
            lens.dispersion = 0.10;
            lens.inner_shading = 0.50;
            lens.shadow_bleed_px = 18.0;
            lens.shadow_alpha = 0.11;
            frame.push_glass(band_rect, lens);
        }
    }
}

/// #21 `GlassSweep` 五向波源
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepOrigin {
    Top,
    Bottom,
    Left,
    Right,
    Center,
}

impl SweepOrigin {
    pub fn mode_id(self) -> u32 {
        match self {
            Self::Top => 0,
            Self::Bottom => 1,
            Self::Left => 2,
            Self::Right => 3,
            Self::Center => 4,
        }
    }
}

/// #21 `GlassSweep` 全部 6 套官方色板（对齐 `/docs/sweep` `SETS`：Kit / Green / Ocean / Sunset / Candy / Mono）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepPalettePreset {
    /// 官方默认 `Kit`（Cyan → Blue → Indigo → Purple）
    GlacierCyan,
    Green,
    Ocean,
    SunsetCoral,
    AuroraViolet,
    EmeraldMint,
    Candy,
    Mono,
}

impl SweepPalettePreset {
    /// 暗色表面四色波（deep -> vivid -> light -> pale）
    pub fn colors(self) -> [[f32; 4]; 4] {
        match self {
            Self::GlacierCyan => [
                [0.07, 0.22, 0.78, 0.0],
                [0.10, 0.56, 0.98, 1.0],
                [0.42, 0.86, 1.00, 1.0],
                [0.94, 0.99, 1.00, 1.0],
            ],
            Self::Green => [
                [0.05, 0.30, 0.12, 0.0],
                [0.25, 0.68, 0.16, 1.0],
                [0.53, 0.83, 0.29, 1.0],
                [0.89, 0.96, 0.86, 1.0],
            ],
            Self::Ocean => [
                [0.09, 0.78, 1.00, 0.0],
                [0.18, 0.42, 1.00, 1.0],
                [0.36, 0.24, 1.00, 1.0],
                [0.10, 0.88, 0.77, 1.0],
            ],
            Self::SunsetCoral => [
                [1.00, 0.76, 0.20, 0.0],
                [1.00, 0.48, 0.18, 1.0],
                [1.00, 0.24, 0.43, 1.0],
                [0.71, 0.36, 1.00, 1.0],
            ],
            Self::AuroraViolet => [
                [0.24, 0.10, 0.68, 0.0],
                [0.56, 0.24, 0.96, 1.0],
                [0.86, 0.48, 1.00, 1.0],
                [0.98, 0.92, 1.00, 1.0],
            ],
            Self::EmeraldMint => [
                [0.04, 0.42, 0.32, 0.0],
                [0.08, 0.74, 0.48, 1.0],
                [0.45, 0.94, 0.76, 1.0],
                [0.92, 1.00, 0.96, 1.0],
            ],
            Self::Candy => [
                [1.00, 0.35, 0.78, 0.0],
                [1.00, 0.76, 0.20, 1.0],
                [0.19, 0.84, 1.00, 1.0],
                [0.54, 0.36, 1.00, 1.0],
            ],
            Self::Mono => [
                [0.94, 0.94, 0.96, 0.0],
                [0.73, 0.74, 0.78, 1.0],
                [0.94, 0.94, 0.96, 1.0],
                [0.56, 0.58, 0.64, 1.0],
            ],
        }
    }

    /// 亮色表面专属色板（对齐 v3.4.9 `LIGHT_PALETTES`：去除发奶白的浅色高光，Mono 改中灰）
    pub fn light_colors(self) -> [[f32; 4]; 4] {
        match self {
            Self::GlacierCyan => [
                [0.12, 0.28, 0.84, 0.0],
                [0.24, 0.56, 0.98, 1.0],
                [0.16, 0.74, 0.88, 1.0],
                [0.28, 0.62, 0.98, 1.0],
            ],
            Self::Green => [
                [0.00, 0.58, 0.28, 0.0],
                [0.16, 0.62, 0.24, 1.0],
                [0.21, 0.73, 0.00, 1.0],
                [0.24, 0.78, 0.47, 1.0],
            ],
            Self::Ocean => [
                [0.08, 0.31, 0.78, 0.0],
                [0.16, 0.47, 1.00, 1.0],
                [0.00, 0.55, 0.86, 1.0],
                [0.24, 0.59, 1.00, 1.0],
            ],
            Self::SunsetCoral => [
                [0.78, 0.24, 0.63, 0.0],
                [0.94, 0.27, 0.35, 1.0],
                [1.00, 0.55, 0.24, 1.0],
                [0.94, 0.59, 0.16, 1.0],
            ],
            Self::AuroraViolet => [
                [0.32, 0.14, 0.72, 0.0],
                [0.47, 0.43, 1.00, 1.0],
                [0.71, 0.16, 0.90, 1.0],
                [0.92, 0.35, 0.59, 1.0],
            ],
            Self::EmeraldMint => [
                [0.00, 0.52, 0.36, 0.0],
                [0.00, 0.68, 0.46, 1.0],
                [0.22, 0.78, 0.54, 1.0],
                [0.14, 0.72, 0.84, 1.0],
            ],
            Self::Candy => [
                [0.92, 0.35, 0.59, 0.0],
                [1.00, 0.73, 0.00, 1.0],
                [0.16, 0.75, 0.86, 1.0],
                [0.47, 0.43, 1.00, 1.0],
            ],
            Self::Mono => [
                [0.41, 0.43, 0.46, 0.0],
                [0.47, 0.49, 0.53, 1.0],
                [0.59, 0.60, 0.64, 1.0],
                [0.69, 0.70, 0.73, 1.0],
            ],
        }
    }

    /// 映射至 `wave_sweep.frag` / `wave_particles.vert` 内置 7 色调色板 ID（`0`=自定义4色, `1`=colorful, `2`=green, `3`=ocean, `4`=sunset, `5`=mono）
    pub fn palette_id(self) -> u8 {
        match self {
            Self::Candy => 1,
            Self::Green => 2,
            Self::Ocean => 3,
            Self::SunsetCoral => 4,
            Self::Mono => 5,
            Self::GlacierCyan | Self::AuroraViolet | Self::EmeraldMint => 0,
        }
    }
}

/// #21 `GlassSweep` 生命周期（对齐 v3.4.9–3.4.10 Distortion Waves：`Gather` 边/环发波前聚拢 + `PullLean` 拖拽倾页 + `Run` 7 色双缘动态微粒横扫）
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SweepPhase {
    Idle,
    /// 发波前聚拢（v3.4.9–3.4.10：整边 0.50s / 中心环 0.25s 先内收聚光再离岸发波）
    Gather { lean: f32 },
    /// `pullPage(slider)` 拖拽期间持续页面引力倾斜（Mode 5）
    PullLean { lean: f32 },
    /// 波前横扫全屏（7 色双缘折射波 + 64/89 动态微粒 + 可选旧帧→新帧 Theme Turn 双内容溶解）
    Run,
}

#[derive(Debug, Clone)]
pub struct GlassSweep {
    pub active: bool,
    pub phase: SweepPhase,
    pub origin: SweepOrigin,
    pub origin_px: [f32; 2],
    pub progress: f32,
    pub duration_sec: f32,
    pub gather_duration_sec: f32,
    pub dusk: f32,
    pub palette: SweepPalettePreset,
    pub custom_colors: Option<[[f32; 4]; 4]>,
    /// 亮色表面模式覆盖（`None` 时在 `render(frame)` 自动随 `frame.palette.is_light()` 判定）
    pub light_surface: Option<bool>,
    /// 启用 64 边缘 / 89 中心环形动态微粒系统（`SWEEP_FLAG_PARTICLES`）
    pub particles: bool,
    /// 下一帧提交时捕获旧帧快照至 `uPrevFrame`（一次性标志，推进一帧后自动清零）
    pub capture_prev_next_frame: bool,
    /// 双内容波浪翻面溶解模式（`SWEEP_FLAG_DISSOLVE_PREV`：波前旧主题、波后新主题，播完自动归零）
    pub dissolve_prev: bool,
}

impl GlassSweep {
    pub fn new(origin: SweepOrigin, origin_px: [f32; 2], palette: SweepPalettePreset) -> Self {
        let gather_duration_sec = match origin {
            SweepOrigin::Center => 0.25, // v3.4.10: 中心环发波前 0.25s 轻聚拢
            _ => 0.50,                   // v3.4.9: 整边发波前 0.50s 沿整边聚拢
        };
        Self {
            active: false,
            phase: SweepPhase::Idle,
            origin,
            origin_px,
            progress: 0.0,
            duration_sec: 1.15,
            gather_duration_sec,
            dusk: 0.0,
            palette,
            custom_colors: None,
            light_surface: None,
            particles: true,
            capture_prev_next_frame: false,
            dissolve_prev: false,
        }
    }

    pub fn with_light_surface(mut self, light: bool) -> Self {
        self.light_surface = Some(light);
        self
    }

    /// 对应 `pullPage(slider)`：拖拽滑块时让页面持续向波源方向倾斜（Mode 5）
    pub fn set_pull_lean(&mut self, origin_px: [f32; 2], lean: f32) {
        self.origin_px = origin_px;
        let l = lean.clamp(0.0, 1.4);
        if l > 0.01 {
            self.active = true;
            self.phase = SweepPhase::PullLean { lean: l };
            self.progress = 0.0;
        } else {
            self.active = false;
            self.phase = SweepPhase::Idle;
        }
    }

    pub fn trigger(&mut self, origin: SweepOrigin, origin_px: [f32; 2]) {
        self.origin = origin;
        self.origin_px = origin_px;
        self.progress = 0.0;
        self.phase = SweepPhase::Run;
        self.dissolve_prev = false;
        self.capture_prev_next_frame = false;
        self.active = true;
    }

    /// 完整 v3.4.9–3.4.10 `sweepPage`（整边 0.50s / 中心环 0.25s 先聚拢再释放 7 色微粒波横扫）
    pub fn trigger_with_gather(&mut self, origin: SweepOrigin, origin_px: [f32; 2]) {
        self.origin = origin;
        self.origin_px = origin_px;
        self.gather_duration_sec = match origin {
            SweepOrigin::Center => 0.25,
            _ => 0.50,
        };
        self.progress = 0.0;
        self.phase = SweepPhase::Gather { lean: 0.01 };
        self.dissolve_prev = false;
        self.capture_prev_next_frame = false;
        self.active = true;
    }

    /// 触发 1:1 Theme Turn 双内容波浪翻面转场（对齐 `glass-sweep.ts:71-79, 1266`）：
    /// 1) 下一帧捕获旧主题完整画面至 `uPrevFrame`；
    /// 2) 0.25s 向主题按钮聚拢并伴随远处压暗 `dusk = 0.09`；
    /// 3) 89 枚微粒中心折射波扫过全屏，波前保持旧主题、波后实时露出新主题。
    pub fn trigger_theme_turn(&mut self, origin_px: [f32; 2], target_light: bool) {
        self.origin = SweepOrigin::Center;
        self.origin_px = origin_px;
        self.gather_duration_sec = 0.25;
        self.duration_sec = 1.05;
        self.dusk = crate::physics::gather_constants::THEME_TURN_DUSK;
        self.light_surface = Some(target_light);
        self.particles = true;
        self.capture_prev_next_frame = true;
        self.dissolve_prev = true;
        self.progress = 0.0;
        self.phase = SweepPhase::Gather { lean: 0.01 };
        self.active = true;
    }

    /// 在客户端将旧帧提交给合成器捕获后调用，清除一次性捕获位（避免后续新主题帧覆写快照）
    pub fn consume_capture_flag(&mut self) {
        self.capture_prev_next_frame = false;
    }

    pub fn set_static_progress(&mut self, progress: f32) {
        self.progress = progress.clamp(0.0, 1.0);
        self.active = self.progress > 0.001 && self.progress < 0.999;
        self.phase = if self.active {
            SweepPhase::Run
        } else {
            SweepPhase::Idle
        };
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if !self.active {
            return false;
        }
        match self.phase {
            SweepPhase::Idle => false,
            SweepPhase::PullLean { .. } => true,
            SweepPhase::Gather { lean } => {
                let next = lean + dt / self.gather_duration_sec.max(0.05);
                if next >= 1.0 {
                    self.phase = SweepPhase::Run;
                    self.progress = 0.0;
                } else {
                    self.phase = SweepPhase::Gather { lean: next };
                }
                true
            }
            SweepPhase::Run => {
                self.progress += dt / self.duration_sec.max(0.1);
                if self.progress >= 1.0 {
                    self.progress = 1.0;
                    self.active = false;
                    self.phase = SweepPhase::Idle;
                    self.dissolve_prev = false;
                    self.capture_prev_next_frame = false;
                    self.dusk = 0.0;
                    return false;
                }
                true
            }
        }
    }

    pub fn to_params_for_surface(&self, light_surface: bool) -> SweepWaveParams {
        let is_light = self.light_surface.unwrap_or(light_surface);
        let palette_id = if self.custom_colors.is_some() {
            0
        } else {
            self.palette.palette_id()
        };
        let mut cols = self.custom_colors.unwrap_or_else(|| {
            if is_light {
                self.palette.light_colors()
            } else {
                self.palette.colors()
            }
        });
        cols[0][3] = self.dusk;
        match self.phase {
            SweepPhase::PullLean { lean } => SweepWaveParams {
                active: self.active,
                origin_mode: 5,
                origin_px: self.origin_px,
                progress: 0.0,
                lean: smoothstep(0.0, 1.0, lean),
                colors: [[0.0, 0.0, 0.0, self.dusk], [0.0; 4], [0.0; 4], [1.0; 4]],
            }
            .with_light_surface(is_light),
            SweepPhase::Gather { lean } => SweepWaveParams {
                active: self.active,
                // 保持真实起边/中心模式（0..=4），由 wave_sweep.frag 绘制发波前整边/环形聚光（v3.4.9–3.4.10）
                origin_mode: self.origin.mode_id(),
                origin_px: self.origin_px,
                progress: 0.0,
                lean: smoothstep(0.0, 1.0, lean),
                colors: cols,
            }
            .with_light_surface(is_light)
            .with_palette_id(palette_id)
            .with_particles(self.particles)
            .with_capture_prev(self.capture_prev_next_frame)
            .with_dissolve_prev(self.dissolve_prev),
            SweepPhase::Run | SweepPhase::Idle => {
                let lean = (self.progress * std::f32::consts::PI).sin().clamp(0.0, 1.0);
                SweepWaveParams {
                    active: self.active,
                    origin_mode: self.origin.mode_id(),
                    origin_px: self.origin_px,
                    progress: self.progress,
                    lean,
                    colors: cols,
                }
                .with_light_surface(is_light)
                .with_palette_id(palette_id)
                .with_particles(self.particles)
                .with_capture_prev(self.capture_prev_next_frame)
                .with_dissolve_prev(self.dissolve_prev)
            }
        }
    }

    pub fn to_params(&self) -> SweepWaveParams {
        self.to_params_for_surface(self.light_surface.unwrap_or(false))
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        if self.active {
            frame.set_sweep(self.to_params_for_surface(frame.palette.is_light()));
        }
    }
}

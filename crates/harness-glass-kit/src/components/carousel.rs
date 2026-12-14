//! #23 `GlassCarousel`（水平/垂直液态玻璃轮播，对齐 `bilalgursen/liquid-glass` v3.4.0–3.4.18）
//!
//! 完整实现上游最新 Carousel 的全部核心算法：
//! - `CAROUSEL.glide`（`5 rad/s` 临界阻尼滑行弹簧，对齐 HorizonX Glass Edge Slider）；
//! - 邻片缩放与暗化（`scale = 0.88`, `dim = 0.55`），居中片 100% 锐利高亮；
//! - `bend` 端缘厚玻璃折射（复用 Vulkan 1.3 `GlassMaterial::Bezel` Glisse 光学 + 7-Tap 连续色散，
//!   在横向左右端 / 纵向首尾端呈现真实折射厚玻璃）；
//! - `fade` 可选四层渐进端缘淡出（默认 `false`，与 v3.4.16 一致）；
//! - `CAROUSEL.arrive` 一体抵达 + `BUD` 弹簧出芽控制条（播放键先与圆点胶囊合体从下方升起，
//!   抵达后以 SDF 融液水滴形态从胶囊端部出芽分离）；
//! - 完整交互：前后箭头、圆点点击、点击邻片居中、拖拽 + `rubber_band` 端界回弹、播放/暂停自动轮播进度条。

use smithay_liquid_glass::{GlassDroplet, GlassStyle};
use tiny_skia::{Color, GradientStop, Point};

use crate::canvas::{IconKind, KitPainter};
use crate::physics::{
    lerp, rubber_band, smoothstep, Spring1D, BUD_OUT_SPRING, CAROUSEL_ARRIVE_SPRING,
    CAROUSEL_GLIDE_SPRING, PRESS_SPRING,
};
use crate::theme::{rgba_from_rgb, GlassFrameBuilder, Orientation, RectF};

/// 上游 `CAROUSEL` 精确参数（`glass-carousel.tsx` v3.4.18）
pub mod carousel_constants {
    pub const NEIGHBOR_SCALE: f32 = 0.88;
    pub const NEIGHBOR_DIM: f32 = 0.55;
    pub const DOT_PX: f32 = 8.0;
    pub const BAR_PX: f32 = 24.0;
    pub const ARRIVE_RISE_PX: f32 = 40.0;
    pub const ARRIVE_BUD_PART: f32 = 0.15;
    pub const BEND_PUSH: f32 = 2.0;
    pub const BEND_SWELL: f32 = 0.095;
    pub const BEND_SPLIT: f32 = 1.255;
    pub const AUTO_INTERVAL_SEC: f32 = 4.5;
}

/// 轮播单张卡片数据
#[derive(Debug, Clone)]
pub struct CarouselSlide {
    pub title: String,
    pub subtitle: String,
    pub tag: String,
    pub accent_rgb: [f32; 3],
    pub accent_secondary: [f32; 3],
}

/// Carousel 交互命中区域
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarouselHit {
    Prev,
    Next,
    PlayToggle,
    Dot(usize),
    Slide(usize),
    Track,
}

/// #23 `GlassCarousel` — 支持水平/垂直方向、5 rad/s 临界阻尼滑行、Bezel 端缘厚玻璃与出芽控制条
#[derive(Debug, Clone)]
pub struct GlassCarousel {
    pub rect: RectF,
    pub orientation: Orientation,
    pub slides: Vec<CarouselSlide>,
    pub selected: usize,
    /// `CAROUSEL.glide`（`ω = 5.0, ζ = 1.0` 临界阻尼滑行位置，以卡片索引为单位）
    pub glide_pos: Spring1D,
    /// 拖拽期间覆盖位置（`Some` 时实时跟随指针并带 `rubber_band` 越界阻尼）
    pub drag_pos: Option<f32>,
    /// 端缘厚折射玻璃（`bend`：使用 Vulkan `GlassMaterial::Bezel` + 7-Tap 连续色散）
    pub bend: bool,
    /// 端缘四层渐进淡出（默认 `false`，与 v3.4.16 一致）
    pub fade: bool,
    /// 自动轮播开关与当前倒计时进度 `0.0..=1.0`
    pub playing: bool,
    pub interval_sec: f32,
    pub elapsed_in_slide: f32,
    /// `CAROUSEL.arrive` 首次升起弹簧（`0 -> 1`）与播放键 `BUD` 出芽弹簧（`0 -> 1`）
    pub arrive_spring: Spring1D,
    pub bud_spring: Spring1D,
    pub prev_press: Spring1D,
    pub next_press: Spring1D,
    pub play_press: Spring1D,
}

impl GlassCarousel {
    pub fn new(rect: RectF, slides: Vec<CarouselSlide>) -> Self {
        Self {
            rect,
            orientation: Orientation::Horizontal,
            slides,
            selected: 0,
            glide_pos: Spring1D::new(0.0, CAROUSEL_GLIDE_SPRING),
            drag_pos: None,
            bend: true,
            fade: false,
            playing: false,
            interval_sec: carousel_constants::AUTO_INTERVAL_SEC,
            elapsed_in_slide: 0.0,
            arrive_spring: Spring1D::new(1.0, CAROUSEL_ARRIVE_SPRING),
            bud_spring: Spring1D::new(1.0, BUD_OUT_SPRING),
            prev_press: Spring1D::new(0.0, PRESS_SPRING),
            next_press: Spring1D::new(0.0, PRESS_SPRING),
            play_press: Spring1D::new(0.0, PRESS_SPRING),
        }
    }

    pub fn with_orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    pub fn with_bend(mut self, bend: bool) -> Self {
        self.bend = bend;
        self
    }

    pub fn with_fade(mut self, fade: bool) -> Self {
        self.fade = fade;
        self
    }

    pub fn with_playing(mut self, playing: bool) -> Self {
        self.playing = playing;
        self
    }

    /// 重播 `CAROUSEL.arrive` 一体升起 + 播放键出芽动画
    pub fn trigger_arrive(&mut self) {
        self.arrive_spring.snap(0.0);
        self.arrive_spring.set_target(1.0);
        self.bud_spring.snap(0.0);
        self.bud_spring.set_target(0.0);
    }

    pub fn select(&mut self, idx: usize) {
        if self.slides.is_empty() {
            return;
        }
        let target = idx.min(self.slides.len() - 1);
        self.selected = target;
        self.drag_pos = None;
        self.glide_pos.set_target(target as f32);
        self.elapsed_in_slide = 0.0;
    }

    pub fn next(&mut self) {
        if self.slides.is_empty() {
            return;
        }
        let next_idx = (self.selected + 1) % self.slides.len();
        self.select(next_idx);
    }

    pub fn prev(&mut self) {
        if self.slides.is_empty() {
            return;
        }
        let prev_idx = if self.selected == 0 {
            self.slides.len() - 1
        } else {
            self.selected - 1
        };
        self.select(prev_idx);
    }

    pub fn toggle_playing(&mut self) {
        self.playing = !self.playing;
        self.elapsed_in_slide = 0.0;
    }

    /// 拖拽位移（px -> 卡片索引），超过首尾自动套用标准 iOS `rubber_band` 阻尼
    pub fn drag_by_pixels(&mut self, start_pos: f32, delta_px: f32) {
        if self.slides.is_empty() {
            return;
        }
        let stride = self.slide_stride().max(40.0);
        let raw = start_pos - delta_px / stride;
        let last = (self.slides.len() - 1) as f32;
        let damped = if raw < 0.0 {
            -rubber_band(-raw, 0.45, 0.55)
        } else if raw > last {
            last + rubber_band(raw - last, 0.45, 0.55)
        } else {
            raw
        };
        self.drag_pos = Some(damped);
        self.glide_pos.snap(damped);
    }

    pub fn end_drag(&mut self) {
        if let Some(pos) = self.drag_pos.take() {
            let max_i = self.slides.len().saturating_sub(1);
            let snapped = (pos.round().max(0.0) as usize).min(max_i);
            self.select(snapped);
        }
    }

    pub fn current_visual_pos(&self) -> f32 {
        self.drag_pos.unwrap_or(self.glide_pos.value)
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        let mut moving = false;
        if self.drag_pos.is_none() {
            moving |= self.glide_pos.step(dt);
        }
        let arrive_m = self.arrive_spring.step(dt);
        moving |= arrive_m;
        // 对齐 CAROUSEL.arrive.part = 0.15：主体升至剩余 15% 时释放播放键出芽弹簧
        if self.arrive_spring.value >= (1.0 - carousel_constants::ARRIVE_BUD_PART) {
            self.bud_spring.set_target(1.0);
        }
        moving |= self.bud_spring.step(dt);
        moving |= self.prev_press.step(dt);
        moving |= self.next_press.step(dt);
        moving |= self.play_press.step(dt);

        if self.playing && self.drag_pos.is_none() && self.slides.len() > 1 {
            self.elapsed_in_slide += dt;
            if self.elapsed_in_slide >= self.interval_sec.max(0.5) {
                self.elapsed_in_slide = 0.0;
                self.next();
            }
            moving = true;
        }
        moving
    }

    /// 返回 `(视窗矩形, 控制条区域矩形)`
    pub fn regions(&self) -> (RectF, RectF) {
        match self.orientation {
            Orientation::Horizontal => {
                let ctrl_h = 36.0;
                let gap = 10.0;
                let win_h = (self.rect.h - ctrl_h - gap).max(72.0);
                (
                    RectF::new(self.rect.x, self.rect.y, self.rect.w, win_h),
                    RectF::new(self.rect.x, self.rect.y + win_h + gap, self.rect.w, ctrl_h),
                )
            }
            Orientation::Vertical => {
                let ctrl_w = 42.0;
                let gap = 10.0;
                let win_w = (self.rect.w - ctrl_w - gap).max(120.0);
                (
                    RectF::new(self.rect.x, self.rect.y, win_w, self.rect.h),
                    RectF::new(self.rect.x + win_w + gap, self.rect.y, ctrl_w, self.rect.h),
                )
            }
        }
    }

    fn slide_size(&self) -> (f32, f32) {
        let (win, _) = self.regions();
        match self.orientation {
            Orientation::Horizontal => ((win.w * 0.62).clamp(130.0, 292.0), (win.h - 14.0).max(60.0)),
            Orientation::Vertical => ((win.w - 16.0).max(100.0), (win.h * 0.56).clamp(72.0, 220.0)),
        }
    }

    fn slide_stride(&self) -> f32 {
        let (sw, sh) = self.slide_size();
        match self.orientation {
            Orientation::Horizontal => sw + 14.0,
            Orientation::Vertical => sh + 12.0,
        }
    }

    /// 计算控制栏（播放键、圆点胶囊、上一页、下一页）的精确几何
    pub fn control_rects(&self) -> (RectF, RectF, RectF, RectF) {
        let (_, ctrl) = self.regions();
        let rise_off = (1.0 - self.arrive_spring.value.clamp(0.0, 1.0)) * carousel_constants::ARRIVE_RISE_PX;
        let bud = self.bud_spring.value.clamp(0.0, 1.0);
        let n = self.slides.len().max(1);
        match self.orientation {
            Orientation::Horizontal => {
                let cy = ctrl.y + ctrl.h * 0.5 + rise_off;
                let btn_d = 32.0;
                let dots_w = (n as f32 * 14.0 + 28.0).clamp(58.0, (ctrl.w - 130.0).max(58.0));
                let pill_h = 30.0;
                let pill_x = ctrl.x + (ctrl.w - dots_w) * 0.5;
                let pill_rect = RectF::new(pill_x, cy - pill_h * 0.5, dots_w, pill_h);
                // 播放键从圆点胶囊左端出芽分离（bud=0 重合于左端，bud=1 分离至左侧 8px 处）
                let play_cx = lerp(pill_rect.x + btn_d * 0.5, pill_rect.x - 8.0 - btn_d * 0.5, bud);
                let play_rect = RectF::new(play_cx - btn_d * 0.5, cy - btn_d * 0.5, btn_d, btn_d);
                let prev_rect = RectF::new(ctrl.x + 2.0, cy - btn_d * 0.5, btn_d, btn_d);
                let next_rect = RectF::new(ctrl.x + ctrl.w - btn_d - 2.0, cy - btn_d * 0.5, btn_d, btn_d);
                (play_rect, pill_rect, prev_rect, next_rect)
            }
            Orientation::Vertical => {
                let cx = ctrl.x + ctrl.w * 0.5;
                let btn_d = 30.0;
                let dots_h = (n as f32 * 14.0 + 26.0).clamp(54.0, (ctrl.h - 110.0).max(54.0));
                let pill_w = 28.0;
                let bud_span = (btn_d + 8.0) * bud;
                let group_h = dots_h + bud_span;
                let group_top = ctrl.y + (ctrl.h - group_h) * 0.5 + rise_off;
                let pill_y = group_top + bud_span;
                let pill_rect = RectF::new(cx - pill_w * 0.5, pill_y, pill_w, dots_h);
                let play_cy = lerp(pill_rect.y + btn_d * 0.5, pill_rect.y - 8.0 - btn_d * 0.5, bud);
                let play_rect = RectF::new(cx - btn_d * 0.5, play_cy - btn_d * 0.5, btn_d, btn_d);
                let prev_rect = RectF::new(cx - btn_d * 0.5, ctrl.y + 2.0, btn_d, btn_d);
                let next_rect = RectF::new(cx - btn_d * 0.5, ctrl.y + ctrl.h - btn_d - 2.0, btn_d, btn_d);
                (play_rect, pill_rect, prev_rect, next_rect)
            }
        }
    }

    /// 计算第 `idx` 张卡片的当前可见矩形与权重 `(rect, scale, opacity)`
    fn slide_geometry(&self, idx: usize) -> (RectF, f32, f32) {
        let (win, _) = self.regions();
        let (sw, sh) = self.slide_size();
        let stride = self.slide_stride();
        let rel = idx as f32 - self.current_visual_pos();
        let dist = rel.abs().min(1.5);
        let focus = (1.0 - dist).clamp(0.0, 1.0);
        let scale = lerp(carousel_constants::NEIGHBOR_SCALE, 1.0, focus);
        let opacity = lerp(carousel_constants::NEIGHBOR_DIM, 1.0, focus);
        let w = sw * scale;
        let h = sh * scale;
        let (cx, cy) = match self.orientation {
            Orientation::Horizontal => (win.x + win.w * 0.5 + rel * stride, win.y + win.h * 0.5),
            Orientation::Vertical => (win.x + win.w * 0.5, win.y + win.h * 0.5 + rel * stride),
        };
        (RectF::new(cx - w * 0.5, cy - h * 0.5, w, h), scale, opacity)
    }

    pub fn hit_test(&self, px: f32, py: f32) -> Option<CarouselHit> {
        let (play_r, pill_r, prev_r, next_r) = self.control_rects();
        if prev_r.contains(px, py) {
            return Some(CarouselHit::Prev);
        }
        if next_r.contains(px, py) {
            return Some(CarouselHit::Next);
        }
        if play_r.contains(px, py) {
            return Some(CarouselHit::PlayToggle);
        }
        if pill_r.contains(px, py) && !self.slides.is_empty() {
            let n = self.slides.len();
            let t = match self.orientation {
                Orientation::Horizontal => ((px - pill_r.x) / pill_r.w.max(1.0)).clamp(0.0, 0.999),
                Orientation::Vertical => ((py - pill_r.y) / pill_r.h.max(1.0)).clamp(0.0, 0.999),
            };
            return Some(CarouselHit::Dot((t * n as f32) as usize));
        }
        let (win, _) = self.regions();
        if win.contains(px, py) {
            for i in 0..self.slides.len() {
                let (sr, _, _) = self.slide_geometry(i);
                if sr.contains(px, py) {
                    return Some(CarouselHit::Slide(i));
                }
            }
            return Some(CarouselHit::Track);
        }
        None
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let light = frame.palette.is_light();
        let (win, _) = self.regions();

        // 1. 视窗槽底绘入 Underlay
        let well = if light {
            Color::from_rgba8(15, 23, 42, 14)
        } else {
            Color::from_rgba8(255, 255, 255, 16)
        };
        KitPainter::fill_rounded_rect(frame.underlay, win, 22.0, well);

        // 2. 渲染视窗内的每张幻灯片到 Underlay（供两侧/首尾端缘 Bezel 厚玻璃真实折射与色散！）
        for (i, slide) in self.slides.iter().enumerate() {
            let (sr, _scale, opacity) = self.slide_geometry(i);
            // 裁剪超出视窗范围的卡片
            let vis_x0 = sr.x.max(win.x + 2.0);
            let vis_y0 = sr.y.max(win.y + 2.0);
            let vis_x1 = (sr.x + sr.w).min(win.x + win.w - 2.0);
            let vis_y1 = (sr.y + sr.h).min(win.y + win.h - 2.0);
            if vis_x1 - vis_x0 < 8.0 || vis_y1 - vis_y0 < 8.0 {
                continue;
            }
            let clipped = RectF::new(vis_x0, vis_y0, vis_x1 - vis_x0, vis_y1 - vis_y0);
            let a_u8 = (opacity * 245.0).round() as u8;
            let c0 = rgba_from_rgb(slide.accent_rgb, a_u8);
            let c1 = rgba_from_rgb(slide.accent_secondary, a_u8);
            KitPainter::fill_gradient_rounded_rect(
                frame.underlay,
                clipped,
                18.0,
                Point::from_xy(clipped.x, clipped.y),
                Point::from_xy(clipped.x + clipped.w, clipped.y + clipped.h),
                vec![GradientStop::new(0.0, c0), GradientStop::new(1.0, c1)],
            );

            // 装饰几何光晕圆，供端缘厚玻璃折射与色散清晰可见
            let orb_r = (clipped.h * 0.28).min(28.0);
            if clipped.w > 48.0 {
                KitPainter::fill_circle(
                    frame.underlay,
                    clipped.x + clipped.w - orb_r - 12.0,
                    clipped.y + orb_r + 10.0,
                    orb_r,
                    Color::from_rgba8(255, 255, 255, (opacity * 68.0).round() as u8),
                );
            }
            // 内框细描边
            KitPainter::stroke_rounded_rect(
                frame.underlay,
                clipped,
                18.0,
                1.0,
                Color::from_rgba8(255, 255, 255, (opacity * 95.0).round() as u8),
            );

            // 仅在卡片可视宽度足够时绘制标题/标签到 Underlay（让端缘厚玻璃可以直接折射扭曲卡片文字！）
            if clipped.w >= 76.0 {
                let tag_col = Color::from_rgba8(255, 255, 255, (opacity * 210.0).round() as u8);
                let title_col = Color::from_rgba8(255, 255, 255, (opacity * 252.0).round() as u8);
                let sub_col = Color::from_rgba8(240, 246, 255, (opacity * 205.0).round() as u8);
                frame.painter.draw_text_left(
                    frame.underlay,
                    &slide.tag,
                    clipped.x + 14.0,
                    clipped.y + 12.0,
                    clipped.w - 28.0,
                    10.5,
                    true,
                    tag_col,
                );
                frame.painter.draw_text_left(
                    frame.underlay,
                    &slide.title,
                    clipped.x + 14.0,
                    clipped.y + clipped.h * 0.44,
                    clipped.w - 28.0,
                    15.0,
                    true,
                    title_col,
                );
                if clipped.h >= 82.0 {
                    frame.painter.draw_text_left(
                        frame.underlay,
                        &slide.subtitle,
                        clipped.x + 14.0,
                        clipped.y + clipped.h * 0.44 + 21.0,
                        clipped.w - 28.0,
                        11.5,
                        false,
                        sub_col,
                    );
                }
            }
        }

        // 3. 可选端缘四层渐进淡出（`fade`，对齐 Skiper 41 / v3.4.16）
        if self.fade {
            let fade_rgb = if light {
                [0.95, 0.96, 0.98]
            } else {
                [0.09, 0.10, 0.12]
            };
            let edge_span = match self.orientation {
                Orientation::Horizontal => (win.w * 0.18).clamp(24.0, 88.0),
                Orientation::Vertical => (win.h * 0.18).clamp(24.0, 72.0),
            };
            for band in 0..4 {
                let frac = (4 - band) as f32 / 4.0;
                let a = (frac * frac * 95.0).round() as u8;
                let span = edge_span * ((band + 1) as f32 / 4.0);
                let col = rgba_from_rgb(fade_rgb, a);
                match self.orientation {
                    Orientation::Horizontal => {
                        KitPainter::fill_rounded_rect(
                            frame.underlay,
                            RectF::new(win.x, win.y, span, win.h),
                            18.0,
                            col,
                        );
                        KitPainter::fill_rounded_rect(
                            frame.underlay,
                            RectF::new(win.x + win.w - span, win.y, span, win.h),
                            18.0,
                            col,
                        );
                    }
                    Orientation::Vertical => {
                        KitPainter::fill_rounded_rect(
                            frame.underlay,
                            RectF::new(win.x, win.y, win.w, span),
                            18.0,
                            col,
                        );
                        KitPainter::fill_rounded_rect(
                            frame.underlay,
                            RectF::new(win.x, win.y + win.h - span, win.w, span),
                            18.0,
                            col,
                        );
                    }
                }
            }
        }

        // 4. `bend` 端缘厚折射玻璃（Glisse Bezel + 7-Tap 连续色散，实时折射滑过两端的幻灯片！）
        if self.bend {
            let tint = if light {
                [1.0, 1.0, 1.0, 0.08]
            } else {
                [0.85, 0.92, 1.0, 0.09]
            };
            let bezel_style = GlassStyle::bezel_edge_glass(
                18.0,
                16.0 * carousel_constants::BEND_PUSH * 0.5,
                0.22 * carousel_constants::BEND_SPLIT.min(1.4),
                tint,
                light,
            );
            match self.orientation {
                Orientation::Horizontal => {
                    let ew = (win.w * 0.14).clamp(26.0, 58.0);
                    frame.push_glass(
                        RectF::new(win.x + 2.0, win.y + 4.0, ew, win.h - 8.0),
                        bezel_style,
                    );
                    frame.push_glass(
                        RectF::new(win.x + win.w - ew - 2.0, win.y + 4.0, ew, win.h - 8.0),
                        bezel_style,
                    );
                }
                Orientation::Vertical => {
                    let eh = (win.h * 0.15).clamp(24.0, 48.0);
                    frame.push_glass(
                        RectF::new(win.x + 4.0, win.y + 2.0, win.w - 8.0, eh),
                        bezel_style,
                    );
                    frame.push_glass(
                        RectF::new(win.x + 4.0, win.y + win.h - eh - 2.0, win.w - 8.0, eh),
                        bezel_style,
                    );
                }
            }
        }

        // 5. 渲染控制栏：Prev/Next 玻璃按钮 + 圆点药丸（含播放键 SDF 出芽水滴！）
        let (play_r, pill_r, prev_r, next_r) = self.control_rects();
        let bud = self.bud_spring.value.clamp(0.0, 1.0);
        let glass_tint = frame.palette.clear_glass_tint();
        let base_alpha = if light { 0.24 } else { 0.15 };

        // 圆点胶囊（bud < 0.95 时通过 SDF 水滴把播放键从胶囊端部融液拉出，抵达后各自独立！）
        let mut pill_style = GlassStyle::crystal_clear_button(pill_r.h, glass_tint, base_alpha, 0.0);
        if bud < 0.95 {
            let (pcx, pcy) = pill_r.center();
            let (bcx, bcy) = play_r.center();
            let melt_k = lerp(16.0, 0.0, smoothstep(0.55, 0.95, bud));
            pill_style.droplets[0] = GlassDroplet {
                dx: bcx - pcx,
                dy: bcy - pcy,
                radius: play_r.w * 0.5 * lerp(0.55, 1.0, bud),
                melt_k,
            };
        }
        let ctrl_inner = if frame.has_inner_layer() { 0.45 } else { 0.0 };
        pill_style.inner_depth = ctrl_inner;
        frame.push_glass(pill_r, pill_style);

        // 播放键独立玻璃（当已出芽分离 >= 0.72 时交接给独立玻璃面板）
        if bud >= 0.72 {
            let p_press = self.play_press.value.clamp(0.0, 1.0);
            let mut play_style =
                GlassStyle::crystal_clear_button(play_r.h, glass_tint, base_alpha, p_press);
            play_style.inner_depth = ctrl_inner;
            frame.push_glass(play_r, play_style);
        }

        // 播放/暂停图标（按 CAROUSEL.arrive.icon 在 bud 0.70..0.99 渐显），嵌入玻璃夹层
        let icon_alpha = (smoothstep(0.55, 0.98, bud) * 235.0).round() as u8;
        let icon_col = if light {
            Color::from_rgba8(22, 26, 34, icon_alpha)
        } else {
            Color::from_rgba8(242, 247, 255, icon_alpha)
        };
        let (pl_cx, pl_cy) = play_r.center();
        if self.playing {
            // 双竖条暂停图标
            let ipx = frame.icon_layer();
            KitPainter::stroke_line(ipx, pl_cx - 3.0, pl_cy - 5.0, pl_cx - 3.0, pl_cy + 5.0, 2.0, icon_col);
            KitPainter::stroke_line(ipx, pl_cx + 3.0, pl_cy - 5.0, pl_cx + 3.0, pl_cy + 5.0, 2.0, icon_col);
        } else {
            KitPainter::draw_icon(frame.icon_layer(), IconKind::Play, pl_cx + 0.8, pl_cy, 11.5, icon_col);
        }

        // Prev / Next 玻璃圆形按钮
        let mut prev_style = GlassStyle::crystal_clear_button(
            prev_r.h,
            glass_tint,
            base_alpha,
            self.prev_press.value.clamp(0.0, 1.0),
        );
        prev_style.inner_depth = ctrl_inner;
        let mut next_style = GlassStyle::crystal_clear_button(
            next_r.h,
            glass_tint,
            base_alpha,
            self.next_press.value.clamp(0.0, 1.0),
        );
        next_style.inner_depth = ctrl_inner;
        frame.push_glass(prev_r, prev_style);
        frame.push_glass(next_r, next_style);

        let nav_ink = frame.palette.ink_primary;
        let (prx, pry) = prev_r.center();
        let (nrx, nry) = next_r.center();
        let ipx = frame.icon_layer();
        match self.orientation {
            Orientation::Horizontal => {
                KitPainter::stroke_line(ipx, prx + 2.5, pry - 4.5, prx - 2.5, pry, 1.8, nav_ink);
                KitPainter::stroke_line(ipx, prx - 2.5, pry, prx + 2.5, pry + 4.5, 1.8, nav_ink);
                KitPainter::stroke_line(ipx, nrx - 2.5, nry - 4.5, nrx + 2.5, nry, 1.8, nav_ink);
                KitPainter::stroke_line(ipx, nrx + 2.5, nry, nrx - 2.5, nry + 4.5, 1.8, nav_ink);
            }
            Orientation::Vertical => {
                KitPainter::stroke_line(ipx, prx - 4.5, pry + 2.0, prx, pry - 2.5, 1.8, nav_ink);
                KitPainter::stroke_line(ipx, prx, pry - 2.5, prx + 4.5, pry + 2.0, 1.8, nav_ink);
                KitPainter::stroke_line(ipx, nrx - 4.5, nry - 2.0, nrx, nry + 2.5, 1.8, nav_ink);
                KitPainter::stroke_line(ipx, nrx, nry + 2.5, nrx + 4.5, nry - 2.0, 1.8, nav_ink);
            }
        }

        // 圆点指示条（当前选中圆点拉长为 24px 胶囊进度条，playing 时实时填充倒计时）
        let n = self.slides.len();
        if n > 0 {
            let dot = carousel_constants::DOT_PX;
            let bar = carousel_constants::BAR_PX;
            let gap = 6.0;
            let total_span = (n.saturating_sub(1) as f32) * (dot + gap) + bar;
            let fill_frac = if self.playing {
                (self.elapsed_in_slide / self.interval_sec.max(0.5)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let dot_inactive = if light {
                Color::from_rgba8(24, 28, 38, 72)
            } else {
                Color::from_rgba8(240, 246, 255, 76)
            };
            let dot_active = rgba_from_rgb(frame.palette.accent_blue, 240);
            let mut cursor = match self.orientation {
                Orientation::Horizontal => pill_r.x + (pill_r.w - total_span) * 0.5,
                Orientation::Vertical => pill_r.y + (pill_r.h - total_span) * 0.5,
            };
            for i in 0..n {
                let sel = i == self.selected;
                let span = if sel { bar } else { dot };
                match self.orientation {
                    Orientation::Horizontal => {
                        let r = RectF::new(cursor, pill_r.y + (pill_r.h - dot) * 0.5, span, dot);
                        KitPainter::fill_rounded_rect(frame.overlay, r, dot * 0.5, dot_inactive);
                        if sel {
                            let fw = (span * fill_frac).max(dot * 0.85);
                            KitPainter::fill_rounded_rect(
                                frame.overlay,
                                RectF::new(r.x, r.y, fw, r.h),
                                dot * 0.5,
                                dot_active,
                            );
                        }
                    }
                    Orientation::Vertical => {
                        let r = RectF::new(pill_r.x + (pill_r.w - dot) * 0.5, cursor, dot, span);
                        KitPainter::fill_rounded_rect(frame.overlay, r, dot * 0.5, dot_inactive);
                        if sel {
                            let fh = (span * fill_frac).max(dot * 0.85);
                            KitPainter::fill_rounded_rect(
                                frame.overlay,
                                RectF::new(r.x, r.y, r.w, fh),
                                dot * 0.5,
                                dot_active,
                            );
                        }
                    }
                }
                cursor += span + gap;
            }
        }
    }
}

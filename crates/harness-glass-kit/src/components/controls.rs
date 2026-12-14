//! 交互控制家族组件（1:1 复刻 `liquidglass.onemorethink.dev/docs`）：
//! 4. `GlassTabs` — 横向/纵向分段轨道、可选图标、三尺寸 sm/md/lg、自定义圆角、行进 `pressedLens` 放大水晶镜
//! 5. `GlassBadge` — 彩色/通透玻璃微章（`tint` 默认 0.82、`<=0.6` 通透折射）、独立 `dot_rgb` 方点分隔符、悬停加速跑马灯
//! 6. `GlassSlideToConfirm` — 完整 5 态（Idle / Dragging / Pending 缩环旋转 / Success 自绘对勾+auto-reset / Error）、
//!    `fill: bool`（无填色裸轨模式）、`mirror: bool`（镜面边缘反光）、`hint` 轻推提示、`shimmer` 微光、四尺寸 sm..xl
//! 8. `GlassSlider` / `RangeSlider` — 标题+实时数值、两端 `start_icon`/`end_icon`、四尺寸 sm/md/lg/xl、
//!    `rest_frost`、`lens_scale`、可调光学参数（`refraction`/`dispersion`/`rim_intensity`/`magnification`）
//! 9. `GlassSwitch` — `label` + `description`、`label_side`、`size` sm/md/lg、自定义轨道色（默认 `#3291FF`）、`lens_scale`
//! 10. `GlassCheckbox` — `Rounded` / `Circle` 双形态、自定义配色、副标题 `description`、恒常清澈水晶帽折射底层自绘勾选

use smithay_liquid_glass::GlassStyle;
use tiny_skia::{Color, GradientStop, Point};

use crate::canvas::{IconKind, KitPainter};
use crate::physics::{
    lerp, pressed_lens_style, smoothstep, velocity_stretch, GlassGlowState, PressLightState,
    Spring1D, PRESS_SPRING, TRAVEL_SPRING,
};
use crate::theme::{
    contrast_ink_for_rgb, rgba_from_rgb, ControlSize, GlassFrameBuilder, LabelSide, Orientation,
    RectF,
};

/// `GlassTabs` 单个分段项（支持纯文字、纯图标或图标+文字）
#[derive(Debug, Clone)]
pub struct TabOption {
    pub label: String,
    pub icon: Option<IconKind>,
}

impl TabOption {
    pub fn text(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon: None,
        }
    }

    pub fn with_icon(label: impl Into<String>, icon: IconKind) -> Self {
        Self {
            label: label.into(),
            icon: Some(icon),
        }
    }
}

/// #4 `GlassTabs` — 横向/纵向分段标签栏（轨道与标签绘于 Underlay，行进水晶滑块以 `pressedLens` 真实物理放大折射）
#[derive(Debug, Clone)]
pub struct GlassTabs {
    pub options: Vec<TabOption>,
    pub rect: RectF,
    pub orientation: Orientation,
    pub size: ControlSize,
    /// 可选自定义圆角（`None` = 全圆胶囊，纵向默认 16px，或 `Some(10.0)` 对应 `rounded-lg`）
    pub corner_radius: Option<f32>,
    pub selected: usize,
    pub thumb_pos: Spring1D,
    pub press_spring: Spring1D,
    /// 独立非对称按压内光（rise=0.24s/bounce=0.20 → fade=0.42s/zeta=1.0）
    pub press_light: PressLightState,
    /// 透镜落定至目标分段时的 `GLOW_BRIEF` 短促内闪
    pub land_glow: GlassGlowState,
    was_traveling: bool,
}

impl GlassTabs {
    pub fn new(labels: Vec<String>, rect: RectF, selected: usize) -> Self {
        Self::from_options(
            labels.into_iter().map(TabOption::text).collect(),
            rect,
            Orientation::Horizontal,
            selected,
        )
    }

    pub fn from_options(
        options: Vec<TabOption>,
        rect: RectF,
        orientation: Orientation,
        selected: usize,
    ) -> Self {
        Self {
            options,
            rect,
            orientation,
            size: ControlSize::Md,
            corner_radius: None,
            selected,
            thumb_pos: Spring1D::new(selected as f32, TRAVEL_SPRING),
            press_spring: Spring1D::new(0.0, PRESS_SPRING),
            press_light: PressLightState::new(),
            land_glow: GlassGlowState::new(),
            was_traveling: false,
        }
    }

    pub fn with_corner_radius(mut self, r: f32) -> Self {
        self.corner_radius = Some(r);
        self
    }

    pub fn select(&mut self, idx: usize) {
        if idx < self.options.len() {
            if self.selected != idx {
                self.was_traveling = true;
            }
            self.selected = idx;
            self.thumb_pos.set_target(idx as f32);
        }
    }

    pub fn set_pressed(&mut self, pressed: bool) {
        self.press_spring.set_target(if pressed { 1.0 } else { 0.0 });
        if pressed {
            self.press_light.press_at(0.0, 0.0);
        } else {
            self.press_light.release();
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.thumb_pos.step(dt);
        if self.was_traveling && !a {
            self.was_traveling = false;
            self.land_glow.trigger_brief();
        }
        let b = self.press_spring.step(dt);
        let c = self.press_light.step(dt);
        let d = self.land_glow.step(dt);
        a || b || c || d
    }

    fn paint_option(
        frame: &mut GlassFrameBuilder,
        target_overlay: bool,
        opt: &TabOption,
        seg: RectF,
        fs: f32,
        bold: bool,
        color: Color,
    ) {
        if let Some(ic) = opt.icon {
            if opt.label.is_empty() {
                let (cx, cy) = seg.center();
                let icon_pm = if target_overlay {
                    frame.icon_layer()
                } else {
                    &mut *frame.underlay
                };
                KitPainter::draw_icon(icon_pm, ic, cx, cy, fs * 1.05, color);
            } else {
                let tw = frame.painter.measure_text_width(&opt.label, fs, bold);
                let icon_sz = fs * 0.96;
                let gap = 6.0;
                let total = icon_sz + gap + tw;
                let sx = seg.x + (seg.w - total) * 0.5;
                let cy = seg.y + seg.h * 0.5;
                let icon_pm = if target_overlay {
                    frame.icon_layer()
                } else {
                    &mut *frame.underlay
                };
                KitPainter::draw_icon(icon_pm, ic, sx + icon_sz * 0.5, cy, icon_sz, color);
                let text_pm = if target_overlay {
                    &mut *frame.overlay
                } else {
                    &mut *frame.underlay
                };
                frame.painter.draw_text_left(
                    text_pm,
                    &opt.label,
                    sx + icon_sz + gap,
                    seg.y + (seg.h - fs * 1.18) * 0.5,
                    tw + 10.0,
                    fs,
                    bold,
                    color,
                );
            }
        } else {
            let text_pm = if target_overlay {
                &mut *frame.overlay
            } else {
                &mut *frame.underlay
            };
            frame
                .painter
                .draw_text_centered(text_pm, &opt.label, seg, fs, bold, color);
        }
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        if self.options.is_empty() {
            return;
        }
        let n = self.options.len();
        let pad = 4.0;
        let track_r = self.corner_radius.unwrap_or(match self.orientation {
            Orientation::Horizontal => self.rect.h * 0.5,
            Orientation::Vertical => 18.0,
        });
        let fs = match self.size {
            ControlSize::Sm => 12.5,
            ControlSize::Md => 13.5,
            ControlSize::Lg | ControlSize::Xl => 14.5,
        };

        // 1. 轨道与底层标签全部画入 Underlay（因此移动的水晶透镜会物理放大与弯曲所经文字！）
        KitPainter::fill_rounded_rect(frame.underlay, self.rect, track_r, frame.palette.track_bg);
        KitPainter::stroke_rounded_rect(
            frame.underlay,
            self.rect,
            track_r,
            1.0,
            frame.palette.track_border,
        );

        let travel_lift = (self.thumb_pos.velocity.abs() * 0.28).clamp(0.0, 1.0);
        let press = self.press_spring.value.max(travel_lift).clamp(0.0, 1.0);

        let blend_col = |a: Color, b: Color, t: f32| -> Color {
            let k = t.clamp(0.0, 1.0);
            Color::from_rgba(
                a.red() + (b.red() - a.red()) * k,
                a.green() + (b.green() - a.green()) * k,
                a.blue() + (b.blue() - a.blue()) * k,
                a.alpha() + (b.alpha() - a.alpha()) * k,
            )
            .unwrap_or(b)
        };

        let (selected_seg, thumb_rect, stretch) = match self.orientation {
            Orientation::Horizontal => {
                let inner_w = (self.rect.w - pad * 2.0).max(16.0);
                let seg_w = inner_w / n as f32;
                let mut sel_seg = RectF::new(self.rect.x + pad, self.rect.y, seg_w, self.rect.h);
                for (i, opt) in self.options.iter().enumerate() {
                    let seg = RectF::new(
                        self.rect.x + pad + i as f32 * seg_w,
                        self.rect.y,
                        seg_w,
                        self.rect.h,
                    );
                    if i == self.selected {
                        sel_seg = seg;
                    }
                    if press < 0.05 && i == self.selected {
                        continue;
                    }
                    // 所有标签统一使用恒定字号与恒定字重（Semibold），绝不在 CPU 侧切换字号/字重导致文字跳大跳小；
                    // 仅平滑过渡墨色浓度，视觉放大 100% 由 Vulkan 液态玻璃凸透镜光学折射完成！
                    let dist = (self.thumb_pos.value - i as f32).abs();
                    let focus = (1.0 - dist / 0.85).clamp(0.0, 1.0);
                    let col = blend_col(frame.palette.ink_secondary, frame.palette.ink_primary, focus);
                    Self::paint_option(frame, false, opt, seg, fs, true, col);
                }
                let base_h = self.rect.h - pad * 2.0;
                let tw = seg_w * (1.0 + 0.09 * press);
                let th = base_h * (1.0 + 0.14 * press);
                let cx = self.rect.x + pad + (self.thumb_pos.value + 0.5) * seg_w;
                let cy = self.rect.y + self.rect.h * 0.5;
                (
                    sel_seg,
                    RectF::new(cx - tw * 0.5, cy - th * 0.5, tw, th),
                    velocity_stretch(self.thumb_pos.velocity * seg_w, 0.0),
                )
            }
            Orientation::Vertical => {
                let inner_h = (self.rect.h - pad * 2.0).max(16.0);
                let seg_h = inner_h / n as f32;
                let mut sel_seg = RectF::new(self.rect.x, self.rect.y + pad, self.rect.w, seg_h);
                for (i, opt) in self.options.iter().enumerate() {
                    let seg = RectF::new(
                        self.rect.x,
                        self.rect.y + pad + i as f32 * seg_h,
                        self.rect.w,
                        seg_h,
                    );
                    if i == self.selected {
                        sel_seg = seg;
                    }
                    if press < 0.05 && i == self.selected {
                        continue;
                    }
                    let dist = (self.thumb_pos.value - i as f32).abs();
                    let focus = (1.0 - dist / 0.85).clamp(0.0, 1.0);
                    let col = blend_col(frame.palette.ink_secondary, frame.palette.ink_primary, focus);
                    Self::paint_option(frame, false, opt, seg, fs, true, col);
                }
                let base_w = self.rect.w - pad * 2.0;
                let tw = base_w * (1.0 + 0.08 * press);
                let th = seg_h * (1.0 + 0.10 * press);
                let cx = self.rect.x + self.rect.w * 0.5;
                let cy = self.rect.y + pad + (self.thumb_pos.value + 0.5) * seg_h;
                (
                    sel_seg,
                    RectF::new(cx - tw * 0.5, cy - th * 0.5, tw, th),
                    velocity_stretch(0.0, self.thumb_pos.velocity * seg_h),
                )
            }
        };

        let mut style = pressed_lens_style(
            thumb_rect.h.min(thumb_rect.w),
            press,
            0.96,
            0.20,
            frame.palette.is_light(),
            stretch,
        );
        let thumb_r = match self.orientation {
            Orientation::Horizontal => self
                .corner_radius
                .map(|r| (r - 2.0).max(4.0))
                .unwrap_or(thumb_rect.h * 0.5),
            Orientation::Vertical => self
                .corner_radius
                .map(|r| (r - 2.0).max(4.0))
                .unwrap_or(14.0),
        };
        style.corner_radius = thumb_r;
        style.corner_radii = [thumb_r; 4];
        style.bevel_ratio = 0.26;
        let frost_alpha = (1.0 - press * 1.65).clamp(0.0, 1.0);
        let pl = self.press_light.to_press_light_vec(thumb_rect.w, thumb_rect.h);
        if pl[3] > 0.002 {
            style.press_light = pl;
        }
        if self.land_glow.value > 0.002 || self.press_light.value() > 0.002 {
            style.glow_amount = (0.28 * self.land_glow.value + 0.16 * self.press_light.value())
                .clamp(0.0, 0.36);
        }
        if frost_alpha > 0.05
            && self.selected < n
            && self.options[self.selected].icon.is_some()
            && frame.has_inner_layer()
        {
            style.inner_depth = 0.45;
        }
        frame.push_glass(thumb_rect, style);

        // 仅在静息磨砂胶囊态（frost_alpha > 0.05）于原分段位绘制完全同字号/同字重的清晰前景字（图标入夹层、文字留顶层），平滑衔接至透镜放大态
        if frost_alpha > 0.05 && self.selected < n {
            let a = (frost_alpha * 244.0).round() as u8;
            let fg = if frame.palette.is_light() {
                Color::from_rgba8(18, 22, 28, a)
            } else {
                Color::from_rgba8(245, 245, 247, a)
            };
            Self::paint_option(
                frame,
                true,
                &self.options[self.selected],
                selected_seg,
                fs,
                true,
                fg,
            );
        }
    }
}

/// #5 `GlassBadge` — 彩色或通透水晶微章 + 连续跑马灯文字与独立 `dot_rgb` 方点分隔符 + 悬停加速
#[derive(Debug, Clone)]
pub struct GlassBadge {
    pub text: String,
    pub rect: RectF,
    pub marquee_offset: f32,
    /// 静息每秒循环次数（上游默认 `0.4` loops/s）
    pub speed_loops_s: f32,
    /// 背景色与覆盖度（上游默认 `tint = 0.82`；`<= 0.6` 呈现通透水晶边缘折射）
    pub bg_rgb: Option<[f32; 3]>,
    pub text_rgb: Option<[f32; 3]>,
    pub dot_rgb: Option<[f32; 3]>,
    pub tint: f32,
    /// 父容器悬停时加速流动（2.2×）
    pub hovered: bool,
}

impl GlassBadge {
    pub fn new(text: impl Into<String>, rect: RectF) -> Self {
        Self {
            text: text.into(),
            rect,
            marquee_offset: 0.0,
            speed_loops_s: 0.4,
            bg_rgb: None,
            text_rgb: None,
            dot_rgb: None,
            tint: 0.14,
            hovered: false,
        }
    }

    pub fn colored(
        text: impl Into<String>,
        rect: RectF,
        bg_rgb: [f32; 3],
        dot_rgb: [f32; 3],
    ) -> Self {
        Self {
            text: text.into(),
            rect,
            marquee_offset: 0.0,
            speed_loops_s: 0.4,
            bg_rgb: Some(bg_rgb),
            text_rgb: None,
            dot_rgb: Some(dot_rgb),
            tint: 0.82,
            hovered: false,
        }
    }

    pub fn with_accent(mut self, rgb: [f32; 3]) -> Self {
        self.bg_rgb = Some(rgb);
        self.tint = 0.42;
        self
    }

    pub fn with_tint(mut self, tint: f32) -> Self {
        self.tint = tint.clamp(0.0, 1.0);
        self
    }

    pub fn with_dot_rgb(mut self, rgb: [f32; 3]) -> Self {
        self.dot_rgb = Some(rgb);
        self
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let boost = if self.hovered { 2.2 } else { 1.0 };
        let px_per_s = self.speed_loops_s * 72.0 * boost;
        self.marquee_offset = (self.marquee_offset + px_per_s * dt) % 10000.0;
        true
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let tint_rgb = self.bg_rgb.unwrap_or_else(|| frame.palette.clear_glass_tint());
        let is_solid_tint = self.bg_rgb.is_some() && self.tint > 0.55;

        // 1. 徽章底色与连续循环跑马灯文字 + 方点分隔符全部绘于 Underlay，由 Pass 3 玻璃弧缘真实弯曲字母！
        if let Some(rgb) = self.bg_rgb {
            let under_alpha = (self.tint * 238.0).clamp(0.0, 245.0).round() as u8;
            KitPainter::fill_rounded_rect(
                frame.underlay,
                self.rect,
                self.rect.h * 0.5,
                rgba_from_rgb(rgb, under_alpha),
            );
        }

        let font_sz = (self.rect.h * 0.52).clamp(10.5, 13.0);
        let word_w = frame
            .painter
            .measure_text_width(&self.text, font_sz, true)
            .max(18.0);
        let gap = 14.0;
        // 整像素周期保证所有相邻副本与方点分隔符保持完全同步的亚像素相位，彻底根除字距伸缩“果冻式抖动”！
        let unit_w = (word_w + gap).ceil();
        let shift = self.marquee_offset.rem_euclid(unit_w);
        let text_y = (self.rect.y + (self.rect.h - font_sz * 1.18) * 0.5).round();
        let dot_cy = self.rect.y + self.rect.h * 0.5;
        let clip = self.rect.inset(2.0, 1.0);

        let ink = if let Some(trgb) = self.text_rgb {
            rgba_from_rgb(trgb, 255)
        } else if is_solid_tint {
            contrast_ink_for_rgb(tint_rgb, 255)
        } else if let Some(rgb) = self.bg_rgb {
            rgba_from_rgb(rgb, 252)
        } else {
            frame.palette.ink_primary
        };
        let dot_col = self
            .dot_rgb
            .map(|rgb| rgba_from_rgb(rgb, 252))
            .unwrap_or(ink);

        let mut draw_x = self.rect.x - shift;
        while draw_x < self.rect.x + self.rect.w + unit_w {
            frame.painter.draw_text_clipped_subpixel(
                frame.underlay,
                &self.text,
                draw_x,
                text_y,
                font_sz,
                true,
                ink,
                clip,
            );
            // 上游 `dotColor` 小方点分隔符（保持亚像素精确同步平移，不独立 round() 防止与文字相对抖动）
            let dot_x = draw_x + word_w + (unit_w - word_w) * 0.5 - 1.8;
            if dot_x >= clip.x && dot_x + 3.6 <= clip.x + clip.w {
                KitPainter::fill_rounded_rect(
                    frame.underlay,
                    RectF::new(dot_x, dot_cy - 1.8, 3.6, 3.6),
                    0.9,
                    dot_col,
                );
            }
            draw_x += unit_w;
        }

        // 2. 通透高曲率水晶胶囊外壳（0 模糊 + 紧致弧缘，中段文字 1:1 锐利零畸变，左右弧端柔和弯曲进出字母）
        let mut style = GlassStyle::crystal_clear_button(
            self.rect.h,
            tint_rgb,
            if is_solid_tint { 0.04 } else { self.tint.min(0.14) },
            0.0,
        );
        style.blur_lod = 0.0;
        style.blur_edge = 0.0;
        style.refraction_px = 4.2;
        style.magnification = 0.0;
        style.bevel_ratio = 0.22;
        style.inner_shading = 0.55;
        style.dispersion = 0.09;
        style.shadow_bleed_px = 16.0;
        style.shadow_alpha = 0.12;
        frame.push_glass(self.rect, style);
    }
}

/// #6 `GlassSlideToConfirm` 完整 5 态流转（对齐 `liquidglass.onemorethink.dev/docs/slide-to-confirm`）
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SlidePhase {
    Idle,
    Dragging,
    /// 越过阈值后轨道收缩为环绕滑块的胶囊，显示旋转弧与 `pending_label`
    Pending(f32),
    /// 确认完成：滑块染成填充色、箭头变为自绘对勾，可选 `reset_after_sec` 后自动展开飞回
    Success(f32),
    /// 失败：轨道重新展开，滑块弹回起点并显示 `error_label`
    Error(f32),
}

/// #6 `GlassSlideToConfirm` — 微光轨道 / 裸轨(`fill=false`) + 镜面边缘(`mirror`) + 完整异步 5 态流转
#[derive(Debug, Clone)]
pub struct GlassSlideToConfirm {
    pub prompt: String,
    pub pending_label: String,
    pub confirmed_label: String,
    pub error_label: String,
    pub rect: RectF,
    pub size: ControlSize,
    /// `0.0..=1.0`
    pub progress: f32,
    pub threshold: f32,
    /// `true` = 滑块后方拉出填充液桥；`false` = 裸轨仅折射文字（Alarm "Slide to stop" 模式）
    pub fill: bool,
    pub fill_rgb: Option<[f32; 3]>,
    /// `true` = 按住通透时边缘映照周围高亮色光
    pub mirror: bool,
    pub mirror_rgb: [f32; 3],
    pub shimmer: bool,
    pub hint: bool,
    pub icon: IconKind,
    pub reset_after_sec: f32,
    pub phase: SlidePhase,
    pub dragging: bool,
    pub confirmed: bool,
    pub shimmer_phase: f32,
    pub hint_phase: f32,
    pub press_spring: Spring1D,
    /// 独立非对称按压内光（拖动时快升过冲、松手慢落熄灭）
    pub press_light: PressLightState,
    /// 确认成功瞬间短促辉光（`GLOW_BRIEF`）
    pub confirm_glow: GlassGlowState,
    /// 轨道收缩弹簧（`Pending`/`Success` 时可收窄包裹）
    pub track_contract: Spring1D,
}

impl GlassSlideToConfirm {
    pub fn new(prompt: impl Into<String>, rect: RectF) -> Self {
        Self {
            prompt: prompt.into(),
            pending_label: "Sending…".into(),
            confirmed_label: "Confirmed".into(),
            error_label: "Not sent, slide to retry".into(),
            rect,
            size: ControlSize::Md,
            progress: 0.0,
            threshold: 0.9,
            fill: true,
            fill_rgb: None,
            mirror: false,
            mirror_rgb: [1.0, 0.52, 0.14],
            shimmer: true,
            hint: true,
            icon: IconKind::ArrowRight,
            reset_after_sec: 0.0,
            phase: SlidePhase::Idle,
            dragging: false,
            confirmed: false,
            shimmer_phase: 0.0,
            hint_phase: 0.0,
            press_spring: Spring1D::new(0.0, PRESS_SPRING),
            press_light: PressLightState::new(),
            confirm_glow: GlassGlowState::new(),
            track_contract: Spring1D::new(0.0, TRAVEL_SPRING),
        }
    }

    pub fn with_bare_track(mut self, mirror: bool) -> Self {
        self.fill = false;
        self.mirror = mirror;
        self
    }

    pub fn with_fill_rgb(mut self, rgb: [f32; 3]) -> Self {
        self.fill_rgb = Some(rgb);
        self
    }

    pub fn set_progress(&mut self, progress: f32, dragging: bool) {
        let was_confirmed = self.confirmed;
        self.progress = progress.clamp(0.0, 1.0);
        self.dragging = dragging;
        if self.progress >= self.threshold && !dragging {
            self.confirmed = true;
            self.phase = SlidePhase::Success(0.35);
            self.track_contract.set_target(0.0);
            if !was_confirmed {
                self.confirm_glow.trigger_brief();
            }
        } else if self.progress >= 0.98 {
            self.confirmed = true;
            self.phase = SlidePhase::Success(0.35);
            if !was_confirmed {
                self.confirm_glow.trigger_brief();
            }
        } else {
            self.confirmed = false;
            self.phase = if dragging {
                SlidePhase::Dragging
            } else {
                SlidePhase::Idle
            };
        }
        self.press_spring.set_target(if dragging { 1.0 } else { 0.0 });
        if dragging {
            if !self.press_light.held {
                self.press_light.press_at(0.0, 0.0);
            }
        } else {
            self.press_light.release();
        }
    }

    pub fn set_pending(&mut self, t: f32) {
        self.progress = 1.0;
        self.dragging = false;
        self.confirmed = false;
        self.phase = SlidePhase::Pending(t);
        self.track_contract.snap(1.0);
        self.press_spring.snap(0.0);
        self.press_light.release();
    }

    pub fn set_error(&mut self) {
        self.progress = 0.0;
        self.dragging = false;
        self.confirmed = false;
        self.phase = SlidePhase::Error(0.0);
        self.track_contract.set_target(0.0);
        self.press_spring.set_target(0.0);
        self.press_light.release();
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.shimmer_phase = (self.shimmer_phase + dt * 0.65) % 1.0;
        self.hint_phase = (self.hint_phase + dt * 0.35) % 1.0;
        let a = self.press_spring.step(dt);
        let b = self.track_contract.step(dt);
        let c = self.press_light.step(dt);
        let d = self.confirm_glow.step(dt);

        match self.phase {
            SlidePhase::Pending(t) => {
                let next = t + dt;
                if next >= 1.2 {
                    self.phase = SlidePhase::Success(0.0);
                    self.confirmed = true;
                    self.track_contract.set_target(0.0);
                    self.confirm_glow.trigger_brief();
                } else {
                    self.phase = SlidePhase::Pending(next);
                }
                return true;
            }
            SlidePhase::Success(t) => {
                let next = t + dt;
                if self.reset_after_sec > 0.0 && next >= self.reset_after_sec {
                    self.phase = SlidePhase::Idle;
                    self.confirmed = false;
                    self.progress = 0.0;
                } else {
                    self.phase = SlidePhase::Success(next);
                }
                return next < 0.6 || self.reset_after_sec > 0.0 || c || d;
            }
            SlidePhase::Error(t) => {
                self.phase = SlidePhase::Error(t + dt);
            }
            SlidePhase::Idle | SlidePhase::Dragging => {
                if !self.dragging && !self.confirmed && self.progress > 0.001 {
                    self.progress = (self.progress - dt * 2.4).max(0.0);
                    return true;
                }
            }
        }
        a || b || c || d || !self.confirmed
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let pad = 4.0;
        let base_thumb_w = (self.rect.h * 1.18).clamp(44.0, 72.0);
        let fill_rgb = self.fill_rgb.unwrap_or(frame.palette.accent_blue);

        // Pending 态：轨道收拢为紧凑胶囊环绕旋转进度条 + `pending_label`
        let contract = self.track_contract.value.clamp(0.0, 1.0);
        let track_rect = RectF::new(
            lerp(self.rect.x, self.rect.x + self.rect.w * 0.14, contract),
            self.rect.y,
            lerp(self.rect.w, self.rect.w * 0.72, contract),
            self.rect.h,
        );
        let track_r = track_rect.h * 0.5;

        // 1. 轨道底色 + 可选液态进度填色 + 扫描微光（全部位于 Underlay）
        let track_fill = if self.fill {
            frame.palette.track_bg
        } else if frame.palette.is_light() {
            // Bare+Mirror 裸轨：仅保留极薄通透暗纱增强白字可读性，让底层色彩直接贯通整个轨道与滑块边缘
            Color::from_rgba8(15, 23, 42, 34)
        } else {
            Color::from_rgba8(255, 255, 255, 24)
        };
        KitPainter::fill_rounded_rect(frame.underlay, track_rect, track_r, track_fill);
        KitPainter::stroke_rounded_rect(
            frame.underlay,
            track_rect,
            track_r,
            1.0,
            if self.fill {
                frame.palette.track_border
            } else {
                Color::from_rgba8(255, 255, 255, 118)
            },
        );

        let travel_w = (track_rect.w - pad * 2.0 - base_thumb_w).max(1.0);
        if (self.fill || matches!(self.phase, SlidePhase::Success(_))) && self.progress > 0.02 {
            let fill_w = (base_thumb_w + travel_w * self.progress + pad).min(track_rect.w);
            let fill_rect = RectF::new(track_rect.x, track_rect.y, fill_w, track_rect.h);
            let fill_col = match self.phase {
                SlidePhase::Success(_) => {
                    let srgb = self.fill_rgb.unwrap_or(frame.palette.accent_green);
                    rgba_from_rgb(srgb, 210)
                }
                _ => rgba_from_rgb(fill_rgb, 145),
            };
            KitPainter::fill_rounded_rect(frame.underlay, fill_rect, track_r, fill_col);
        }

        if self.shimmer && matches!(self.phase, SlidePhase::Idle | SlidePhase::Dragging) {
            let sx = track_rect.x + lerp(-40.0, track_rect.w + 40.0, self.shimmer_phase);
            KitPainter::fill_gradient_rounded_rect(
                frame.underlay,
                track_rect,
                track_r,
                Point::from_xy(sx - 48.0, track_rect.y),
                Point::from_xy(sx + 48.0, track_rect.y),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 0)),
                    GradientStop::new(0.5, Color::from_rgba8(255, 255, 255, 76)),
                    GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0)),
                ],
            );
        }

        // 轨道文案（随状态展示提示 / Pending / Success / Error）
        match self.phase {
            SlidePhase::Pending(t) => {
                let cy = track_rect.y + track_rect.h * 0.5;
                let sx = track_rect.x + 28.0;
                KitPainter::stroke_arc(
                    frame.overlay,
                    sx,
                    cy,
                    7.5,
                    t * 5.8,
                    3.8,
                    2.2,
                    rgba_from_rgb(fill_rgb, 245),
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    &self.pending_label,
                    sx + 18.0,
                    track_rect.y + (track_rect.h - 16.0) * 0.5,
                    track_rect.w - 58.0,
                    13.5,
                    true,
                    frame.palette.ink_primary,
                );
                let style = GlassStyle::crystal_clear_button(
                    track_rect.h,
                    frame.palette.clear_glass_tint(),
                    0.18,
                    0.0,
                );
                frame.push_glass(track_rect, style);
                return;
            }
            SlidePhase::Success(_) => {
                let srgb = self.fill_rgb.unwrap_or(frame.palette.accent_green);
                frame.painter.draw_text_centered(
                    frame.underlay,
                    &self.confirmed_label,
                    track_rect,
                    14.0,
                    true,
                    contrast_ink_for_rgb(srgb, 248),
                );
            }
            SlidePhase::Error(_) => {
                let text_rect = RectF::new(
                    track_rect.x + base_thumb_w * 0.5,
                    track_rect.y,
                    track_rect.w - base_thumb_w * 0.5,
                    track_rect.h,
                );
                frame.painter.draw_text_centered(
                    frame.underlay,
                    &self.error_label,
                    text_rect,
                    13.0,
                    true,
                    rgba_from_rgb(frame.palette.accent_red, 235),
                );
            }
            SlidePhase::Idle | SlidePhase::Dragging => {
                let text_rect = RectF::new(
                    track_rect.x + base_thumb_w * 0.5,
                    track_rect.y,
                    track_rect.w - base_thumb_w * 0.5,
                    track_rect.h,
                );
                if !self.fill {
                    // Bare+Mirror 模式：提示字在拖动中段保持清晰纯白 + 1px 暗影，让水晶滑块划过文字时真实折射放大！
                    let vis = 1.0 - smoothstep(0.75, 0.96, self.progress);
                    let fade = (vis * 250.0).round() as u8;
                    let shadow_a = (vis * 132.0).round() as u8;
                    if shadow_a > 4 {
                        frame.painter.draw_text_centered(
                            frame.underlay,
                            &self.prompt,
                            RectF::new(text_rect.x, text_rect.y + 1.0, text_rect.w, text_rect.h),
                            13.5,
                            true,
                            Color::from_rgba8(15, 23, 42, shadow_a),
                        );
                    }
                    frame.painter.draw_text_centered(
                        frame.underlay,
                        &self.prompt,
                        text_rect,
                        13.5,
                        true,
                        Color::from_rgba8(255, 255, 255, fade),
                    );
                } else {
                    let vis = 1.0 - smoothstep(0.45, 0.94, self.progress);
                    let fade = (vis * 228.0).round() as u8;
                    let text_col = if frame.palette.is_light() {
                        Color::from_rgba8(42, 52, 68, fade)
                    } else {
                        Color::from_rgba8(232, 238, 246, fade)
                    };
                    frame.painter.draw_text_centered(
                        frame.underlay,
                        &self.prompt,
                        text_rect,
                        13.5,
                        true,
                        text_col,
                    );
                }
            }
        }

        // 2. 水晶可拖曳滑块（Idle 时定期轻微 hint 轻推；Dragging 时化作清澈放大镜并可选 mirror 真实光学边缘映照）
        let press = self.press_spring.value.clamp(0.0, 1.0);
        let hint_nudge = if self.hint && matches!(self.phase, SlidePhase::Idle) && self.progress < 0.01 {
            let w = ((self.hint_phase - 0.80) / 0.20).clamp(0.0, 1.0);
            (w * std::f32::consts::PI).sin() * 4.5
        } else {
            0.0
        };
        let tw = base_thumb_w * (1.0 + 0.16 * press);
        let th = (track_rect.h - pad * 2.0) * (1.0 + 0.14 * press);
        let cx = track_rect.x + pad + base_thumb_w * 0.5 + travel_w * self.progress + hint_nudge;
        let cy = track_rect.y + track_rect.h * 0.5;
        let thumb_rect = RectF::new(cx - tw * 0.5, cy - th * 0.5, tw, th);

        let sx = 1.0 + 0.08 * press;
        let mut style = pressed_lens_style(
            thumb_rect.h,
            press,
            if self.confirmed { 0.32 } else { 0.92 },
            0.09,
            frame.palette.is_light(),
            [sx, 1.0 / sx.sqrt()],
        );
        if self.mirror && press > 0.25 {
            // 真实镜面边缘光学：不画伪造彩色描边，而是增强玻璃边缘折射、RGB 色散、菲涅尔高光与暖焦散，
            // 让弧缘真实映照滑块下方的渐变色彩！
            style.refraction_px = (style.refraction_px * 1.35).min(thumb_rect.h * 0.40);
            style.rim_intensity = 0.78;
            style.dispersion = 0.18;
            style.caustic_strength = 0.16;
            style.saturation = 1.24;
        }
        let pl = self.press_light.to_press_light_vec(thumb_rect.w, thumb_rect.h);
        if pl[3] > 0.002 {
            style.press_light = pl;
        }
        if self.confirm_glow.value > 0.002 || self.press_light.value() > 0.002 {
            style.glow_amount = (0.32 * self.confirm_glow.value + 0.16 * self.press_light.value())
                .clamp(0.0, 0.42);
        }
        if frame.has_inner_layer() {
            style.inner_depth = 0.44;
        }
        frame.push_glass(thumb_rect, style);

        match self.phase {
            SlidePhase::Success(t) => {
                let srgb = self.fill_rgb.unwrap_or(frame.palette.accent_green);
                let check_p = smoothstep(0.0, 0.30, t.max(0.30));
                KitPainter::draw_check_animated(
                    frame.icon_layer(),
                    cx,
                    cy,
                    16.0,
                    check_p,
                    rgba_from_rgb(srgb, 248),
                );
            }
            _ => {
                let icon_col = if press < 0.45 {
                    if frame.palette.is_light() {
                        Color::from_rgba8(18, 22, 28, 242)
                    } else {
                        Color::from_rgba8(242, 245, 250, 242)
                    }
                } else if self.fill {
                    contrast_ink_for_rgb(fill_rgb, 248)
                } else {
                    frame.palette.ink_primary
                };
                KitPainter::draw_icon(frame.icon_layer(), self.icon, cx, cy, 16.0, icon_col);
            }
        }
    }
}

/// #8 `GlassSlider` / `RangeSlider` — 标题/滚筒数值 (`GlassCounter`)、两端图标、四尺寸 sm/md/lg/xl、按压绽放宽幅水晶透镜
#[derive(Debug, Clone)]
pub struct GlassSlider {
    pub rect: RectF,
    pub label: String,
    pub show_value: bool,
    pub min: f32,
    pub max: f32,
    pub step_val: f32,
    pub size: ControlSize,
    pub start_icon: Option<IconKind>,
    pub end_icon: Option<IconKind>,
    /// 主滑块归一化值 `0.0..=1.0`
    pub value: f32,
    /// 可选范围模式起始端（`Some(v)` 即双滑块 `RangeSlider`）
    pub range_start: Option<f32>,
    pub accent_rgb: [f32; 3],
    /// 静息磨砂覆盖度 `0..1`（默认 1.0 白胶囊；0.0 恒常清澈玻璃）
    pub rest_frost: f32,
    /// 按压透镜缩放（0.57..1.0，默认 1.0；对齐 v3.2.9 `lensScale`）
    pub lens_scale: f32,
    pub refraction: f32,
    pub dispersion: f32,
    pub rim_intensity: f32,
    pub magnification: f32,
    pub pressed_primary: bool,
    pub pressed_start: bool,
    pub press_spring: Spring1D,
    pub start_press_spring: Spring1D,
    pub velocity: f32,
    /// v3.4.8 滚筒数值计数器（`follow = true`：拖动增大向上滚、减小向下滚并带 `carried` 续转）
    pub value_counter: super::counter::GlassCounter,
}

impl GlassSlider {
    pub fn single(rect: RectF, value: f32, accent_rgb: [f32; 3]) -> Self {
        let clamped = value.clamp(0.0, 1.0);
        let init_disp = (clamped * 100.0).round() as i32;
        Self {
            rect,
            label: String::new(),
            show_value: false,
            min: 0.0,
            max: 100.0,
            step_val: 1.0,
            size: ControlSize::Sm,
            start_icon: None,
            end_icon: None,
            value: clamped,
            range_start: None,
            accent_rgb,
            rest_frost: 0.96,
            lens_scale: 1.0,
            refraction: 37.0,
            dispersion: 0.12,
            rim_intensity: 0.55,
            magnification: 0.26,
            pressed_primary: false,
            pressed_start: false,
            press_spring: Spring1D::new(0.0, PRESS_SPRING),
            start_press_spring: Spring1D::new(0.0, PRESS_SPRING),
            velocity: 0.0,
            value_counter: super::counter::GlassCounter::new(init_disp, true),
        }
    }

    pub fn range(rect: RectF, start: f32, end: f32, accent_rgb: [f32; 3]) -> Self {
        let mut s = Self::single(rect, start.max(end), accent_rgb);
        s.range_start = Some(start.min(end).clamp(0.0, 1.0));
        s
    }

    pub fn with_label(mut self, label: impl Into<String>, show_value: bool) -> Self {
        self.label = label.into();
        self.show_value = show_value;
        self.value_counter.snap(self.display_value().round() as i32);
        self
    }

    pub fn with_end_icons(mut self, start: IconKind, end: IconKind) -> Self {
        self.start_icon = Some(start);
        self.end_icon = Some(end);
        self
    }

    pub fn with_size(mut self, size: ControlSize) -> Self {
        self.size = size;
        self
    }

    pub fn with_lens_scale(mut self, lens_scale: f32) -> Self {
        self.lens_scale = lens_scale.clamp(0.57, 1.0);
        self
    }

    pub fn set_pressed(&mut self, pressed: bool) {
        self.pressed_primary = pressed;
        self.press_spring.set_target(if pressed { 1.0 } else { 0.0 });
    }

    pub fn set_value(&mut self, next: f32, dt: f32) {
        let clamped = next.clamp(0.0, 1.0);
        if dt > 1e-4 {
            self.velocity = (clamped - self.value) * self.rect.w / dt;
        }
        self.value = clamped;
        self.value_counter
            .set_value(self.display_value().round() as i32);
    }

    pub fn display_value(&self) -> f32 {
        let raw = lerp(self.min, self.max, self.value);
        if self.step_val > 0.0 {
            (raw / self.step_val).round() * self.step_val
        } else {
            raw
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.press_spring.step(dt);
        let b = self.start_press_spring.step(dt);
        let c = self.value_counter.step(dt);
        self.velocity *= (-dt * 12.0).exp();
        a || b || c || self.velocity.abs() > 1.0
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let has_header = !self.label.is_empty() || self.show_value;
        if has_header {
            let hy = self.rect.y - 22.0;
            if !self.label.is_empty() {
                frame.painter.draw_text_left(
                    frame.overlay,
                    &self.label,
                    self.rect.x,
                    hy,
                    self.rect.w - 52.0,
                    12.5,
                    true,
                    frame.palette.ink_primary,
                );
            }
            if self.show_value {
                if self.value_counter.is_animating()
                    || self.value_counter.value == self.display_value().round() as i32
                {
                    let _ = self.value_counter.render_right_aligned(
                        frame.painter,
                        frame.overlay,
                        self.rect.x + self.rect.w,
                        hy - 2.0,
                        12.5,
                        true,
                        frame.palette.ink_secondary,
                    );
                } else {
                    let vtxt = format!("{}", self.display_value().round() as i32);
                    let vw = frame.painter.measure_text_width(&vtxt, 12.5, true);
                    frame.painter.draw_text_left(
                        frame.overlay,
                        &vtxt,
                        self.rect.x + self.rect.w - vw,
                        hy,
                        vw + 8.0,
                        12.5,
                        true,
                        frame.palette.ink_secondary,
                    );
                }
            }
        }

        let cy = self.rect.y + self.rect.h * 0.5;
        let icon_pad_l = if self.start_icon.is_some() { 24.0 } else { 0.0 };
        let icon_pad_r = if self.end_icon.is_some() { 24.0 } else { 0.0 };
        if let Some(ic) = self.start_icon {
            KitPainter::draw_icon(
                frame.overlay,
                ic,
                self.rect.x + 8.0,
                cy,
                14.5,
                frame.palette.ink_secondary,
            );
        }
        if let Some(ic) = self.end_icon {
            KitPainter::draw_icon(
                frame.overlay,
                ic,
                self.rect.x + self.rect.w - 8.0,
                cy,
                14.5,
                frame.palette.ink_secondary,
            );
        }

        let track_x = self.rect.x + icon_pad_l;
        let track_w = (self.rect.w - icon_pad_l - icon_pad_r).max(32.0);
        let track_h = self.size.slider_track_height().min(self.rect.h * 0.55);
        let track = RectF::new(track_x, cy - track_h * 0.5, track_w, track_h);

        // 1. 滑轨 + 高饱和填充段 + 刻度点全部绘入 Underlay，让按下绽放的清澈水晶透镜真实放大弯曲！
        KitPainter::fill_rounded_rect(frame.underlay, track, track_h * 0.5, frame.palette.track_bg);
        for step in 1..10 {
            let tx = track_x + track_w * (step as f32 / 10.0);
            KitPainter::fill_circle(frame.underlay, tx, cy, 1.8, frame.palette.divider);
        }

        let lo = self.range_start.unwrap_or(0.0);
        let hi = self.value;
        let fill_x = track_x + track_w * lo;
        let fill_w = (track_w * (hi - lo)).max(track_h);
        KitPainter::fill_rounded_rect(
            frame.underlay,
            RectF::new(fill_x, track.y, fill_w, track_h),
            track_h * 0.5,
            rgba_from_rgb(self.accent_rgb, 240),
        );

        // 2. 渲染滑块：静息胶囊 -> 按压绽放为宽幅水晶放大镜
        let scale_k = (track_h / 8.0).clamp(1.0, 1.5);
        let ls = self.lens_scale.clamp(0.57, 1.25);
        let emit_thumb = |val: f32, press: f32, vel: f32, frame: &mut GlassFrameBuilder| {
            let cx = track_x + track_w * val;
            let rest_w = 36.0 * scale_k;
            let rest_h = 21.0 * scale_k;
            let held_w = 54.0 * scale_k * ls;
            let held_h = 32.0 * scale_k * ls;
            let tw = lerp(rest_w, held_w, press);
            let th = lerp(rest_h, held_h, press);
            let thumb_rect = RectF::new(cx - tw * 0.5, cy - th * 0.5, tw, th);
            let stretch = velocity_stretch(vel, 0.0);
            let mut style = pressed_lens_style(
                thumb_rect.h,
                press,
                self.rest_frost,
                self.magnification.min(0.18),
                frame.palette.is_light(),
                stretch,
            );
            // 物理限幅折射 <= 0.38 * thumb_h，并给予柔顺边缘抗锯齿（blur_edge = 0.55），
            // 避免 8px 轨道在 4px 边缘被 6.5× 压缩成 1px 锯齿细线或越过透镜中轴折叠！
            let max_refract = (self.refraction * ls).min(thumb_rect.h * 0.38);
            style.refraction_px = lerp(4.0, max_refract, press);
            style.bevel_ratio = lerp(0.32, 0.44, press);
            style.blur_edge = style.blur_edge.max(0.55 * press);
            style.dispersion = self.dispersion;
            style.rim_intensity = self.rim_intensity;
            frame.push_glass(thumb_rect, style);
        };

        if let Some(s) = self.range_start {
            emit_thumb(s, self.start_press_spring.value.clamp(0.0, 1.0), 0.0, frame);
        }
        emit_thumb(
            self.value,
            self.press_spring.value.clamp(0.0, 1.0),
            self.velocity,
            frame,
        );
    }
}

/// #9 `GlassSwitch` — 灰→自定义色（默认 `#3291FF`）过渡轨、越轨绽放清澈水晶镜、支持 `label` + `description` + `size`
#[derive(Debug, Clone)]
pub struct GlassSwitch {
    pub rect: RectF,
    pub on: bool,
    pub label: String,
    pub description: String,
    pub label_side: LabelSide,
    pub size: ControlSize,
    /// 开启态轨道颜色（`None` = 主题蓝 `#3291FF`；可传绿/橙/粉）
    pub color: Option<[f32; 3]>,
    pub disabled: bool,
    pub lens_scale: f32,
    pub refraction: f32,
    pub travel: Spring1D,
    pub press_spring: Spring1D,
}

impl GlassSwitch {
    pub fn new(rect: RectF, on: bool) -> Self {
        let init = if on { 1.0 } else { 0.0 };
        Self {
            rect,
            on,
            label: String::new(),
            description: String::new(),
            label_side: LabelSide::Right,
            size: ControlSize::Md,
            color: None,
            disabled: false,
            lens_scale: 1.28,
            refraction: 24.0,
            travel: Spring1D::new(init, TRAVEL_SPRING),
            press_spring: Spring1D::new(0.0, PRESS_SPRING),
        }
    }

    pub fn with_color(mut self, rgb: [f32; 3]) -> Self {
        self.color = Some(rgb);
        self
    }

    pub fn with_label(
        mut self,
        label: impl Into<String>,
        description: impl Into<String>,
        side: LabelSide,
    ) -> Self {
        self.label = label.into();
        self.description = description.into();
        self.label_side = side;
        self
    }

    pub fn toggle(&mut self) {
        if self.disabled {
            return;
        }
        self.on = !self.on;
        self.travel.set_target(if self.on { 1.0 } else { 0.0 });
    }

    pub fn set_pressed(&mut self, pressed: bool) {
        if !self.disabled {
            self.press_spring.set_target(if pressed { 1.0 } else { 0.0 });
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.travel.step(dt);
        let b = self.press_spring.step(dt);
        a || b
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let t = self.travel.value.clamp(0.0, 1.0);
        let mid_bloom = (t * std::f32::consts::PI).sin().powf(0.75);
        let press = if self.disabled {
            0.0
        } else {
            self.press_spring.value.max(mid_bloom).clamp(0.0, 1.0)
        };

        let off_rgb = if frame.palette.is_light() {
            [0.72, 0.75, 0.80]
        } else {
            [0.24, 0.28, 0.36]
        };
        let on_rgb = self.color.unwrap_or(frame.palette.accent_blue);
        let track_rgb = [
            lerp(off_rgb[0], on_rgb[0], t),
            lerp(off_rgb[1], on_rgb[1], t),
            lerp(off_rgb[2], on_rgb[2], t),
        ];
        let alpha = if self.disabled { 120 } else { 240 };
        KitPainter::fill_rounded_rect(
            frame.underlay,
            self.rect,
            self.rect.h * 0.5,
            rgba_from_rgb(track_rgb, alpha),
        );

        let cy = self.rect.y + self.rect.h * 0.5;
        KitPainter::stroke_line(
            frame.underlay,
            self.rect.x + 12.0,
            cy - 4.5,
            self.rect.x + 12.0,
            cy + 4.5,
            1.8,
            Color::from_rgba8(255, 255, 255, (t * 200.0).round() as u8),
        );
        KitPainter::stroke_circle(
            frame.underlay,
            self.rect.x + self.rect.w - 13.0,
            cy,
            4.0,
            1.6,
            Color::from_rgba8(255, 255, 255, ((1.0 - t) * 160.0).round() as u8),
        );

        let pad = 3.0;
        let rest_h = self.rect.h - pad * 2.0;
        let rest_w = rest_h * 1.32;
        let kw = lerp(rest_w, rest_w * self.lens_scale, press);
        let kh = lerp(rest_h, rest_h * (0.92 + 0.20 * self.lens_scale), press);
        let travel_span = (self.rect.w - pad * 2.0 - rest_w).max(0.0);
        let cx = self.rect.x + pad + rest_w * 0.5 + travel_span * t;
        let knob_rect = RectF::new(cx - kw * 0.5, cy - kh * 0.5, kw, kh);

        let stretch = velocity_stretch(self.travel.velocity * 120.0, 0.0);
        let mut style = pressed_lens_style(
            knob_rect.h,
            press,
            0.96,
            0.16,
            frame.palette.is_light(),
            stretch,
        );
        style.refraction_px = lerp(4.0, self.refraction.min(knob_rect.h * 0.38), press);
        style.bevel_ratio = lerp(0.32, 0.42, press);
        style.blur_edge = style.blur_edge.max(0.45 * press);
        frame.push_glass(knob_rect, style);

        if !self.label.is_empty() {
            let (lx, max_w) = match self.label_side {
                LabelSide::Right => (self.rect.x + self.rect.w + 12.0, 180.0),
                LabelSide::Left => (self.rect.x - 140.0, 128.0),
            };
            let title_y = if self.description.is_empty() {
                self.rect.y + (self.rect.h - 15.5) * 0.5
            } else {
                self.rect.y + 1.0
            };
            frame.painter.draw_text_left(
                frame.overlay,
                &self.label,
                lx,
                title_y,
                max_w,
                13.5,
                true,
                if self.disabled {
                    frame.palette.ink_muted
                } else {
                    frame.palette.ink_primary
                },
            );
            if !self.description.is_empty() {
                frame.painter.draw_text_left(
                    frame.overlay,
                    &self.description,
                    lx,
                    title_y + 16.0,
                    max_w,
                    11.5,
                    false,
                    frame.palette.ink_secondary,
                );
            }
        }
    }
}

/// #10 `GlassCheckbox` 外形：圆角方框或圆形
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CheckboxShape {
    #[default]
    Rounded,
    Circle,
}

/// #10 `GlassCheckbox` — 18/22/28px 恒常清澈水晶玻璃帽（方/圆双形态）折射底层彩色底与自绘对勾
#[derive(Debug, Clone)]
pub struct GlassCheckbox {
    pub origin: (f32, f32),
    pub size: ControlSize,
    pub shape: CheckboxShape,
    pub label: String,
    pub description: String,
    pub color: Option<[f32; 3]>,
    pub checked: bool,
    pub disabled: bool,
    pub swell: f32,
    pub check_spring: Spring1D,
    pub press_spring: Spring1D,
}

impl GlassCheckbox {
    pub fn new(
        origin: (f32, f32),
        size: ControlSize,
        label: impl Into<String>,
        checked: bool,
    ) -> Self {
        Self {
            origin,
            size,
            shape: CheckboxShape::Rounded,
            label: label.into(),
            description: String::new(),
            color: None,
            checked,
            disabled: false,
            swell: 1.18,
            check_spring: Spring1D::new(if checked { 1.0 } else { 0.0 }, PRESS_SPRING),
            press_spring: Spring1D::new(0.0, PRESS_SPRING),
        }
    }

    pub fn with_shape(mut self, shape: CheckboxShape) -> Self {
        self.shape = shape;
        self
    }

    pub fn with_color(mut self, rgb: [f32; 3]) -> Self {
        self.color = Some(rgb);
        self
    }

    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    pub fn toggle(&mut self) {
        if self.disabled {
            return;
        }
        self.checked = !self.checked;
        self.check_spring
            .set_target(if self.checked { 1.0 } else { 0.0 });
    }

    pub fn set_pressed(&mut self, pressed: bool) {
        if !self.disabled {
            self.press_spring.set_target(if pressed { 1.0 } else { 0.0 });
        }
    }

    pub fn box_rect(&self) -> RectF {
        let s = self.size.checkbox_size();
        RectF::new(self.origin.0, self.origin.1, s, s)
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.check_spring.step(dt);
        let b = self.press_spring.step(dt);
        a || b
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let press = if self.disabled {
            0.0
        } else {
            self.press_spring.value.clamp(0.0, 1.0)
        };
        let chk = self.check_spring.value.clamp(0.0, 1.0);
        let base = self.box_rect();
        let sc = lerp(1.0, self.swell, press);
        let r = base.scaled_from_center(sc, sc);
        let radius = match self.shape {
            CheckboxShape::Rounded => r.w * 0.30,
            CheckboxShape::Circle => r.w * 0.50,
        };
        let box_rgb = self.color.unwrap_or(frame.palette.accent_blue);

        // 1. 勾选底色绘制于 Underlay；勾选白勾在启用「玻璃夹层」时嵌入 uInnerContent（depth=0.42），
        // 保持底色折射、白勾清晰悬于玻璃内部并由顶层菲涅尔高光轻覆！
        let use_inner = frame.has_inner_layer();
        if chk > 0.02 {
            let inner = r.inset(0.25, 0.25);
            let alpha = ((if self.disabled { 135.0 } else { 248.0 }) * chk).round() as u8;
            KitPainter::fill_rounded_rect(
                frame.underlay,
                inner,
                (radius - 0.2).max(2.0),
                rgba_from_rgb(box_rgb, alpha),
            );
            let (cx, cy) = r.center();
            let check_target: &mut tiny_skia::Pixmap = match frame.inner.as_deref_mut() {
                Some(ipx) => ipx,
                None => frame.underlay,
            };
            KitPainter::draw_check_animated(
                check_target,
                cx,
                cy,
                r.w * 0.58,
                chk,
                Color::from_rgba8(255, 255, 255, (chk * 255.0).round() as u8),
            );
        } else {
            KitPainter::stroke_rounded_rect(
                frame.underlay,
                r.inset(0.5, 0.5),
                radius,
                1.2,
                frame.palette.track_border,
            );
        }

        // 2. 恒常清澈水晶玻璃帽（按尺寸比例收敛折射与斜角，彻底消除 18–22px 小方框边缘锯齿与双环伪影）
        let mut style = GlassStyle::crystal_clear_button(
            r.h,
            frame.palette.clear_glass_tint(),
            0.03 + 0.03 * press,
            press,
        );
        style.corner_radius = radius;
        style.corner_radii = [radius; 4];
        style.blur_lod = 0.0;
        style.blur_edge = 0.0;
        style.refraction_px = (r.h * 0.14) + 1.8 * press;
        style.bevel_ratio = 0.28;
        style.magnification = 0.08 * press;
        style.dispersion = 0.05;
        style.inner_shading = 0.35;
        style.rim_intensity = 0.50;
        style.caustic_strength = 0.05;
        style.shadow_bleed_px = 12.0;
        style.shadow_alpha = 0.10;
        if chk > 0.02 && use_inner {
            style.inner_depth = 0.42;
        }
        if chk > 0.5 {
            style.outline_rgba = [0.0, 0.0, 0.0, 0.0];
            style.outline_width_px = 0.0;
        } else {
            style.outline_rgba = if frame.palette.is_light() {
                [0.0, 0.0, 0.0, 0.14]
            } else {
                [1.0, 1.0, 1.0, 0.24]
            };
            style.outline_width_px = 0.85;
        }
        frame.push_glass(r, style);

        if !self.label.is_empty() {
            let fs = self.size.font_size().min(14.0);
            let ty = if self.description.is_empty() {
                base.y + (base.h - fs * 1.18) * 0.5
            } else {
                base.y - 2.0
            };
            frame.painter.draw_text_left(
                frame.overlay,
                &self.label,
                base.x + base.w + 10.0,
                ty,
                220.0,
                fs,
                false,
                if self.disabled {
                    frame.palette.ink_muted
                } else {
                    frame.palette.ink_primary
                },
            );
            if !self.description.is_empty() {
                frame.painter.draw_text_left(
                    frame.overlay,
                    &self.description,
                    base.x + base.w + 10.0,
                    ty + 16.0,
                    220.0,
                    11.5,
                    false,
                    frame.palette.ink_secondary,
                );
            }
        }
    }
}

//! #22 `GlassCounter`（滚筒数字计数器，v3.4.8）与 `NumberPop`（逐位数字弹出，v3.4.7）
//!
//! 逐行对齐 `bilalgursen/liquid-glass` `glass-counter.tsx`（Spinning Counter）：
//! - 精确 `REEL` 物理常数（130ms/位、90ms 列错峰、`cubic-bezier(0.35, -0.02, 0.43, 1)`、`50°` 滚筒步进角）；
//! - 完整 `carried` 连续拖拽续转（滚筒转动中途数值继续变化时从当前角度无缝续转，绝不跳回静止态）；
//! - `follow` 方向追随（Slider 拖拽增大向上滚、减小向下滚；普通计数器恒向正向滚）；
//! - 落定预拉（`anticDur=100ms, anticScale=0.94, anticLift=0.125em`）+ 阻尼回弹波 `exp(-3s)·cos(3πs)·(1-s)` 冲过 `1.03×` 落定。

use std::f32::consts::PI;

use tiny_skia::{Color, Pixmap};

use crate::canvas::KitPainter;
use crate::physics::{cubic_bezier_y, lerp, smoothstep, Spring1D, POP_SPRING_QUICK};
use crate::theme::RectF;

/// 上游 `REEL` 精确参数（`glass-counter.tsx`）
pub mod reel_constants {
    pub const STEP_DUR: f32 = 0.130;
    pub const STAGGER: f32 = 0.090;
    pub const EASE: [f32; 4] = [0.35, -0.02, 0.43, 1.0];
    pub const SIDE_SCALE: f32 = 0.70;
    pub const SIDE_OFFSET: f32 = 0.52;
    pub const SIDE_OPACITY: f32 = 0.17;
    pub const CENTER_SCALE: f32 = 0.90;
    pub const ANTIC_DUR: f32 = 0.100;
    pub const ANTIC_SCALE: f32 = 0.94;
    pub const ANTIC_LIFT: f32 = 0.125;
    pub const LAND_DUR: f32 = 0.740;
    pub const LAND_PEAK: f32 = 1.03;

    pub const STEP_RAD: f32 = 50.0 * std::f32::consts::PI / 180.0;
    pub const ENTER_S: f32 = 0.120;
    pub const FADE_END: f32 = 1.8;
    pub const LAND_AT: f32 = 0.6;
    pub const ARRIVE_AT: f32 = 0.29;
    pub const CLEAR_S: f32 = 0.200;
    /// `wave(s) = exp(-3s) * cos(3πs) * (1 - s)` 的精确谷底幅值（`s ≈ 0.303`, `-wave ≈ 0.2735`）
    pub const WAVE_TROUGH: f32 = 0.273_51;
}

/// 阻尼落定波（`s ∈ [0..1]`）：从 1 过零反弹至负谷（冲过 `landPeak`）再收敛于 0
#[inline]
pub fn counter_landing_wave(s: f32) -> f32 {
    if s >= 1.0 {
        0.0
    } else {
        let s = s.max(0.0);
        (-3.0 * s).exp() * (3.0 * PI * s).cos() * (1.0 - s)
    }
}

#[derive(Debug, Clone, Copy)]
struct DigitLook {
    angle: f32,
    scale: f32,
    back_alpha: f32,
}

#[derive(Debug, Clone, Copy)]
struct LandingState {
    scale: f32,
    lift_em: f32,
    opacity: f32,
    arrive: f32,
}

#[derive(Debug, Clone)]
struct ReelColumn {
    digit: u8,
    pos: f32,
    from: f32,
    total: f32,
    dir: f32,
    start_time: f32,
    carried: bool,
    land_at: Option<f32>,
    land_from: Option<DigitLook>,
    done: bool,
    spread: f32,
    middle_scale: f32,
    land: Option<LandingState>,
}

impl ReelColumn {
    fn at_rest(digit: u8) -> Self {
        Self {
            digit,
            pos: digit as f32,
            from: digit as f32,
            total: 0.0,
            dir: 1.0,
            start_time: 0.0,
            carried: false,
            land_at: None,
            land_from: None,
            done: true,
            spread: 0.0,
            middle_scale: 1.0,
            land: None,
        }
    }

    fn look(dist: f32, middle: f32) -> DigitLook {
        let step = reel_constants::STEP_RAD;
        let angle = (dist * step).min(PI * 0.5);
        let cos_step = step.cos();
        let face = (angle.cos() - cos_step) / (1.0 - cos_step);
        let back_alpha = if dist <= 1.0 {
            1.0 + (reel_constants::SIDE_OPACITY - 1.0) * dist
        } else {
            (reel_constants::SIDE_OPACITY
                * (1.0 - (dist - 1.0) / (reel_constants::FADE_END - 1.0)))
                .max(0.0)
        };
        DigitLook {
            angle,
            scale: reel_constants::SIDE_SCALE + (middle - reel_constants::SIDE_SCALE) * face,
            back_alpha,
        }
    }

    fn step_at(&mut self, t: f32) -> bool {
        if self.done {
            return false;
        }
        let local = t - self.start_time;
        if local <= 0.0 {
            return true;
        }
        let share = if self.total > 0.0 {
            local / (self.total * reel_constants::STEP_DUR)
        } else {
            1.0
        };
        let eased = if self.carried {
            share.clamp(0.0, 1.0)
        } else {
            let e = reel_constants::EASE;
            cubic_bezier_y(share.clamp(0.0, 1.0), e[0], e[1], e[2], e[3])
        };
        let left = (self.total * (1.0 - eased)).max(0.0);
        self.pos = self.from + self.dir * (self.total - left);
        let enter = if self.carried {
            1.0
        } else {
            (local / reel_constants::ENTER_S).clamp(0.0, 1.0)
        };
        if self.land_at.is_none() && left < reel_constants::LAND_AT {
            self.land_at = Some(t);
        }
        let since = self.land_at.map(|la| t - la).unwrap_or(-1.0);
        if since >= reel_constants::ANTIC_DUR + reel_constants::LAND_DUR {
            self.pos = self.digit as f32;
            self.done = true;
            self.spread = 0.0;
            self.middle_scale = 1.0;
            self.land = None;
            return false;
        }
        let middle = 1.0 + (reel_constants::CENTER_SCALE - 1.0) * enter;
        let mut spread = enter;
        let mut land = None;
        if since >= 0.0 {
            let from_look = *self
                .land_from
                .get_or_insert_with(|| Self::look(left, middle));
            let arrive = 1.0
                - smoothstep(
                    0.0,
                    reel_constants::ANTIC_DUR
                        + reel_constants::LAND_DUR * reel_constants::ARRIVE_AT,
                    since,
                );
            if since < reel_constants::ANTIC_DUR {
                let a = smoothstep(0.0, reel_constants::ANTIC_DUR, since);
                land = Some(LandingState {
                    scale: lerp(from_look.scale, reel_constants::ANTIC_SCALE, a),
                    lift_em: -reel_constants::ANTIC_LIFT * a,
                    opacity: lerp(from_look.back_alpha, 1.0, a),
                    arrive,
                });
            } else {
                let sp = since - reel_constants::ANTIC_DUR;
                let sn = (sp / reel_constants::LAND_DUR).clamp(0.0, 1.0);
                let w = counter_landing_wave(sn);
                let scale = if sn < (1.0 / 6.0) {
                    1.0 + (reel_constants::ANTIC_SCALE - 1.0) * w
                } else {
                    1.0 - ((reel_constants::LAND_PEAK - 1.0) * w) / reel_constants::WAVE_TROUGH
                };
                land = Some(LandingState {
                    scale,
                    lift_em: -reel_constants::ANTIC_LIFT * w,
                    opacity: 1.0,
                    arrive,
                });
                spread = 1.0 - (sp / reel_constants::CLEAR_S).clamp(0.0, 1.0);
            }
        }
        self.spread = spread;
        self.middle_scale = middle;
        self.land = land;
        true
    }
}

#[derive(Debug, Clone)]
enum CounterToken {
    Digit(ReelColumn),
    Literal(char),
}

/// #22 `GlassCounter` — 滚筒数字计数器（对齐 `bilalgursen/liquid-glass` v3.4.8）
#[derive(Debug, Clone)]
pub struct GlassCounter {
    pub value: i32,
    /// `true` = 随数值方向增升减降（Slider 拖拽）；`false` = 恒向正向滚（常规计数器）
    pub follow: bool,
    pub prefix: String,
    pub suffix: String,
    clock_sec: f32,
    tokens: Vec<CounterToken>,
}

impl GlassCounter {
    pub fn new(initial: i32, follow: bool) -> Self {
        let mut c = Self {
            value: initial,
            follow,
            prefix: String::new(),
            suffix: String::new(),
            clock_sec: 0.0,
            tokens: Vec::new(),
        };
        c.tokens = Self::build_rest_tokens(&c.format_text(initial));
        c
    }

    pub fn with_affixes(mut self, prefix: impl Into<String>, suffix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self.suffix = suffix.into();
        self.tokens = Self::build_rest_tokens(&self.format_text(self.value));
        self
    }

    fn format_text(&self, v: i32) -> String {
        format!("{}{}{}", self.prefix, v, self.suffix)
    }

    pub fn formatted_text(&self) -> String {
        self.format_text(self.value)
    }

    fn build_rest_tokens(text: &str) -> Vec<CounterToken> {
        text.chars()
            .map(|ch| {
                if let Some(d) = ch.to_digit(10) {
                    CounterToken::Digit(ReelColumn::at_rest(d as u8))
                } else {
                    CounterToken::Literal(ch)
                }
            })
            .collect()
    }

    /// 更新目标数值：保留正在转动列的 `carried` 连续角速度，按右对齐列顺序逐位启动滚筒
    pub fn set_value(&mut self, next: i32) {
        if next == self.value {
            return;
        }
        let dir = if self.follow && next < self.value {
            -1.0
        } else {
            1.0
        };
        let old_cols: Vec<ReelColumn> = self
            .tokens
            .iter()
            .filter_map(|t| match t {
                CounterToken::Digit(col) => Some(col.clone()),
                CounterToken::Literal(_) => None,
            })
            .collect();

        let next_text = self.format_text(next);
        let new_digit_count = next_text.chars().filter(|c| c.is_ascii_digit()).count();
        let now = self.clock_sec;
        let mut next_tokens = Vec::with_capacity(next_text.len());
        let mut digit_idx = 0usize;

        for ch in next_text.chars() {
            if let Some(d_u32) = ch.to_digit(10) {
                let target_digit = d_u32 as u8;
                let from_end = new_digit_count - 1 - digit_idx;
                let was = old_cols
                    .len()
                    .checked_sub(1 + from_end)
                    .and_then(|idx| old_cols.get(idx));

                let mut col = ReelColumn::at_rest(target_digit);
                let carried_col = was.filter(|w| !w.done);
                let carried = carried_col.is_some();
                if let Some(w) = carried_col {
                    if w.digit == target_digit && w.start_time <= now {
                        // 正在前往同一目标数字：原样续转
                        col = w.clone();
                        col.done = false;
                        col.step_at(now);
                        next_tokens.push(CounterToken::Digit(col));
                        digit_idx += 1;
                        continue;
                    }
                }
                let from = if let Some(w) = carried_col {
                    let p = w.pos;
                    ((p % 10.0) + 10.0) % 10.0
                } else {
                    was.map(|w| w.digit as f32).unwrap_or(0.0)
                };
                let mut col_dir = dir;
                let mut total = (((target_digit as f32 - from) * col_dir) % 10.0 + 10.0) % 10.0;
                if carried && total > 9.5 {
                    col_dir = -col_dir;
                    total = 10.0 - total;
                }
                col.from = from;
                col.pos = from;
                col.dir = col_dir;
                col.total = total;
                col.carried = carried;
                col.start_time = if carried {
                    now
                } else {
                    now + (digit_idx as f32) * reel_constants::STAGGER
                };
                col.done = !carried && (from - target_digit as f32).abs() < 1e-4;
                if col.done {
                    col.pos = target_digit as f32;
                } else if carried {
                    col.step_at(now + 0.0001);
                }
                next_tokens.push(CounterToken::Digit(col));
                digit_idx += 1;
            } else {
                next_tokens.push(CounterToken::Literal(ch));
            }
        }
        self.value = next;
        self.tokens = next_tokens;
    }

    pub fn snap(&mut self, value: i32) {
        self.value = value;
        self.tokens = Self::build_rest_tokens(&self.format_text(value));
    }

    pub fn is_animating(&self) -> bool {
        self.tokens.iter().any(|t| match t {
            CounterToken::Digit(c) => !c.done,
            CounterToken::Literal(_) => false,
        })
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        self.clock_sec += dt;
        let t = self.clock_sec;
        let mut running = false;
        for tok in &mut self.tokens {
            if let CounterToken::Digit(col) = tok {
                if col.step_at(t) {
                    running = true;
                }
            }
        }
        running
    }

    /// 将当前滚筒数字绘制在右对齐区域 `[right_x - width, top_y]`（适合 Slider / Tabs 右侧实时读数）
    #[allow(clippy::too_many_arguments)]
    pub fn render_right_aligned(
        &self,
        painter: &mut KitPainter,
        pixmap: &mut Pixmap,
        right_x: f32,
        top_y: f32,
        font_size: f32,
        bold: bool,
        color: Color,
    ) -> RectF {
        let digit_w = (painter.measure_text_width("0", font_size, bold)).max(font_size * 0.62);
        let total_w: f32 = self
            .tokens
            .iter()
            .map(|t| match t {
                CounterToken::Digit(_) => digit_w,
                CounterToken::Literal(ch) => {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    painter.measure_text_width(s, font_size, bold).max(font_size * 0.36)
                }
            })
            .sum();
        let start_x = right_x - total_w;
        self.render_left_aligned(painter, pixmap, start_x, top_y, font_size, bold, color)
    }

    /// 将当前滚筒数字绘制在左对齐起点 `(start_x, top_y)`，严格裁切在 `1.35em` 滚筒视窗内
    #[allow(clippy::too_many_arguments)]
    pub fn render_left_aligned(
        &self,
        painter: &mut KitPainter,
        pixmap: &mut Pixmap,
        start_x: f32,
        top_y: f32,
        font_size: f32,
        bold: bool,
        color: Color,
    ) -> RectF {
        let digit_w = (painter.measure_text_width("0", font_size, bold)).max(font_size * 0.62);
        let cell_h = (font_size * 1.32).max(16.0);
        let clip_top = top_y - font_size * 0.12;
        let clip_bot = top_y + cell_h + font_size * 0.12;
        let radius = (reel_constants::SIDE_OFFSET * font_size) / reel_constants::STEP_RAD.sin();
        let base_alpha = color.alpha();

        let mut cursor_x = start_x;
        let mut digit_buf = [0u8; 1];

        for tok in &self.tokens {
            match tok {
                CounterToken::Literal(ch) => {
                    let mut buf = [0u8; 4];
                    let s = ch.encode_utf8(&mut buf);
                    let w = painter
                        .measure_text_width(s, font_size, bold)
                        .max(font_size * 0.36);
                    painter.draw_text_centered(
                        pixmap,
                        s,
                        RectF::new(cursor_x, top_y, w, cell_h),
                        font_size,
                        bold,
                        color,
                    );
                    cursor_x += w;
                }
                CounterToken::Digit(col) => {
                    if col.done {
                        digit_buf[0] = b'0' + (col.digit % 10);
                        let s = std::str::from_utf8(&digit_buf).unwrap_or("0");
                        painter.draw_text_centered(
                            pixmap,
                            s,
                            RectF::new(cursor_x, top_y, digit_w, cell_h),
                            font_size,
                            bold,
                            color,
                        );
                    } else {
                        for d in 0u8..10u8 {
                            let mut p = ((d as f32 - col.pos) % 10.0 + 10.0) % 10.0;
                            if p > 5.0 {
                                p -= 10.0;
                            }
                            let dist = p.abs();
                            if dist >= reel_constants::FADE_END {
                                continue;
                            }
                            let look = ReelColumn::look(dist, col.middle_scale);
                            let mut y_off =
                                (if p < 0.0 { 1.0 } else { -1.0 }) * radius * look.angle.sin();
                            let away = ((dist - 0.3) / 0.5).clamp(0.0, 1.0);
                            let mut opacity = look.back_alpha * (1.0 - (1.0 - col.spread) * away);
                            let mut scale = look.scale;
                            if let Some(land) = col.land {
                                if d == col.digit {
                                    y_off = y_off * land.arrive + land.lift_em * font_size;
                                    scale = land.scale;
                                    opacity = land.opacity;
                                }
                            }
                            if opacity <= 0.02 {
                                continue;
                            }
                            let col_a = Color::from_rgba(
                                color.red(),
                                color.green(),
                                color.blue(),
                                (base_alpha * opacity).clamp(0.0, 1.0),
                            )
                            .unwrap_or(color);
                            digit_buf[0] = b'0' + d;
                            let s = std::str::from_utf8(&digit_buf).unwrap_or("0");
                            let cy = top_y + cell_h * 0.5 + y_off;
                            let clip_rect = RectF::new(
                                cursor_x - digit_w * 0.4,
                                clip_top,
                                digit_w * 1.8,
                                (clip_bot - clip_top).max(1.0),
                            );
                            painter.draw_text_drum_row(
                                pixmap,
                                s,
                                cursor_x + digit_w * 0.5,
                                cy,
                                font_size,
                                bold,
                                scale.clamp(0.55, 1.15),
                                col_a,
                                clip_rect,
                            );
                        }
                    }
                    cursor_x += digit_w;
                }
            }
        }
        RectF::new(
            start_x - 4.0,
            clip_top - 2.0,
            (cursor_x - start_x) + 8.0,
            (clip_bot - clip_top) + 4.0,
        )
    }
}

/// 辅助组件：`NumberPop`（逐位数字弹簧弹入，对齐 v3.4.7 `number-pop.tsx`）
#[derive(Debug, Clone)]
pub struct NumberPop {
    pub value: i32,
    pub prev_value: i32,
    pub progress: Spring1D,
    pub direction: f32,
}

impl NumberPop {
    pub fn new(initial: i32) -> Self {
        Self {
            value: initial,
            prev_value: initial,
            progress: Spring1D::new(1.0, POP_SPRING_QUICK),
            direction: 1.0,
        }
    }

    pub fn set_value(&mut self, next: i32) {
        if next == self.value {
            return;
        }
        self.prev_value = self.value;
        self.direction = if next > self.value { 1.0 } else { -1.0 };
        self.value = next;
        self.progress.snap(0.0);
        self.progress.set_target(1.0);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.progress.step(dt)
    }
}

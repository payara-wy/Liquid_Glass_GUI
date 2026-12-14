//! 输入、搜索与折叠家族组件（1:1 复刻 `liquidglass.onemorethink.dev/docs`）：
//! 15. `GlassSearch` — 最多 4 枚多层搜索液滴（每枚内置对应 Layer 图标 + 字段尾部回缩让位）；
//!     输入后水滴融回、行内淡灰自动补全、顶部图层筛选 Chip 栏、向下流淌展开结果与空态 `"No results"`
//! 16. `GlassInput` — 三尺寸 sm/md/lg、前后饰件（图标或 `https://` / `.com`）、可关闭清除水滴（尾部回缩）、
//!     精确 200ms `[0,-2,2,-2,2,0]` 水平抖动 + 底部弹簧浮起 `GlassInputError` 校验报错胶囊
//! 18. `GlassAccordion` — `Pills`（闭合态紧凑胶囊随内容宽度 + 展开同步扩宽增高 450ms/300ms + 可选 `Prev`/`Next`/`Close` 圆形玻璃钮）
//!     与 `Tiles`（弹簧超调 `bounce` + 10px 物理分离 + 独立四角圆角）

use smithay_liquid_glass::{GlassDroplet, GlassMorphBlob, GlassStyle};
use tiny_skia::Color;

use crate::canvas::{IconKind, KitPainter};
use crate::physics::{
    accordion_ease, bud_constants, input_shake_x, lerp, BudChainState, GlassTempo, Spring1D,
    DROPLET_IN_SPRING, DROPLET_OUT_SPRING, PRESS_SPRING,
};
use crate::theme::{rgba_from_rgb, ControlSize, GlassFrameBuilder, RectF};

/// `GlassSearch` 单个搜索图层定义（静息时芽生为带对应图标的尾部液滴，输入后化作顶部筛选 Chip）
#[derive(Debug, Clone)]
pub struct SearchLayer {
    pub label: String,
    pub icon: IconKind,
    pub loading: bool,
}

impl SearchLayer {
    pub fn new(label: impl Into<String>, icon: IconKind) -> Self {
        Self {
            label: label.into(),
            icon,
            loading: false,
        }
    }
}

/// #15 `GlassSearch` — 多层 4 液滴搜索框（含行内自动补全、层筛选 Chip、117ms+50ms+20ms 链式芽生与流淌结果列表）
#[derive(Debug, Clone)]
pub struct GlassSearch {
    pub rect: RectF,
    pub query: String,
    pub placeholder: String,
    /// 行内最佳匹配自动补全后缀（例如输入 `"v"` 淡灰补全 `"ulkan glass"`）
    pub completion: Option<String>,
    pub layers: Vec<SearchLayer>,
    /// 当前锁定的单层索引（点击水滴或 Chip 后显示在输入框内）
    pub active_layer: Option<usize>,
    pub results: Vec<(IconKind, String, String)>,
    pub empty_label: String,
    pub tempo: GlassTempo,
    /// `0.0` = 静息展示尾部 4 枚图层水滴链；`1.0` = 水滴吸回并流淌展开结果面板
    pub expand_spring: Spring1D,
    /// 严格对齐 `engine.ts` `BUD` 的 5 弹簧交错芽生状态机（117ms 回缩 → 首滴 → +50ms/+20ms 串吐）
    pub bud_chain: BudChainState,
    pub pulse_phase: f32,
}

impl GlassSearch {
    pub fn new(
        rect: RectF,
        placeholder: impl Into<String>,
        query: impl Into<String>,
        results: Vec<(IconKind, String, String)>,
    ) -> Self {
        let q = query.into();
        let expanded = !q.is_empty();
        let tempo = GlassTempo::Default;
        let layers = vec![
            SearchLayer::new("Apps", IconKind::Grid),
            SearchLayer::new("Files", IconKind::Folder),
            SearchLayer::new("People", IconKind::Users),
            SearchLayer::new("Actions", IconKind::Zap),
        ];
        let count = layers.len().min(4);
        Self {
            rect,
            query: q,
            placeholder: placeholder.into(),
            completion: None,
            layers,
            active_layer: None,
            results,
            empty_label: "No results".into(),
            tempo,
            expand_spring: Spring1D::new(if expanded { 1.0 } else { 0.0 }, tempo.popup_spring()),
            bud_chain: BudChainState::new(count, !expanded),
            pulse_phase: 0.0,
        }
    }

    pub fn with_layers(mut self, layers: Vec<SearchLayer>) -> Self {
        self.bud_chain.count = layers.len().min(4);
        self.layers = layers;
        self
    }

    pub fn with_completion(mut self, completion: impl Into<String>) -> Self {
        self.completion = Some(completion.into());
        self
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        let empty = self.query.is_empty();
        self.expand_spring.set_target(if empty { 0.0 } else { 1.0 });
        self.bud_chain.count = self.layers.len().min(4);
        self.bud_chain.set_budded(empty);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.pulse_phase += dt * 2.4;
        let a = self.expand_spring.step(dt);
        let b = self.bud_chain.step(dt);
        a || b
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let p = self.expand_spring.value.clamp(0.0, 1.0);
        let light = frame.palette.is_light();
        let bud_body = self.bud_chain.body_retract();
        let count = self.layers.len().min(4);

        // 静息芽生水滴时，输入框右端先由 `budBody (9, 0.6)` 平滑回缩 117ms 腾出空间（保底 120px 输入宽度）
        let droplet_diam = self.rect.h * 0.84;
        let droplet_span = if count > 0 {
            count as f32 * (droplet_diam + 5.0) + 4.0
        } else {
            0.0
        };
        let retracted_w = (self.rect.w - droplet_span * bud_body).max(120.0);
        let field_rect = RectF::new(self.rect.x, self.rect.y, retracted_w, self.rect.h);

        let mut style = GlassStyle::crystal_clear_button(
            field_rect.h,
            frame.palette.clear_glass_tint(),
            if light { 0.24 } else { 0.17 },
            0.0,
        );
        style.blur_lod = if light { 1.3 } else { 1.9 };
        style.outline_rgba = if light {
            [0.0, 0.0, 0.0, 0.11]
        } else {
            [1.0, 1.0, 1.0, 0.17]
        };
        style.outline_width_px = 0.9;

        // 1. 静息/芽生中：最多 4 枚图层液滴按 `117ms -> +50ms -> +20ms` 交错从 `0.35x` 胀大抽离并带 `from=0.5` 串吐位移
        let mut drop_centers = [(0.0f32, 0.0f32, 0.0f32); 4];
        if count > 0 {
            let mut target_xs = [0.0f32; 4];
            let mut base_rs = [0.0f32; 4];
            let mut offset_x = field_rect.w * 0.5 + 7.0;
            for i in 0..count {
                let base_r = (field_rect.h * 0.42 - i as f32 * 1.4).max(11.0);
                base_rs[i] = base_r;
                target_xs[i] = offset_x + base_r;
                offset_x += base_r * 2.0 + 5.0;
            }
            let soft_cap = (bud_constants::SOFTNESS * field_rect.h).max(6.0);
            for (i, slot) in style.droplets.iter_mut().take(count).enumerate() {
                let ev = self.bud_chain.eval_droplet(i);
                if ev.scale <= 0.01 {
                    continue;
                }
                let base_r = base_rs[i];
                let wave = (self.pulse_phase - i as f32 * 0.65).sin() * 1.2 * ev.alpha;
                let r = base_r * ev.scale;
                let start_x = if i == 0 {
                    field_rect.w * 0.5 - 6.0
                } else {
                    lerp(target_xs[0], target_xs[i], bud_constants::FROM)
                };
                let dx = start_x + (target_xs[i] - start_x) * ev.travel;
                let dy = wave;
                let melt_k = if i == 0 {
                    (soft_cap * 1.15 * ev.bridge).max(4.5 * ev.scale)
                } else {
                    (soft_cap * 0.85 * ev.bridge).max(3.5 * ev.scale)
                };
                *slot = GlassDroplet {
                    dx,
                    dy,
                    radius: r,
                    melt_k,
                };
                drop_centers[i] = (dx, dy, ev.alpha);
            }
        }

        // 2. 输入展开态（p > 0.04）：包含顶部图层筛选 Chip 栏 + 结果列表
        let chips_h = if !self.layers.is_empty() { 30.0 } else { 0.0 };
        let row_h = 33.0;
        let rows_count = self.results.len().max(1);
        let res_h = chips_h + rows_count as f32 * row_h + 12.0;
        let cur_h = lerp(field_rect.h * 0.6, res_h, p);
        let gap = lerp(0.0, 10.0, p);
        let res_rect = RectF::new(
            self.rect.x,
            self.rect.y + self.rect.h + gap,
            self.rect.w,
            cur_h,
        );
        if p > 0.04 {
            style.blob = GlassMorphBlob {
                dx: (self.rect.w - field_rect.w) * 0.5,
                dy: field_rect.h * 0.5 + gap + cur_h * 0.5,
                width: self.rect.w,
                height: cur_h,
                radius: 18.0,
                melt_k: lerp(22.0, 11.0, p),
                neck_x: 0.0,
                neck_width: lerp(54.0, 32.0, p),
            };
        }

        // 首条命中项背板绘于 Underlay 供结果面板玻璃折射
        if p > 0.5 && !self.results.is_empty() {
            let first = RectF::new(
                res_rect.x + 6.0,
                res_rect.y + 6.0 + chips_h,
                res_rect.w - 12.0,
                row_h - 2.0,
            );
            KitPainter::fill_rounded_rect(
                frame.underlay,
                first,
                10.0,
                rgba_from_rgb(frame.palette.accent_blue, 34),
            );
        }

        if frame.has_inner_layer() {
            style.inner_depth = 0.46;
        }
        frame.push_glass(field_rect, style);

        // 搜索图标入夹层 + 可选当前锁定图层胶囊 + 输入文本 + 行内淡灰自动补全
        let cy = field_rect.y + field_rect.h * 0.5;
        let search_ink = frame.palette.ink_secondary;
        KitPainter::draw_icon(
            frame.icon_layer(),
            IconKind::Search,
            field_rect.x + 19.0,
            cy,
            14.0,
            search_ink,
        );
        let mut text_x = field_rect.x + 34.0;
        if let Some(layer) = self.active_layer.and_then(|i| self.layers.get(i)) {
            let lw = frame.painter.measure_text_width(&layer.label, 11.5, true) + 14.0;
            let pill = RectF::new(text_x, field_rect.y + 8.0, lw, field_rect.h - 16.0);
            KitPainter::fill_rounded_rect(
                frame.overlay,
                pill,
                pill.h * 0.5,
                rgba_from_rgb(frame.palette.accent_blue, 42),
            );
            frame.painter.draw_text_centered(
                frame.overlay,
                &layer.label,
                pill,
                11.5,
                true,
                rgba_from_rgb(frame.palette.accent_blue, 245),
            );
            text_x += lw + 7.0;
        }
        let ty = field_rect.y + (field_rect.h - 16.0) * 0.5;
        if self.query.is_empty() {
            frame.painter.draw_text_left(
                frame.overlay,
                &self.placeholder,
                text_x,
                ty,
                (field_rect.x + field_rect.w - text_x - 10.0).max(20.0),
                13.5,
                false,
                frame.palette.ink_muted,
            );
        } else {
            frame.painter.draw_text_left(
                frame.overlay,
                &self.query,
                text_x,
                ty,
                (field_rect.x + field_rect.w - text_x - 10.0).max(20.0),
                13.5,
                true,
                frame.palette.ink_primary,
            );
            if let Some(comp) = &self.completion {
                let suffix = if comp.to_lowercase().starts_with(&self.query.to_lowercase()) {
                    &comp[self.query.len()..]
                } else {
                    comp.as_str()
                };
                if !suffix.is_empty() {
                    let qw = frame.painter.measure_text_width(&self.query, 13.5, true);
                    frame.painter.draw_text_left(
                        frame.overlay,
                        suffix,
                        text_x + qw,
                        ty,
                        (field_rect.x + field_rect.w - text_x - qw - 10.0).max(10.0),
                        13.5,
                        false,
                        frame.palette.ink_muted,
                    );
                }
            }
        }

        // 静息/芽生每枚水滴内绘制各自图层图标（Apps / Files / People / Actions），直接嵌入水滴玻璃夹层！
        if count > 0 {
            let (cx, cy) = field_rect.center();
            for (i, layer) in self.layers.iter().take(count).enumerate() {
                let (dx, dy, alpha) = drop_centers[i];
                if alpha > 0.05 {
                    let a = (alpha.clamp(0.0, 1.0) * 230.0).round() as u8;
                    let col = if light {
                        Color::from_rgba8(54, 62, 76, a)
                    } else {
                        Color::from_rgba8(216, 228, 246, a)
                    };
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        layer.icon,
                        cx + dx,
                        cy + dy,
                        12.5,
                        col,
                    );
                }
            }
        }

        // 展开后的图层筛选 Chips + 结果行（或 "No results"）
        if p > 0.40 {
            let a = (((p - 0.40) / 0.60).clamp(0.0, 1.0) * 240.0).round() as u8;
            let ink = if light {
                Color::from_rgba8(20, 25, 34, a)
            } else {
                Color::from_rgba8(242, 248, 255, a)
            };
            let muted = if light {
                Color::from_rgba8(96, 106, 122, a)
            } else {
                Color::from_rgba8(164, 180, 202, a)
            };

            if !self.layers.is_empty() && res_rect.h > 36.0 {
                let mut chip_x = res_rect.x + 10.0;
                let chip_y = res_rect.y + 7.0;
                for (li, layer) in self.layers.iter().enumerate() {
                    let tw = frame.painter.measure_text_width(&layer.label, 11.0, true);
                    let cw = tw + 26.0;
                    if chip_x + cw > res_rect.x + res_rect.w - 8.0 {
                        break;
                    }
                    let cr = RectF::new(chip_x, chip_y, cw, 22.0);
                    let is_act = self.active_layer == Some(li);
                    let bg = if is_act {
                        rgba_from_rgb(frame.palette.accent_blue, (a as f32 * 0.24) as u8)
                    } else if light {
                        Color::from_rgba8(15, 23, 42, (a as f32 * 0.06) as u8)
                    } else {
                        Color::from_rgba8(255, 255, 255, (a as f32 * 0.09) as u8)
                    };
                    KitPainter::fill_rounded_rect(frame.overlay, cr, 11.0, bg);
                    let fg = if is_act {
                        rgba_from_rgb(frame.palette.accent_blue, a)
                    } else {
                        muted
                    };
                    KitPainter::draw_icon(
                        frame.overlay,
                        layer.icon,
                        cr.x + 11.0,
                        cr.y + cr.h * 0.5,
                        10.5,
                        fg,
                    );
                    frame.painter.draw_text_left(
                        frame.overlay,
                        &layer.label,
                        cr.x + 20.0,
                        cr.y + 4.5,
                        tw + 6.0,
                        11.0,
                        is_act,
                        fg,
                    );
                    chip_x += cw + 5.0;
                }
            }

            if self.results.is_empty() {
                frame.painter.draw_text_centered(
                    frame.overlay,
                    &self.empty_label,
                    RectF::new(res_rect.x, res_rect.y + chips_h, res_rect.w, row_h),
                    12.5,
                    false,
                    muted,
                );
            } else {
                let accent_blue = frame.palette.accent_blue;
                for (i, (icon, title, tag)) in self.results.iter().enumerate() {
                    let ry = res_rect.y + 6.0 + chips_h + i as f32 * row_h;
                    if ry + row_h - 4.0 > res_rect.y + res_rect.h {
                        break;
                    }
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        *icon,
                        res_rect.x + 22.0,
                        ry + row_h * 0.5,
                        13.5,
                        if i == 0 {
                            rgba_from_rgb(accent_blue, a)
                        } else {
                            ink
                        },
                    );
                    frame.painter.draw_text_left(
                        frame.overlay,
                        title,
                        res_rect.x + 38.0,
                        ry + (row_h - 15.5) * 0.5,
                        res_rect.w - 118.0,
                        13.0,
                        i == 0,
                        ink,
                    );
                    let tw = frame.painter.measure_text_width(tag, 11.0, false);
                    frame.painter.draw_text_left(
                        frame.overlay,
                        tag,
                        res_rect.x + res_rect.w - 14.0 - tw,
                        ry + (row_h - 13.0) * 0.5,
                        tw + 6.0,
                        11.0,
                        false,
                        muted,
                    );
                }
            }
        }
    }
}

/// `GlassInput` 内置前后饰件（图标或固定文本，如 `https://` / `.com`）
#[derive(Debug, Clone)]
pub enum InputAdornment {
    Icon(IconKind),
    Text(String),
}

/// #16 `GlassInput` — 前后饰件 + 尾部回缩捏出 `×` 清除液滴 + 200ms `[0,-2,2,-2,2,0]` 抖动 + 浮起 `GlassInputError` 报错胶囊
#[derive(Debug, Clone)]
pub struct GlassInput {
    pub label: String,
    pub rect: RectF,
    pub size: ControlSize,
    pub value: String,
    pub placeholder: String,
    pub start_adornment: Option<InputAdornment>,
    pub end_adornment: Option<InputAdornment>,
    pub clearable: bool,
    pub focused: bool,
    pub invalid: bool,
    /// `GlassInputError` 校验报错浮起胶囊文案
    pub error_message: Option<String>,
    /// `0.0` = 无清除液滴；`1.0` = `×` 液滴自右侧捏出悬浮
    pub clear_drop_spring: Spring1D,
    /// 报错浮起胶囊弹簧（`0.0..=1.0`，带微超调）
    pub error_pill_spring: Spring1D,
    /// 非法抖动进度 `0.0..=1.0`（总长 200ms）
    pub shake_progress: f32,
}

impl GlassInput {
    pub fn new(
        rect: RectF,
        placeholder: impl Into<String>,
        value: impl Into<String>,
        invalid: bool,
    ) -> Self {
        let v = value.into();
        let has_text = !v.is_empty();
        Self {
            label: String::new(),
            rect,
            size: ControlSize::Md,
            value: v,
            placeholder: placeholder.into(),
            start_adornment: None,
            end_adornment: None,
            clearable: true,
            focused: false,
            invalid,
            error_message: None,
            clear_drop_spring: Spring1D::new(
                if has_text { 1.0 } else { 0.0 },
                if has_text {
                    DROPLET_OUT_SPRING
                } else {
                    DROPLET_IN_SPRING
                },
            ),
            error_pill_spring: Spring1D::new(if invalid { 1.0 } else { 0.0 }, PRESS_SPRING),
            shake_progress: if invalid { 0.25 } else { 0.0 },
        }
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    pub fn with_start(mut self, adornment: InputAdornment) -> Self {
        self.start_adornment = Some(adornment);
        self
    }

    pub fn with_end(mut self, adornment: InputAdornment) -> Self {
        self.end_adornment = Some(adornment);
        self
    }

    pub fn with_clearable(mut self, clearable: bool) -> Self {
        self.clearable = clearable;
        if !clearable {
            self.clear_drop_spring.snap(0.0);
        }
        self
    }

    pub fn with_error_message(mut self, msg: impl Into<String>) -> Self {
        self.error_message = Some(msg.into());
        self.invalid = true;
        self.error_pill_spring.snap(1.0);
        self
    }

    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        let show = self.clearable && !self.value.is_empty();
        self.clear_drop_spring.params = if show {
            DROPLET_OUT_SPRING
        } else {
            DROPLET_IN_SPRING
        };
        self.clear_drop_spring.set_target(if show { 1.0 } else { 0.0 });
    }

    pub fn trigger_invalid_shake(&mut self, msg: Option<String>) {
        self.invalid = true;
        self.shake_progress = 0.001;
        if let Some(m) = msg {
            self.error_message = Some(m);
        }
        self.error_pill_spring.set_target(1.0);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.clear_drop_spring.step(dt);
        let b = self.error_pill_spring.step(dt);
        let mut c = false;
        if self.shake_progress > 0.0 && self.shake_progress < 1.0 {
            self.shake_progress = (self.shake_progress + dt / 0.20).min(1.0); // 200ms 精确时长
            c = true;
        }
        a || b || c
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let light = frame.palette.is_light();
        let shake_dx = if self.invalid && self.shake_progress > 0.0 && self.shake_progress < 1.0 {
            input_shake_x(self.shake_progress)
        } else {
            0.0
        };
        let drop_p = if self.clearable {
            self.clear_drop_spring.value.clamp(0.0, 1.0)
        } else {
            0.0
        };

        // 校验失败时整个 Field（含 label、输入框、报错胶囊）整体水平抖动
        if !self.label.is_empty() {
            frame.painter.draw_text_left(
                frame.overlay,
                &self.label,
                self.rect.x + 12.0 + shake_dx,
                self.rect.y - 22.0,
                self.rect.w,
                12.5,
                true,
                frame.palette.ink_primary,
            );
        }

        // 当捏出 `×` 清除液滴时，本体右缘平滑回缩以保持总宽平衡
        let retract = drop_p * (self.rect.h * 0.22);
        let r = RectF::new(
            self.rect.x + shake_dx,
            self.rect.y,
            (self.rect.w - retract).max(96.0),
            self.rect.h,
        );

        let mut style = GlassStyle::field_or_surface(
            r.h * 0.5,
            frame.palette.clear_glass_tint(),
            if light { 0.28 } else { 0.18 },
            1.5,
            light,
        );
        style.outline_width_px = if self.focused || self.invalid { 1.35 } else { 0.95 };
        style.outline_rgba = if self.invalid {
            [1.0, 0.23, 0.19, 0.72]
        } else if self.focused {
            [0.0, 0.48, 1.0, 0.58]
        } else if light {
            [0.0, 0.0, 0.0, 0.14]
        } else {
            [1.0, 1.0, 1.0, 0.20]
        };

        let drop_r = r.h * 0.42;
        if drop_p > 0.03 {
            let dx = lerp(r.w * 0.5 - 4.0, r.w * 0.5 + 8.0 + drop_r, drop_p);
            let bridge = (drop_p * std::f32::consts::PI).sin().max(0.28);
            style.droplets[0] = GlassDroplet {
                dx,
                dy: 0.0,
                radius: drop_r * lerp(0.75, 1.0, drop_p),
                melt_k: 19.0 * bridge,
            };
        }

        let has_inner_icon = matches!(self.start_adornment, Some(InputAdornment::Icon(_)))
            || matches!(self.end_adornment, Some(InputAdornment::Icon(_)))
            || drop_p > 0.35;
        if has_inner_icon && frame.has_inner_layer() {
            style.inner_depth = 0.46;
        }
        frame.push_glass(r, style);

        // Start / End 前后饰件（图标入夹层，文本留顶层 overlay）
        let cy = r.y + r.h * 0.5;
        let ty = r.y + (r.h - 16.0) * 0.5;
        let mut left_pad = 16.0;
        let ink_muted = frame.palette.ink_muted;
        if let Some(start) = &self.start_adornment {
            match start {
                InputAdornment::Icon(ic) => {
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        *ic,
                        r.x + 19.0,
                        cy,
                        14.0,
                        ink_muted,
                    );
                    left_pad = 35.0;
                }
                InputAdornment::Text(prefix) => {
                    let pw = frame.painter.measure_text_width(prefix, 13.0, false);
                    frame.painter.draw_text_left(
                        frame.overlay,
                        prefix,
                        r.x + 14.0,
                        ty,
                        pw + 4.0,
                        13.0,
                        false,
                        ink_muted,
                    );
                    left_pad = 18.0 + pw;
                }
            }
        }
        let mut right_pad = 16.0;
        if let Some(end) = &self.end_adornment {
            match end {
                InputAdornment::Icon(ic) => {
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        *ic,
                        r.x + r.w - 19.0,
                        cy,
                        14.0,
                        ink_muted,
                    );
                    right_pad = 34.0;
                }
                InputAdornment::Text(suffix) => {
                    let sw = frame.painter.measure_text_width(suffix, 13.0, false);
                    frame.painter.draw_text_left(
                        frame.overlay,
                        suffix,
                        r.x + r.w - 14.0 - sw,
                        ty,
                        sw + 4.0,
                        13.0,
                        false,
                        ink_muted,
                    );
                    right_pad = 20.0 + sw;
                }
            }
        }

        let (txt, col) = if self.value.is_empty() {
            (self.placeholder.as_str(), frame.palette.ink_muted)
        } else {
            (self.value.as_str(), frame.palette.ink_primary)
        };
        let tx = r.x + left_pad;
        let max_tw = (r.w - left_pad - right_pad).max(24.0);
        frame
            .painter
            .draw_text_left(frame.overlay, txt, tx, ty, max_tw, 13.5, false, col);

        if self.focused {
            let tw = if self.value.is_empty() {
                0.0
            } else {
                frame.painter.measure_text_width(&self.value, 13.5, false)
            };
            let cx = (tx + tw + 2.0).min(r.x + r.w - right_pad);
            KitPainter::stroke_line(
                frame.overlay,
                cx,
                r.y + 10.0,
                cx,
                r.y + r.h - 10.0,
                1.6,
                rgba_from_rgb(frame.palette.accent_blue, 240),
            );
        }

        if drop_p > 0.35 {
            let (cx, cy) = r.center();
            let d0 = style.droplets[0];
            let a = (((drop_p - 0.35) / 0.65).clamp(0.0, 1.0) * 225.0).round() as u8;
            let ic = if light {
                Color::from_rgba8(48, 56, 68, a)
            } else {
                Color::from_rgba8(232, 240, 250, a)
            };
            KitPainter::draw_icon(frame.icon_layer(), IconKind::CloseX, cx + d0.dx, cy, 11.5, ic);
        }

        // `GlassInputError` — 校验报错浮起红胶囊（自下方弹簧上浮并微超调）
        if let Some(err_msg) = &self.error_message {
            let ep = self.error_pill_spring.value.clamp(0.0, 1.15);
            if ep > 0.05 {
                let ep01 = ep.clamp(0.0, 1.0);
                let ew = (frame.painter.measure_text_width(err_msg, 11.5, true) + 28.0)
                    .min(self.rect.w);
                let eh = 26.0;
                let pill_y = r.y + r.h + 7.0 + (1.0 - ep01) * 8.0;
                let pill_r = RectF::new(r.x + 2.0, pill_y, ew, eh)
                    .scaled_from_center(lerp(0.92, 1.0, ep), lerp(0.92, 1.0, ep));
                let bg = rgba_from_rgb(
                    frame.palette.accent_red,
                    (ep01 * if light { 232.0 } else { 220.0 }).round() as u8,
                );
                KitPainter::fill_rounded_rect(frame.overlay, pill_r, eh * 0.5, bg);
                frame.painter.draw_text_centered(
                    frame.overlay,
                    err_msg,
                    pill_r,
                    11.5,
                    true,
                    Color::from_rgba8(255, 255, 255, (ep01 * 250.0).round() as u8),
                );
            }
        }
    }
}

/// #18 `GlassAccordion` — 双形态手风琴：
/// - `Pills`：闭合态紧凑宽度胶囊，展开同步扩宽增高（450ms / 300ms Quick）+ 可选 `Prev`/`Next`/`Close` 圆形玻璃导航钮
/// - `Tiles`：弹簧超调展开（`bounce: true` ~10% 超调）+ 10px 物理分离 + 独立四角圆角
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccordionVariant {
    Pills,
    Tiles,
}

#[derive(Debug, Clone)]
pub struct AccordionItem {
    pub title: String,
    pub body: String,
    pub open: bool,
    pub disabled: bool,
    /// `Pills` 三次贝塞尔时间进度 `0.0..=1.0`
    pub progress: f32,
    /// `Tiles` 物理弹簧展开进度（`bounce: true` 时可微超调 > 1.0）
    pub spring: Spring1D,
}

#[derive(Debug, Clone)]
pub struct GlassAccordion {
    pub variant: AccordionVariant,
    pub origin: (f32, f32),
    pub width: f32,
    pub multiple: bool,
    pub collapsible: bool,
    pub bounce: bool,
    pub show_pill_nav: bool,
    pub tempo: GlassTempo,
    pub items: Vec<AccordionItem>,
}

impl GlassAccordion {
    pub fn new(
        variant: AccordionVariant,
        origin: (f32, f32),
        width: f32,
        items: Vec<(&str, &str, bool)>,
    ) -> Self {
        let tempo = GlassTempo::Default;
        let spring_p = tempo.accordion_tiles_spring(true);
        Self {
            variant,
            origin,
            width,
            multiple: false,
            collapsible: true,
            bounce: true,
            show_pill_nav: false,
            tempo,
            items: items
                .into_iter()
                .map(|(t, b, open)| AccordionItem {
                    title: t.into(),
                    body: b.into(),
                    open,
                    disabled: false,
                    progress: if open { 1.0 } else { 0.0 },
                    spring: Spring1D::new(if open { 1.0 } else { 0.0 }, spring_p),
                })
                .collect(),
        }
    }

    pub fn with_pill_nav(mut self, show: bool) -> Self {
        self.show_pill_nav = show;
        self
    }

    pub fn with_bounce(mut self, bounce: bool) -> Self {
        self.bounce = bounce;
        let sp = self.tempo.accordion_tiles_spring(bounce);
        for it in &mut self.items {
            it.spring.params = sp;
        }
        self
    }

    pub fn with_tempo(mut self, tempo: GlassTempo) -> Self {
        self.tempo = tempo;
        let sp = tempo.accordion_tiles_spring(self.bounce);
        for it in &mut self.items {
            it.spring.params = sp;
        }
        self
    }

    pub fn toggle(&mut self, idx: usize) {
        if idx >= self.items.len() || self.items[idx].disabled {
            return;
        }
        let next_open = !self.items[idx].open;
        if !next_open && !self.collapsible {
            let open_count = self.items.iter().filter(|i| i.open).count();
            if open_count <= 1 {
                return;
            }
        }
        if next_open && !self.multiple {
            for (i, it) in self.items.iter_mut().enumerate() {
                if i != idx {
                    it.open = false;
                    it.spring.set_target(0.0);
                }
            }
        }
        self.items[idx].open = next_open;
        self.items[idx].spring.set_target(if next_open { 1.0 } else { 0.0 });
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for it in &mut self.items {
            match self.variant {
                AccordionVariant::Pills => {
                    let target = if it.open { 1.0 } else { 0.0 };
                    let dur = self.tempo.accordion_pill_duration(it.open);
                    let speed = 1.0 / dur;
                    if (it.progress - target).abs() > 0.002 {
                        if it.progress < target {
                            it.progress = (it.progress + dt * speed).min(target);
                        } else {
                            it.progress = (it.progress - dt * speed).max(target);
                        }
                        it.spring.snap(it.progress);
                        moving = true;
                    }
                }
                AccordionVariant::Tiles => {
                    if it.spring.step(dt) {
                        it.progress = it.spring.value.clamp(0.0, 1.0);
                        moving = true;
                    }
                }
            }
        }
        moving
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let light = frame.palette.is_light();
        let n = self.items.len();
        let has_open = self.items.iter().any(|i| i.open || i.progress > 0.05);
        let nav_offset_x = if self.variant == AccordionVariant::Pills && self.show_pill_nav && has_open {
            42.0
        } else {
            0.0
        };
        let list_x = self.origin.0 + nav_offset_x;
        let card_w = (self.width - nav_offset_x).max(120.0);

        let mut cursor_y = self.origin.1;
        let collapsed_h = 38.0;
        let expanded_extra = 48.0;

        for (i, item) in self.items.iter().enumerate() {
            let e_raw = match self.variant {
                AccordionVariant::Pills => accordion_ease(item.progress),
                AccordionVariant::Tiles => item.spring.value,
            };
            let e = e_raw.clamp(0.0, 1.0);
            let prev_e = if i > 0 {
                match self.variant {
                    AccordionVariant::Pills => accordion_ease(self.items[i - 1].progress),
                    AccordionVariant::Tiles => self.items[i - 1].spring.value.clamp(0.0, 1.0),
                }
            } else {
                0.0
            };
            let next_e = if i + 1 < n {
                match self.variant {
                    AccordionVariant::Pills => accordion_ease(self.items[i + 1].progress),
                    AccordionVariant::Tiles => self.items[i + 1].spring.value.clamp(0.0, 1.0),
                }
            } else {
                0.0
            };

            if i > 0 {
                cursor_y += match self.variant {
                    AccordionVariant::Pills => 8.0,
                    AccordionVariant::Tiles => lerp(2.0, 10.0, e.max(prev_e)),
                };
            }

            // Pills：闭合态宽度仅贴合标题文字，展开时宽度与高度一同成长为卡片！
            // Tiles：满宽堆叠，展开高度支持 bounce 微超调！
            let cur_w = match self.variant {
                AccordionVariant::Pills => {
                    let pill_w = (frame.painter.measure_text_width(&item.title, 13.0, true) + 46.0)
                        .clamp(92.0, card_w);
                    lerp(pill_w, card_w, e)
                }
                AccordionVariant::Tiles => card_w,
            };
            let h = (collapsed_h + expanded_extra * e_raw).max(collapsed_h * 0.90);
            let rect = RectF::new(list_x, cursor_y, cur_w, h);

            let corners = match self.variant {
                AccordionVariant::Pills => {
                    let r = lerp(collapsed_h * 0.5, 22.0, e);
                    [r; 4]
                }
                AccordionVariant::Tiles => {
                    let top_r = if i == 0 {
                        18.0
                    } else {
                        lerp(4.0, 16.0, e.max(prev_e))
                    };
                    let bot_r = if i + 1 == n {
                        18.0
                    } else {
                        lerp(4.0, 16.0, e.max(next_e))
                    };
                    [top_r, top_r, bot_r, bot_r]
                }
            };

            let mut style = GlassStyle::field_or_surface(
                corners[0].max(corners[2]),
                frame.palette.clear_glass_tint(),
                if light { lerp(0.24, 0.38, e) } else { lerp(0.16, 0.24, e) },
                lerp(1.2, 2.2, e),
                light,
            );
            style.corner_radii = corners;
            style.refraction_px = lerp(18.0, 22.0, e);
            if frame.has_inner_layer() {
                style.inner_depth = 0.45;
            }
            frame.push_glass(rect, style);

            // 标题 + 右侧指示箭头
            let title_ink = if item.disabled {
                frame.palette.ink_muted
            } else {
                frame.palette.ink_primary
            };
            frame.painter.draw_text_left(
                frame.overlay,
                &item.title,
                rect.x + 16.0,
                rect.y + (collapsed_h - 15.5) * 0.5,
                rect.w - 40.0,
                13.0,
                true,
                title_ink,
            );
            let chev_ink = frame.palette.ink_secondary;
            KitPainter::draw_icon(
                frame.icon_layer(),
                if e > 0.5 {
                    IconKind::ChevronDown
                } else {
                    IconKind::ChevronRight
                },
                rect.x + rect.w - 17.0,
                rect.y + collapsed_h * 0.5,
                11.5,
                chev_ink,
            );

            // 展开正文（渐现）
            if e > 0.35 {
                let a = (((e - 0.35) / 0.65).clamp(0.0, 1.0) * 218.0).round() as u8;
                let col = if light {
                    Color::from_rgba8(68, 76, 88, a)
                } else {
                    Color::from_rgba8(192, 206, 226, a)
                };
                frame.painter.draw_text_left(
                    frame.overlay,
                    &item.body,
                    rect.x + 16.0,
                    rect.y + collapsed_h + 1.0,
                    rect.w - 30.0,
                    11.8,
                    false,
                    col,
                );
            }

            cursor_y += h;
        }

        // Pills 形态打开卡片时，左侧绘制 `GlassAccordionPrevious`(↑) / `Next`(↓) 与右上 `Close`(×) 圆形玻璃微钮
        if self.variant == AccordionVariant::Pills && self.show_pill_nav && has_open {
            let mid_y = (self.origin.1 + cursor_y) * 0.5;
            let nav_ink = frame.palette.ink_primary;
            let pill_inner = if frame.has_inner_layer() { 0.45 } else { 0.0 };
            for (icon, y_off) in [(IconKind::ChevronUp, -20.0f32), (IconKind::ChevronDown, 20.0)] {
                let br = RectF::new(self.origin.0, mid_y + y_off - 15.0, 30.0, 30.0);
                let mut bs = GlassStyle::crystal_clear_button(
                    30.0,
                    frame.palette.clear_glass_tint(),
                    if light { 0.30 } else { 0.18 },
                    0.0,
                );
                bs.inner_depth = pill_inner;
                frame.push_glass(br, bs);
                let (cx, cy) = br.center();
                KitPainter::draw_icon(frame.icon_layer(), icon, cx, cy, 12.5, nav_ink);
            }
            let close_r = RectF::new(list_x + card_w - 28.0, self.origin.1 - 32.0, 26.0, 26.0);
            let mut cs = GlassStyle::crystal_clear_button(
                26.0,
                frame.palette.clear_glass_tint(),
                if light { 0.30 } else { 0.18 },
                0.0,
            );
            cs.inner_depth = pill_inner;
            frame.push_glass(close_r, cs);
            let (cx, cy) = close_r.center();
            KitPainter::draw_icon(
                frame.icon_layer(),
                IconKind::CloseX,
                cx,
                cy,
                11.0,
                nav_ink,
            );
        }
    }
}

//! 弹层与菜单家族组件（1:1 复刻 `liquidglass.onemorethink.dev/docs` 三大 `GlassPopup` 动效）：
//! 11. `GlassSelect` — `stretch` 动效：触发器与列表同体拉丝细颈 → 断开回弹（`parted` + recoil jolt）→ 列表落定磨砂、错峰入场，支持 `label`/`placeholder`/`disabled`
//! 12. `GlassDropdownMenu` — 双动效：`Stretch`（颈部拉丝）与 `OverCenter` / `OverEdge`（触发钮原地展开为居中/贴边菜单）+ `from: Top/Bottom`
//! 13. `GlassPopover` — `morph` 动效：`over: Center/Edge`、`from: Bottom/Top` 轻抛超调展开、圆角后至、描述文字 + Quiet/Solid `GlassPopoverClose` 行动钮
//! 14. `GlassMenu` — `grow` 动效：触发钮玻璃沿四向（`Bottom`/`Top`/`Left`/`Right`）倾泻成长为完整菜单（前沿快于后沿）+ 可展开侧边子菜单 `Submenu` + 复选/单选/快捷键/危险项

use smithay_liquid_glass::{GlassMorphBlob, GlassStyle};
use tiny_skia::Color;

use crate::canvas::{IconKind, KitPainter};
use crate::physics::{lerp, smoothstep, GlassTempo, Spring1D};
use crate::theme::{
    contrast_ink_for_rgb, rgba_from_rgb, GlassFrameBuilder, PopupFrom, PopupOver, PopupSide, RectF,
};

/// `GlassSelect` 单个选项（支持 `disabled` 灰置跳过）
#[derive(Debug, Clone)]
pub struct SelectOption {
    pub label: String,
    pub disabled: bool,
}

impl SelectOption {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            disabled: true,
        }
    }
}

/// #11 `GlassSelect` — 液态细颈拉伸断开选择器（支持 `label`、`placeholder`、禁用项、`parted` 断开回弹与 `tempo`）
#[derive(Debug, Clone)]
pub struct GlassSelect {
    pub label: String,
    pub placeholder: String,
    pub trigger_rect: RectF,
    pub options: Vec<SelectOption>,
    pub selected: Option<usize>,
    pub disabled: bool,
    pub open: bool,
    pub tempo: GlassTempo,
    pub open_spring: Spring1D,
    pub hovered_option: Option<usize>,
}

impl GlassSelect {
    pub fn new(trigger_rect: RectF, options: Vec<String>, selected: usize, open: bool) -> Self {
        let opts: Vec<SelectOption> = options.into_iter().map(SelectOption::new).collect();
        let sel = if selected < opts.len() {
            Some(selected)
        } else {
            None
        };
        Self::with_options(trigger_rect, opts, sel, open)
    }

    pub fn with_options(
        trigger_rect: RectF,
        options: Vec<SelectOption>,
        selected: Option<usize>,
        open: bool,
    ) -> Self {
        let tempo = GlassTempo::Default;
        Self {
            label: String::new(),
            placeholder: "Choose an option".into(),
            trigger_rect,
            options,
            selected,
            disabled: false,
            open,
            tempo,
            open_spring: Spring1D::new(if open { 1.0 } else { 0.0 }, tempo.popup_spring()),
            hovered_option: None,
        }
    }

    pub fn with_label(mut self, label: impl Into<String>, placeholder: impl Into<String>) -> Self {
        self.label = label.into();
        self.placeholder = placeholder.into();
        self
    }

    pub fn with_tempo(mut self, tempo: GlassTempo) -> Self {
        self.tempo = tempo;
        self.open_spring.params = tempo.popup_spring();
        self
    }

    pub fn set_open(&mut self, open: bool) {
        if self.disabled {
            return;
        }
        self.open = open;
        self.open_spring.set_target(if open { 1.0 } else { 0.0 });
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.open_spring.step(dt)
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let p = self.open_spring.value.clamp(0.0, 1.15);
        let p01 = p.clamp(0.0, 1.0);
        let light = frame.palette.is_light();

        if !self.label.is_empty() {
            frame.painter.draw_text_left(
                frame.overlay,
                &self.label,
                self.trigger_rect.x + 4.0,
                self.trigger_rect.y - 22.0,
                self.trigger_rect.w,
                12.5,
                true,
                frame.palette.ink_primary,
            );
        }

        let row_h = 34.0;
        let list_h = (self.options.len() as f32 * row_h + 12.0).max(40.0);
        let list_w = self.trigger_rect.w.max(180.0);

        // 上游 stretch -> snap -> recoil jolt：
        // - p <= 0.88: 触发器与下拉列表经 `GlassMorphBlob` 同体液态拉丝，颈部峰值收窄
        // - p > 0.88: 颈部断开（`parted`），触发器保留 Button 玻璃，列表落定 Card 磨砂并伴随轻微回弹抖动
        let parted = p01 >= 0.92;
        let jolt = if parted {
            let jt = ((p01 - 0.92) / 0.08).clamp(0.0, 1.0);
            (jt * std::f32::consts::PI).sin() * 2.4
        } else {
            0.0
        };

        let height_ease = (p01 * 1.25).clamp(0.0, 1.0);
        let cur_list_h = lerp(self.trigger_rect.h * 0.75, list_h, height_ease);
        let gap = lerp(0.0, 11.0, p01) + jolt;
        let trig_rect = RectF::new(
            self.trigger_rect.x,
            self.trigger_rect.y - jolt * 0.35,
            self.trigger_rect.w,
            self.trigger_rect.h,
        );
        let list_rect = RectF::new(
            self.trigger_rect.x,
            self.trigger_rect.y + self.trigger_rect.h + gap,
            list_w,
            cur_list_h,
        );

        let mut trig_style = GlassStyle::crystal_clear_button(
            trig_rect.h,
            frame.palette.clear_glass_tint(),
            if light { 0.22 } else { 0.16 },
            p01 * 0.18,
        );
        trig_style.blur_lod = if light { 1.4 } else { 2.0 };
        trig_style.outline_rgba = if light {
            [0.0, 0.0, 0.0, 0.10]
        } else {
            [1.0, 1.0, 1.0, 0.16]
        };
        trig_style.outline_width_px = 0.85;

        // 选中/悬停高亮项绘于 Underlay，让玻璃透镜折射它
        if p01 > 0.35 {
            for (i, opt) in self.options.iter().enumerate() {
                if opt.disabled {
                    continue;
                }
                let row = RectF::new(
                    list_rect.x + 6.0,
                    list_rect.y + 6.0 + i as f32 * row_h,
                    list_rect.w - 12.0,
                    row_h - 2.0,
                );
                if row.y + row.h > list_rect.y + list_rect.h + 2.0 {
                    break;
                }
                if self.hovered_option == Some(i) || self.selected == Some(i) {
                    let alpha = if self.hovered_option == Some(i) { 46 } else { 28 };
                    KitPainter::fill_rounded_rect(
                        frame.underlay,
                        row,
                        10.0,
                        rgba_from_rgb(frame.palette.accent_blue, alpha),
                    );
                }
            }
        }

        let sel_inner = if frame.has_inner_layer() { 0.46 } else { 0.0 };
        trig_style.inner_depth = sel_inner;
        if p01 > 0.04 && !parted {
            let neck_bridge = (1.0 - (p01 - 0.82).max(0.0) * 6.5).clamp(0.22, 1.0);
            let melt_k = lerp(34.0, 22.0, p01) * neck_bridge;
            let neck_w = lerp(52.0, 24.0, p01);
            trig_style.blob = GlassMorphBlob {
                dx: (list_w - trig_rect.w) * 0.5,
                dy: trig_rect.h * 0.5 + gap + cur_list_h * 0.5,
                width: list_w,
                height: cur_list_h,
                radius: 18.0,
                melt_k,
                neck_x: 0.0,
                neck_width: neck_w,
            };
            frame.push_glass(trig_rect, trig_style);
        } else {
            frame.push_glass(trig_rect, trig_style);
            if parted {
                // 颈部断开后列表独立落定为 Card 磨砂玻璃（无额外高光，细腻边线与柔和投影）
                let mut list_style = GlassStyle::field_or_surface(
                    18.0,
                    frame.palette.clear_glass_tint(),
                    if light { 0.42 } else { 0.24 },
                    2.4,
                    light,
                );
                list_style.inner_depth = sel_inner;
                frame.push_glass(list_rect, list_style);
            }
        }

        // 触发器文字（支持 placeholder）+ 下拉箭头入夹层
        let (cur_label, trig_col) = match self.selected.and_then(|i| self.options.get(i)) {
            Some(opt) => (opt.label.as_str(), frame.palette.ink_primary),
            None => (self.placeholder.as_str(), frame.palette.ink_muted),
        };
        frame.painter.draw_text_left(
            frame.overlay,
            cur_label,
            trig_rect.x + 16.0,
            trig_rect.y + (trig_rect.h - 16.5) * 0.5,
            trig_rect.w - 42.0,
            14.0,
            self.selected.is_some(),
            if self.disabled {
                frame.palette.ink_muted
            } else {
                trig_col
            },
        );
        let chev_col = frame.palette.ink_secondary;
        KitPainter::draw_icon(
            frame.icon_layer(),
            IconKind::ChevronDown,
            trig_rect.x + trig_rect.w - 18.0,
            trig_rect.y + trig_rect.h * 0.5,
            13.0,
            chev_col,
        );

        // 错峰入场选项文字（模拟 `--glass-i` 队列顺序显现）与勾选
        if p01 > 0.28 {
            for (i, opt) in self.options.iter().enumerate() {
                let row_y = list_rect.y + 6.0 + i as f32 * row_h;
                if row_y + row_h - 4.0 > list_rect.y + list_rect.h {
                    break;
                }
                let item_delay = (i as f32 * 0.06).min(0.24);
                let item_p = ((p01 - 0.28 - item_delay) / (0.62 - item_delay).max(0.2)).clamp(0.0, 1.0);
                let text_a = (item_p * if opt.disabled { 115.0 } else { 242.0 }).round() as u8;
                let slide_y = (1.0 - item_p) * 5.0;
                let is_sel = self.selected == Some(i);
                let col = if opt.disabled {
                    if light {
                        Color::from_rgba8(110, 118, 130, text_a)
                    } else {
                        Color::from_rgba8(148, 162, 182, text_a)
                    }
                } else if is_sel {
                    if light {
                        rgba_from_rgb(frame.palette.accent_blue, text_a)
                    } else {
                        Color::from_rgba8(248, 252, 255, text_a)
                    }
                } else if light {
                    Color::from_rgba8(22, 27, 36, text_a)
                } else {
                    Color::from_rgba8(240, 246, 255, text_a)
                };
                frame.painter.draw_text_left(
                    frame.overlay,
                    &opt.label,
                    list_rect.x + 16.0,
                    row_y + (row_h - 16.0) * 0.5 + slide_y,
                    list_rect.w - 42.0,
                    13.5,
                    is_sel,
                    col,
                );
                if is_sel && !opt.disabled {
                    let check_rgb = if light {
                        frame.palette.accent_blue
                    } else {
                        [0.38, 0.80, 1.0]
                    };
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        IconKind::Check,
                        list_rect.x + list_rect.w - 18.0,
                        row_y + row_h * 0.5 + slide_y,
                        13.0,
                        rgba_from_rgb(check_rgb, text_a),
                    );
                }
            }
        }
    }
}

/// #12 `GlassDropdownMenu` 展开方式（1:1 对齐 `over` 与 `from` 属性）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DropdownOpening {
    /// 触发钮与菜单经液态颈部拉丝伸展（不传 `over` 时的默认行为）
    #[default]
    Stretch,
    /// `over="center"`：触发钮本身在原地展开为居中覆盖它的操作菜单
    OverCenter { from: PopupFrom },
    /// `over="edge"`：从触发钮自身边缘展开为菜单
    OverEdge { from: PopupFrom },
}

#[derive(Debug, Clone)]
pub struct DropdownItem {
    pub icon: IconKind,
    pub label: String,
    pub destructive: bool,
    pub separator_before: bool,
    pub disabled: bool,
}

impl DropdownItem {
    pub fn new(icon: IconKind, label: impl Into<String>) -> Self {
        Self {
            icon,
            label: label.into(),
            destructive: false,
            separator_before: false,
            disabled: false,
        }
    }

    pub fn destructive(icon: IconKind, label: impl Into<String>, separator_before: bool) -> Self {
        Self {
            icon,
            label: label.into(),
            destructive: true,
            separator_before,
            disabled: false,
        }
    }
}

/// #12 `GlassDropdownMenu` — 支持 `Stretch`（颈部拉丝）与 `OverCenter`/`OverEdge`（原地展开）两种完整动效
#[derive(Debug, Clone)]
pub struct GlassDropdownMenu {
    pub trigger_label: String,
    pub trigger_rect: RectF,
    pub items: Vec<DropdownItem>,
    pub opening: DropdownOpening,
    pub tempo: GlassTempo,
    pub open: bool,
    pub open_spring: Spring1D,
    pub hovered: Option<usize>,
}

impl GlassDropdownMenu {
    pub fn new(
        trigger_label: impl Into<String>,
        trigger_rect: RectF,
        items: Vec<DropdownItem>,
        open: bool,
    ) -> Self {
        let tempo = GlassTempo::Default;
        Self {
            trigger_label: trigger_label.into(),
            trigger_rect,
            items,
            opening: DropdownOpening::Stretch,
            tempo,
            open,
            open_spring: Spring1D::new(if open { 1.0 } else { 0.0 }, tempo.popup_spring()),
            hovered: None,
        }
    }

    pub fn with_opening(mut self, opening: DropdownOpening) -> Self {
        self.opening = opening;
        self
    }

    pub fn with_tempo(mut self, tempo: GlassTempo) -> Self {
        self.tempo = tempo;
        self.open_spring.params = tempo.popup_spring();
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
        let light = frame.palette.is_light();
        let row_h = 33.0;
        let menu_w = self.trigger_rect.w.max(182.0);
        let menu_h = self.items.len() as f32 * row_h + 14.0;

        match self.opening {
            DropdownOpening::Stretch => {
                let cur_h = lerp(self.trigger_rect.h * 0.7, menu_h, p);
                let gap = lerp(0.0, 8.0, p);
                let mut style = GlassStyle::crystal_clear_button(
                    self.trigger_rect.h,
                    frame.palette.clear_glass_tint(),
                    if light { 0.24 } else { 0.17 },
                    p * 0.15,
                );
                style.blur_lod = if light { 1.6 } else { 2.2 };
                style.outline_rgba = if light {
                    [0.0, 0.0, 0.0, 0.10]
                } else {
                    [1.0, 1.0, 1.0, 0.16]
                };
                style.outline_width_px = 0.85;

                let menu_rect = RectF::new(
                    self.trigger_rect.x,
                    self.trigger_rect.y + self.trigger_rect.h + gap,
                    menu_w,
                    cur_h,
                );
                if p > 0.04 {
                    style.blob = GlassMorphBlob {
                        dx: (menu_w - self.trigger_rect.w) * 0.5,
                        dy: self.trigger_rect.h * 0.5 + gap + cur_h * 0.5,
                        width: menu_w,
                        height: cur_h,
                        radius: 18.0,
                        melt_k: lerp(28.0, 17.5, p),
                        neck_x: 0.0,
                        neck_width: lerp(44.0, 26.0, p),
                    };
                }

                self.paint_hover_underlay(frame, menu_rect, row_h, p);
                if frame.has_inner_layer() {
                    style.inner_depth = 0.46;
                }
                frame.push_glass(self.trigger_rect, style);
                self.paint_trigger_label(frame, self.trigger_rect, 1.0);
                self.paint_items(frame, menu_rect, row_h, p);
            }
            DropdownOpening::OverCenter { from } | DropdownOpening::OverEdge { from } => {
                let centered = matches!(self.opening, DropdownOpening::OverCenter { .. });
                let (tcx, tcy) = self.trigger_rect.center();
                let target_rect = if centered {
                    RectF::new(tcx - menu_w * 0.5, tcy - menu_h * 0.5, menu_w, menu_h)
                } else {
                    RectF::new(self.trigger_rect.x, self.trigger_rect.y, menu_w, menu_h)
                };
                // 方向轻抛 + 轻微超调落定
                let throw_sign = match from {
                    PopupFrom::Top => -1.0,
                    PopupFrom::Bottom => 1.0,
                };
                let throw_dy = (p * std::f32::consts::PI).sin() * 9.0 * throw_sign;
                let overshoot = 1.0 + (p_raw - 1.0).max(0.0) * 0.5;
                let w = lerp(self.trigger_rect.w, target_rect.w, p) * overshoot;
                let h = lerp(self.trigger_rect.h, target_rect.h, p) * overshoot;
                let cx = lerp(tcx, target_rect.center().0, p);
                let cy = lerp(tcy, target_rect.center().1, p) + throw_dy;
                let cur = RectF::new(cx - w * 0.5, cy - h * 0.5, w, h);
                let corner_p = smoothstep(0.25, 1.0, p);
                let rad = lerp(self.trigger_rect.h * 0.5, 22.0, corner_p);

                self.paint_hover_underlay(frame, cur, row_h, p);
                let mut style = GlassStyle::field_or_surface(
                    rad,
                    frame.palette.clear_glass_tint(),
                    lerp(0.18, if light { 0.36 } else { 0.22 }, p),
                    lerp(0.8, 2.2, p),
                    light,
                );
                style.refraction_px = lerp(24.0, 18.0, p);
                if frame.has_inner_layer() {
                    style.inner_depth = 0.46;
                }
                frame.push_glass(cur, style);

                if p < 0.32 {
                    self.paint_trigger_label(frame, cur, (1.0 - p / 0.32).clamp(0.0, 1.0));
                } else {
                    self.paint_items(frame, cur, row_h, p);
                }
            }
        }
    }

    fn paint_hover_underlay(
        &self,
        frame: &mut GlassFrameBuilder,
        menu_rect: RectF,
        row_h: f32,
        p: f32,
    ) {
        if let Some(hi) = self.hovered.filter(|&i| p > 0.45 && i < self.items.len()) {
            if self.items[hi].disabled {
                return;
            }
            let r = RectF::new(
                menu_rect.x + 6.0,
                menu_rect.y + 7.0 + hi as f32 * row_h,
                menu_rect.w - 12.0,
                row_h - 2.0,
            );
            let tint = if self.items[hi].destructive {
                rgba_from_rgb(frame.palette.accent_red, 40)
            } else {
                rgba_from_rgb(frame.palette.accent_blue, 36)
            };
            KitPainter::fill_rounded_rect(frame.underlay, r, 10.0, tint);
        }
    }

    fn paint_trigger_label(&self, frame: &mut GlassFrameBuilder, rect: RectF, vis: f32) {
        let a = (vis * 242.0).round() as u8;
        let ink = Color::from_rgba8(
            (frame.palette.ink_primary.red() * 255.0).round() as u8,
            (frame.palette.ink_primary.green() * 255.0).round() as u8,
            (frame.palette.ink_primary.blue() * 255.0).round() as u8,
            a,
        );
        frame.painter.draw_text_left(
            frame.overlay,
            &self.trigger_label,
            rect.x + 16.0,
            rect.y + (rect.h - 16.0) * 0.5,
            rect.w - 38.0,
            14.0,
            true,
            ink,
        );
        KitPainter::draw_icon(
            frame.icon_layer(),
            IconKind::ChevronDown,
            rect.x + rect.w - 18.0,
            rect.y + rect.h * 0.5,
            12.5,
            ink,
        );
    }

    fn paint_items(&self, frame: &mut GlassFrameBuilder, menu_rect: RectF, row_h: f32, p: f32) {
        if p <= 0.35 {
            return;
        }
        let light = frame.palette.is_light();
        let base_a = ((p - 0.35) / 0.65).clamp(0.0, 1.0);
        for (i, item) in self.items.iter().enumerate() {
            let ry = menu_rect.y + 7.0 + i as f32 * row_h;
            if ry + row_h - 4.0 > menu_rect.y + menu_rect.h {
                break;
            }
            if item.separator_before && i > 0 {
                KitPainter::stroke_line(
                    frame.overlay,
                    menu_rect.x + 12.0,
                    ry - 1.0,
                    menu_rect.x + menu_rect.w - 12.0,
                    ry - 1.0,
                    1.0,
                    frame.palette.divider,
                );
            }
            let a = (base_a * if item.disabled { 115.0 } else { 242.0 }).round() as u8;
            let col = if item.destructive {
                rgba_from_rgb(frame.palette.accent_red, a)
            } else if light {
                Color::from_rgba8(20, 26, 36, a)
            } else {
                Color::from_rgba8(242, 248, 255, a)
            };
            KitPainter::draw_icon(
                frame.icon_layer(),
                item.icon,
                menu_rect.x + 22.0,
                ry + row_h * 0.5,
                14.0,
                col,
            );
            frame.painter.draw_text_left(
                frame.overlay,
                &item.label,
                menu_rect.x + 38.0,
                ry + (row_h - 16.0) * 0.5,
                menu_rect.w - 48.0,
                13.5,
                item.destructive,
                col,
            );
        }
    }
}

/// `GlassPopoverClose` 行动钮（支持 `quiet` 柔和胶囊与 `solid` 强调主钮）
#[derive(Debug, Clone)]
pub struct PopoverAction {
    pub icon: Option<IconKind>,
    pub label: String,
    pub solid: bool,
}

/// #13 `GlassPopover` — 触发胶囊原地向四周（`over: Center/Edge`）轻抛超调展开为玻璃浮层面板
#[derive(Debug, Clone)]
pub struct GlassPopover {
    pub trigger_label: String,
    pub trigger_icon: Option<IconKind>,
    pub title: String,
    pub description: String,
    pub rows: Vec<(String, String)>,
    pub actions: Vec<PopoverAction>,
    pub collapsed_rect: RectF,
    pub expanded_size: (f32, f32),
    pub over: PopupOver,
    pub from: PopupFrom,
    pub tempo: GlassTempo,
    pub open: bool,
    pub open_spring: Spring1D,
}

impl GlassPopover {
    pub fn new(
        trigger_label: impl Into<String>,
        title: impl Into<String>,
        rows: Vec<(String, String)>,
        collapsed_rect: RectF,
        expanded_size: (f32, f32),
        open: bool,
    ) -> Self {
        let tempo = GlassTempo::Default;
        Self {
            trigger_label: trigger_label.into(),
            trigger_icon: None,
            title: title.into(),
            description: String::new(),
            rows,
            actions: Vec::new(),
            collapsed_rect,
            expanded_size,
            over: PopupOver::Edge,
            from: PopupFrom::Bottom,
            tempo,
            open,
            open_spring: Spring1D::new(if open { 1.0 } else { 0.0 }, tempo.popup_spring()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_actions(
        trigger_label: impl Into<String>,
        trigger_icon: Option<IconKind>,
        title: impl Into<String>,
        description: impl Into<String>,
        actions: Vec<PopoverAction>,
        collapsed_rect: RectF,
        expanded_size: (f32, f32),
        open: bool,
    ) -> Self {
        let tempo = GlassTempo::Default;
        Self {
            trigger_label: trigger_label.into(),
            trigger_icon,
            title: title.into(),
            description: description.into(),
            rows: Vec::new(),
            actions,
            collapsed_rect,
            expanded_size,
            over: PopupOver::Center,
            from: PopupFrom::Bottom,
            tempo,
            open,
            open_spring: Spring1D::new(if open { 1.0 } else { 0.0 }, tempo.popup_spring()),
        }
    }

    pub fn with_placement(mut self, over: PopupOver, from: PopupFrom) -> Self {
        self.over = over;
        self.from = from;
        self
    }

    pub fn with_tempo(mut self, tempo: GlassTempo) -> Self {
        self.tempo = tempo;
        self.open_spring.params = tempo.popup_spring();
        self
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        self.open_spring.set_target(if open { 1.0 } else { 0.0 });
    }

    pub fn toggle(&mut self) {
        self.set_open(!self.open);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.open_spring.step(dt)
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let p_raw = self.open_spring.value;
        let p = p_raw.clamp(0.0, 1.0);
        let light = frame.palette.is_light();

        let (tcx, tcy) = self.collapsed_rect.center();
        let target = match self.over {
            PopupOver::Center => RectF::new(
                tcx - self.expanded_size.0 * 0.5,
                tcy - self.expanded_size.1 * 0.5,
                self.expanded_size.0,
                self.expanded_size.1,
            ),
            PopupOver::Edge => RectF::new(
                self.collapsed_rect.x,
                self.collapsed_rect.y,
                self.expanded_size.0,
                self.expanded_size.1,
            ),
        };

        // 方向轻抛与轻微超调落定，圆角在末尾完成收敛（"corners come last"）
        let throw_sign = match self.from {
            PopupFrom::Bottom => 1.0,
            PopupFrom::Top => -1.0,
        };
        let throw_dy = (p * std::f32::consts::PI).sin() * 10.0 * throw_sign;
        let overshoot = 1.0 + (p_raw - 1.0).max(0.0) * 0.5;
        let w = lerp(self.collapsed_rect.w, target.w, p) * overshoot;
        let h = lerp(self.collapsed_rect.h, target.h, p) * overshoot;
        let cx = lerp(tcx, target.center().0, p);
        let cy = lerp(tcy, target.center().1, p) + throw_dy;
        let cur = RectF::new(cx - w * 0.5, cy - h * 0.5, w, h);
        let radius = lerp(self.collapsed_rect.h * 0.5, 24.0, smoothstep(0.28, 1.0, p));

        let mut style = GlassStyle::field_or_surface(
            radius,
            frame.palette.clear_glass_tint(),
            lerp(0.14, if light { 0.36 } else { 0.22 }, p),
            lerp(0.6, 2.3, p),
            light,
        );
        style.refraction_px = lerp(24.0, 18.0, p);
        style.inner_shading = lerp(1.0, 0.72, p);
        let pop_inner = if frame.has_inner_layer() { 0.46 } else { 0.0 };
        if self.trigger_icon.is_some() && p < 0.35 {
            style.inner_depth = pop_inner;
        }
        frame.push_glass(cur, style);

        if p < 0.35 {
            let a = (((0.35 - p) / 0.35).clamp(0.0, 1.0) * 242.0).round() as u8;
            let col = if light {
                Color::from_rgba8(18, 22, 28, a)
            } else {
                Color::from_rgba8(244, 248, 255, a)
            };
            if let Some(ic) = self.trigger_icon {
                let tw = frame.painter.measure_text_width(&self.trigger_label, 14.0, true);
                let sx = cur.x + (cur.w - (15.0 + 6.0 + tw)) * 0.5;
                KitPainter::draw_icon(
                    frame.icon_layer(),
                    ic,
                    sx + 7.5,
                    cur.y + cur.h * 0.5,
                    14.5,
                    col,
                );
                frame.painter.draw_text_left(
                    frame.overlay,
                    &self.trigger_label,
                    sx + 21.0,
                    cur.y + (cur.h - 16.0) * 0.5,
                    tw + 8.0,
                    14.0,
                    true,
                    col,
                );
            } else {
                frame
                    .painter
                    .draw_text_centered(frame.overlay, &self.trigger_label, cur, 14.0, true, col);
            }
        } else {
            let a = (((p - 0.35) / 0.65).clamp(0.0, 1.0) * 242.0).round() as u8;
            let ink = if light {
                Color::from_rgba8(18, 22, 28, a)
            } else {
                Color::from_rgba8(244, 248, 255, a)
            };
            let muted = if light {
                Color::from_rgba8(82, 92, 108, a)
            } else {
                Color::from_rgba8(178, 194, 214, a)
            };

            frame.painter.draw_text_left(
                frame.overlay,
                &self.title,
                cur.x + 18.0,
                cur.y + 15.0,
                cur.w - 64.0,
                14.5,
                true,
                ink,
            );

            // 右上角圆角关闭玻璃微钮（图标入玻璃夹层）
            let close_r = RectF::new(cur.x + cur.w - 36.0, cur.y + 12.0, 24.0, 24.0);
            let mut close_style = GlassStyle::crystal_clear_button(
                24.0,
                frame.palette.clear_glass_tint(),
                0.14,
                0.0,
            );
            close_style.inner_depth = pop_inner;
            frame.push_glass(close_r, close_style);
            let (ccx, ccy) = close_r.center();
            KitPainter::draw_icon(frame.icon_layer(), IconKind::CloseX, ccx, ccy, 11.0, ink);

            let mut content_y = cur.y + 42.0;
            if !self.description.is_empty() {
                frame.painter.draw_text_left(
                    frame.overlay,
                    &self.description,
                    cur.x + 18.0,
                    content_y,
                    cur.w - 36.0,
                    11.8,
                    false,
                    muted,
                );
                content_y += 34.0;
            } else {
                KitPainter::stroke_line(
                    frame.overlay,
                    cur.x + 16.0,
                    cur.y + 44.0,
                    cur.x + cur.w - 16.0,
                    cur.y + 44.0,
                    1.0,
                    frame.palette.divider,
                );
                content_y = cur.y + 54.0;
            }

            if !self.actions.is_empty() {
                let btn_h = 30.0;
                for (i, act) in self.actions.iter().enumerate() {
                    let ay = content_y + i as f32 * (btn_h + 6.0);
                    if ay + btn_h > cur.y + cur.h - 6.0 {
                        break;
                    }
                    let br = RectF::new(cur.x + 14.0, ay, cur.w - 28.0, btn_h);
                    let bg = if act.solid {
                        rgba_from_rgb(frame.palette.accent_blue, (a as f32 * 0.92) as u8)
                    } else if light {
                        Color::from_rgba8(15, 23, 42, (a as f32 * 0.08) as u8)
                    } else {
                        Color::from_rgba8(255, 255, 255, (a as f32 * 0.11) as u8)
                    };
                    KitPainter::fill_rounded_rect(frame.overlay, br, btn_h * 0.5, bg);
                    let fg = if act.solid {
                        contrast_ink_for_rgb(frame.palette.accent_blue, a)
                    } else {
                        ink
                    };
                    let mut tx = br.x + 14.0;
                    if let Some(ic) = act.icon {
                        KitPainter::draw_icon(frame.overlay, ic, tx + 6.0, br.y + btn_h * 0.5, 13.0, fg);
                        tx += 20.0;
                    }
                    frame.painter.draw_text_left(
                        frame.overlay,
                        &act.label,
                        tx,
                        br.y + (btn_h - 15.0) * 0.5,
                        br.w - 28.0,
                        12.8,
                        act.solid,
                        fg,
                    );
                }
            } else {
                for (i, (k, v)) in self.rows.iter().enumerate() {
                    let ry = content_y + i as f32 * 30.0;
                    if ry + 24.0 > cur.y + cur.h {
                        break;
                    }
                    frame.painter.draw_text_left(
                        frame.overlay,
                        k,
                        cur.x + 18.0,
                        ry + 4.0,
                        cur.w * 0.56,
                        13.0,
                        false,
                        muted,
                    );
                    let vw = frame.painter.measure_text_width(v, 13.0, true);
                    frame.painter.draw_text_left(
                        frame.overlay,
                        v,
                        cur.x + cur.w - 18.0 - vw,
                        ry + 4.0,
                        vw + 8.0,
                        13.0,
                        true,
                        ink,
                    );
                }
            }
        }
    }
}

/// #14 `GlassMenu` 内部条目（分组标题、普通/危险动作、复选框、单选圆点、可展开子菜单、分隔线）
#[derive(Debug, Clone)]
pub enum MenuEntry {
    Section(String),
    Item {
        icon: IconKind,
        label: String,
        shortcut: Option<String>,
        checked: Option<bool>,
        submenu: bool,
    },
    Checkbox {
        label: String,
        checked: bool,
    },
    Radio {
        label: String,
        selected: bool,
    },
    Destructive {
        icon: IconKind,
        label: String,
    },
    Submenu {
        icon: IconKind,
        label: String,
        items: Vec<String>,
        open: bool,
    },
    Divider,
}

/// #14 `GlassMenu` — iOS 26 四弹簧抛射展开（v3.4.6 `MENU`：前缘超调约 1/7 回弹、圆角退圆、内容 1.22×→1× 落定）+ 侧边子菜单
#[derive(Debug, Clone)]
pub struct GlassMenu {
    pub trigger_rect: Option<RectF>,
    pub trigger_icon: IconKind,
    pub trigger_label: String,
    pub rect: RectF,
    pub side: PopupSide,
    pub entries: Vec<MenuEntry>,
    pub hovered_index: Option<usize>,
    pub open: bool,
    pub tempo: GlassTempo,
    pub open_spring: Spring1D,
    /// iOS 26 四弹簧抛射展开状态机（`reach`/`size`/`reachAcross`/`sizeAcross`）
    pub throw: crate::physics::MenuThrowState,
}

impl GlassMenu {
    /// 直接构造已展开菜单（兼容既有调用）
    pub fn new(rect: RectF, entries: Vec<MenuEntry>, hovered_index: Option<usize>) -> Self {
        let tempo = GlassTempo::Default;
        Self {
            trigger_rect: None,
            trigger_icon: IconKind::Ellipsis,
            trigger_label: String::new(),
            rect,
            side: PopupSide::Bottom,
            entries,
            hovered_index,
            open: true,
            tempo,
            open_spring: Spring1D::new(1.0, tempo.popup_spring()),
            throw: crate::physics::MenuThrowState::new(true),
        }
    }

    /// 构造带 iOS 26 四弹簧抛射成长动画的完整 `GlassMenu`（前缘冲过菜单约 1/7 再回落，内容 1.22×→1× 落定）
    pub fn with_trigger(
        trigger_rect: RectF,
        trigger_icon: IconKind,
        trigger_label: impl Into<String>,
        menu_rect: RectF,
        side: PopupSide,
        entries: Vec<MenuEntry>,
        open: bool,
    ) -> Self {
        let tempo = GlassTempo::Default;
        Self {
            trigger_rect: Some(trigger_rect),
            trigger_icon,
            trigger_label: trigger_label.into(),
            rect: menu_rect,
            side,
            entries,
            hovered_index: None,
            open,
            tempo,
            open_spring: Spring1D::new(if open { 1.0 } else { 0.0 }, tempo.popup_spring()),
            throw: crate::physics::MenuThrowState::new(open),
        }
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        self.open_spring.set_target(if open { 1.0 } else { 0.0 });
        self.throw.set_open(open, self.tempo);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.open_spring.step(dt);
        let b = self.throw.step(dt);
        a || b
    }

    pub fn render(&self, frame: &mut GlassFrameBuilder) {
        let light = frame.palette.is_light();

        // 计算 iOS 26 四弹簧抛射包络（v3.4.6 `MENU`）
        let (cur_rect, rad, label_alpha, content_alpha, frost_mix) =
            if let Some(tr) = self.trigger_rect {
                let along_y = matches!(self.side, PopupSide::Bottom | PopupSide::Top);
                let tf = self.throw.evaluate(
                    [tr.x, tr.y, tr.w, tr.h],
                    [self.rect.x, self.rect.y, self.rect.w, self.rect.h],
                    20.0,
                    along_y,
                );
                let w = (tf.half_w * 2.0).max(20.0);
                let h = (tf.half_h * 2.0).max(20.0);
                (
                    RectF::new(tf.cx - w * 0.5, tf.cy - h * 0.5, w, h),
                    tf.radius,
                    tf.label_alpha,
                    tf.content_alpha,
                    tf.frost_mix,
                )
            } else {
                let p = self.open_spring.value.clamp(0.0, 1.0);
                (self.rect, 20.0, 0.0, p, p)
            };

        let mut style = GlassStyle::field_or_surface(
            rad,
            frame.palette.clear_glass_tint(),
            lerp(0.16, if light { 0.30 } else { 0.20 }, frost_mix),
            lerp(0.9, 2.1, frost_mix),
            light,
        );

        let mut cursor_y = cur_rect.y + 10.0;
        let mut positions = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            let h = match entry {
                MenuEntry::Section(_) => 21.0,
                MenuEntry::Divider => 9.0,
                _ => 30.0,
            };
            positions.push((cursor_y, h));
            cursor_y += h;
        }

        if content_alpha > 0.35 {
            if let Some(hi) = self.hovered_index {
                if let Some(&(y, h)) = positions.get(hi) {
                    if y + h <= cur_rect.y + cur_rect.h {
                        KitPainter::fill_rounded_rect(
                            frame.underlay,
                            RectF::new(cur_rect.x + 8.0, y + 1.0, cur_rect.w - 16.0, h - 2.0),
                            10.0,
                            rgba_from_rgb(
                                frame.palette.accent_blue,
                                (44.0 * content_alpha).round() as u8,
                            ),
                        );
                    }
                }
            }
        }

        if frame.has_inner_layer() {
            style.inner_depth = 0.46;
        }
        frame.push_glass(cur_rect, style);

        // 触发钮标签按 MENU.labelFrom..labelTo (0.01..0.12) 极快隐退
        if label_alpha > 0.02 && self.trigger_rect.is_some() {
            let a = (label_alpha.clamp(0.0, 1.0) * 242.0).round() as u8;
            let col = if light {
                Color::from_rgba8(18, 22, 28, a)
            } else {
                Color::from_rgba8(244, 248, 255, a)
            };
            if self.trigger_label.is_empty() {
                let (cx, cy) = cur_rect.center();
                KitPainter::draw_icon(frame.icon_layer(), self.trigger_icon, cx, cy, 15.0, col);
            } else {
                frame
                    .painter
                    .draw_text_centered(frame.overlay, &self.trigger_label, cur_rect, 13.5, true, col);
            }
        }

        if content_alpha <= 0.04 {
            return;
        }

        let item_a = (content_alpha.clamp(0.0, 1.0) * 242.0).round() as u8;
        let base_ink = if light {
            Color::from_rgba8(18, 22, 28, item_a)
        } else {
            Color::from_rgba8(244, 248, 255, item_a)
        };
        let muted = if light {
            Color::from_rgba8(102, 112, 126, item_a)
        } else {
            Color::from_rgba8(152, 168, 190, item_a)
        };
        let palette = frame.palette;

        let mut open_submenu: Option<(f32, &[String])> = None;

        for (i, entry) in self.entries.iter().enumerate() {
            let (y, h) = positions[i];
            if y + h > cur_rect.y + cur_rect.h + 2.0 {
                break;
            }
            let is_hov = self.hovered_index == Some(i);
            let cy = y + h * 0.5;
            match entry {
                MenuEntry::Section(title) => {
                    frame.painter.draw_text_left(
                        frame.overlay,
                        title,
                        cur_rect.x + 16.0,
                        y + 3.0,
                        cur_rect.w - 32.0,
                        10.5,
                        true,
                        muted,
                    );
                }
                MenuEntry::Divider => {
                    KitPainter::stroke_line(
                        frame.overlay,
                        cur_rect.x + 14.0,
                        cy,
                        cur_rect.x + cur_rect.w - 14.0,
                        cy,
                        1.0,
                        palette.divider,
                    );
                }
                MenuEntry::Checkbox { label, checked } => {
                    let ink = if is_hov {
                        rgba_from_rgb(palette.accent_blue, item_a)
                    } else {
                        base_ink
                    };
                    if *checked {
                        KitPainter::draw_icon(
                            frame.icon_layer(),
                            IconKind::Check,
                            cur_rect.x + 22.0,
                            cy,
                            12.5,
                            rgba_from_rgb(palette.accent_blue, item_a),
                        );
                    }
                    frame.painter.draw_text_left(
                        frame.overlay,
                        label,
                        cur_rect.x + 38.0,
                        y + (h - 15.0) * 0.5,
                        cur_rect.w - 52.0,
                        13.0,
                        is_hov,
                        ink,
                    );
                }
                MenuEntry::Radio { label, selected } => {
                    let ink = if is_hov {
                        rgba_from_rgb(palette.accent_blue, item_a)
                    } else {
                        base_ink
                    };
                    if *selected {
                        KitPainter::fill_circle(
                            frame.icon_layer(),
                            cur_rect.x + 22.0,
                            cy,
                            3.6,
                            rgba_from_rgb(palette.accent_blue, item_a),
                        );
                    } else {
                        KitPainter::stroke_circle(
                            frame.icon_layer(),
                            cur_rect.x + 22.0,
                            cy,
                            4.2,
                            1.2,
                            muted,
                        );
                    }
                    frame.painter.draw_text_left(
                        frame.overlay,
                        label,
                        cur_rect.x + 38.0,
                        y + (h - 15.0) * 0.5,
                        cur_rect.w - 52.0,
                        13.0,
                        is_hov,
                        ink,
                    );
                }
                MenuEntry::Destructive { icon, label } => {
                    let red = rgba_from_rgb(palette.accent_red, item_a);
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        *icon,
                        cur_rect.x + 22.0,
                        cy,
                        13.5,
                        red,
                    );
                    frame.painter.draw_text_left(
                        frame.overlay,
                        label,
                        cur_rect.x + 38.0,
                        y + (h - 15.0) * 0.5,
                        cur_rect.w - 52.0,
                        13.0,
                        true,
                        red,
                    );
                }
                MenuEntry::Submenu {
                    icon,
                    label,
                    items,
                    open,
                } => {
                    let ink = if is_hov || *open {
                        rgba_from_rgb(palette.accent_blue, item_a)
                    } else {
                        base_ink
                    };
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        *icon,
                        cur_rect.x + 22.0,
                        cy,
                        13.5,
                        ink,
                    );
                    frame.painter.draw_text_left(
                        frame.overlay,
                        label,
                        cur_rect.x + 38.0,
                        y + (h - 15.0) * 0.5,
                        cur_rect.w - 64.0,
                        13.0,
                        is_hov || *open,
                        ink,
                    );
                    KitPainter::draw_icon(
                        frame.icon_layer(),
                        IconKind::ChevronRight,
                        cur_rect.x + cur_rect.w - 18.0,
                        cy,
                        11.5,
                        ink,
                    );
                    if *open && content_alpha > 0.85 {
                        open_submenu = Some((y - 6.0, items.as_slice()));
                    }
                }
                MenuEntry::Item {
                    icon,
                    label,
                    shortcut,
                    checked,
                    submenu,
                } => {
                    let ink = if is_hov {
                        rgba_from_rgb(palette.accent_blue, item_a)
                    } else {
                        base_ink
                    };
                    if let Some(is_checked) = checked {
                        if *is_checked {
                            KitPainter::draw_icon(
                                frame.icon_layer(),
                                IconKind::Check,
                                cur_rect.x + 22.0,
                                cy,
                                13.0,
                                rgba_from_rgb(palette.accent_blue, item_a),
                            );
                        } else {
                            KitPainter::stroke_circle(
                                frame.icon_layer(),
                                cur_rect.x + 22.0,
                                cy,
                                4.5,
                                1.2,
                                muted,
                            );
                        }
                    } else {
                        KitPainter::draw_icon(
                            frame.icon_layer(),
                            *icon,
                            cur_rect.x + 22.0,
                            cy,
                            13.5,
                            ink,
                        );
                    }
                    frame.painter.draw_text_left(
                        frame.overlay,
                        label,
                        cur_rect.x + 38.0,
                        y + (h - 15.5) * 0.5,
                        cur_rect.w - 86.0,
                        13.0,
                        is_hov,
                        ink,
                    );
                    if *submenu {
                        KitPainter::draw_icon(
                            frame.icon_layer(),
                            IconKind::ChevronRight,
                            cur_rect.x + cur_rect.w - 18.0,
                            cy,
                            11.5,
                            muted,
                        );
                    } else if let Some(sc) = shortcut {
                        let sw = frame.painter.measure_text_width(sc, 11.5, false);
                        frame.painter.draw_text_left(
                            frame.overlay,
                            sc,
                            cur_rect.x + cur_rect.w - 16.0 - sw,
                            y + (h - 13.5) * 0.5,
                            sw + 6.0,
                            11.5,
                            false,
                            muted,
                        );
                    }
                }
            }
        }

        // 若存在展开的子菜单（`GlassMenuSubContent`），在侧边浮现同材质液态玻璃子面板
        if let Some((sy, sub_items)) = open_submenu {
            let sub_row_h = 28.0;
            let sub_rect = RectF::new(
                cur_rect.x + cur_rect.w + 8.0,
                sy,
                138.0,
                sub_items.len() as f32 * sub_row_h + 12.0,
            );
            let sub_style = GlassStyle::field_or_surface(
                16.0,
                frame.palette.clear_glass_tint(),
                if light { 0.34 } else { 0.22 },
                2.1,
                light,
            );
            frame.push_glass(sub_rect, sub_style);
            for (si, slabel) in sub_items.iter().enumerate() {
                let ry = sub_rect.y + 6.0 + si as f32 * sub_row_h;
                frame.painter.draw_text_left(
                    frame.overlay,
                    slabel,
                    sub_rect.x + 14.0,
                    ry + (sub_row_h - 14.5) * 0.5,
                    sub_rect.w - 24.0,
                    12.5,
                    false,
                    base_ink,
                );
            }
        }
    }
}

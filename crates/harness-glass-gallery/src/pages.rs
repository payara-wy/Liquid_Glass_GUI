//! Four-Page 21/21 Component Liquid Glass Showcase & Interactive Stage (Responsive Adaptive Layout)
//!
//! Native Wayland (`z_glass_shell_v1` v3) + Vulkan 1.3 Liquid Glass UI & Motion Kit.

use harness_glass_kit::{
    ActionPhase, ControlSize, GlassButton, GlassCard, GlassFrameBuilder, GlassGather, GlassSweep,
    IconKind, KitPainter, RectF, SweepOrigin, SweepPalettePreset,
};
use smithay_liquid_glass::PendingGlassPanel;
use tiny_skia::{Color, GradientStop, Pixmap, Point};

use crate::interactive::GalleryStage;
use crate::layout::GalleryLayout;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GalleryPage {
    Controls,
    Overlays,
    Surfaces,
    Sweep,
}

impl GalleryPage {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "overlays" | "menus" | "2" => Self::Overlays,
            "surfaces" | "cards" | "3" => Self::Surfaces,
            "sweep" | "wave" | "gather" | "4" => Self::Sweep,
            _ => Self::Controls,
        }
    }
}

pub struct GalleryConfig {
    pub page: GalleryPage,
    pub anim_t: f32,
    pub sweep_origin: SweepOrigin,
    pub sweep_palette: SweepPalettePreset,
    pub sweep_progress: f32,
    pub sweep_dusk: f32,
    pub gather_mode: bool,
    /// 可选波浪附加动画开关（默认 `false` 关闭；关闭时切主题直接瞬间切换且 Pass 5 / `uPrevFrame` 零开销）
    pub wave_effects_enabled: bool,
    /// 全局双内容主题切换波浪转场（仅当 `wave_effects_enabled == true` 且触发 Theme Turn 时生效）
    pub theme_turn_sweep: GlassSweep,
    /// `true` = 交互式实时窗口（跑马灯/弹簧由真实时间步进与鼠标手势驱动）；`false` = 确定性回归/截帧模式
    pub live_interactive: bool,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub scroll_y: f32,
    pub layout: GalleryLayout,
    pub stage: GalleryStage,
}

impl Default for GalleryConfig {
    fn default() -> Self {
        let layout = GalleryLayout::compute(1440.0, 900.0, GalleryPage::Controls, 0.0);
        let mut stage = GalleryStage::default();
        stage.apply_layout(&layout);
        Self {
            page: GalleryPage::Controls,
            anim_t: 0.45,
            sweep_origin: SweepOrigin::Top,
            sweep_palette: SweepPalettePreset::Candy,
            sweep_progress: 0.46,
            sweep_dusk: 0.0,
            gather_mode: false,
            wave_effects_enabled: false,
            theme_turn_sweep: GlassSweep::new(
                SweepOrigin::Center,
                [1280.0, 41.0],
                SweepPalettePreset::Ocean,
            ),
            live_interactive: false,
            viewport_w: 1440.0,
            viewport_h: 900.0,
            scroll_y: 0.0,
            layout,
            stage,
        }
    }
}

impl GalleryConfig {
    /// 依据新视口尺寸重新计算全页响应式布局，并原地同步全部 21 个交互组件几何（零状态丢失）。
    pub fn relayout(&mut self, viewport_w: f32, viewport_h: f32) {
        let vw = viewport_w.max(640.0);
        let vh = viewport_h.max(480.0);
        let layout = GalleryLayout::compute(vw, vh, self.page, self.scroll_y);
        self.viewport_w = vw;
        self.viewport_h = vh;
        self.scroll_y = layout.scroll_y;
        self.layout = layout;
        self.stage.apply_layout(&self.layout);
    }

    /// 切换演示页面并自动重置滚动位置与响应式布局；若目标页与当前页一致返回 `false`。
    pub fn set_page(&mut self, page: GalleryPage) -> bool {
        if self.page == page {
            return false;
        }
        self.page = page;
        self.scroll_y = 0.0;
        self.relayout(self.viewport_w, self.viewport_h);
        true
    }

    /// 按增量像素垂直滚动当前页面；若已到达顶/底或无需滚动返回 `false`。
    pub fn scroll_by(&mut self, delta_y: f32) -> bool {
        self.scroll_to(self.scroll_y + delta_y)
    }

    /// 滚动至指定垂直偏移（自动夹紧至 `[0, max_scroll]`）。
    pub fn scroll_to(&mut self, target_y: f32) -> bool {
        if self.layout.max_scroll <= 0.5 {
            return false;
        }
        let clamped = target_y.clamp(0.0, self.layout.max_scroll);
        if (clamped - self.scroll_y).abs() < 0.25 {
            return false;
        }
        self.scroll_y = clamped;
        self.relayout(self.viewport_w, self.viewport_h);
        true
    }
}

fn clear_top_strip(px: &mut Pixmap, strip_h: u32) {
    let h = strip_h.min(px.height()) as usize;
    if h == 0 {
        return;
    }
    let bytes = h * px.width() as usize * 4;
    px.data_mut()[..bytes].fill(0);
}

fn clip_rect_to_band(r: RectF, vw: f32, min_y: f32, max_y: f32) -> Option<RectF> {
    let x0 = r.x.max(0.0);
    let y0 = r.y.max(min_y);
    let x1 = (r.x + r.w).min(vw);
    let y1 = (r.y + r.h).min(max_y);
    if x1 - x0 > 0.5 && y1 - y0 > 0.5 {
        Some(RectF::new(x0, y0, x1 - x0, y1 - y0))
    } else {
        None
    }
}

/// 裁剪/剔除落在可见内容带 `[min_y, max_y]` 之外的玻璃面板，防止滚动时玻璃滑入吸顶页眉或白耗视口外 SSBO 槽位。
fn clip_panels_to_content_band(
    panels: &mut Vec<PendingGlassPanel>,
    start_idx: usize,
    min_y: f32,
    max_y: f32,
    clip_top: bool,
) {
    let mut i = start_idx;
    while i < panels.len() {
        let keep = {
            let p = &mut panels[i];
            let cy = p.y + p.height * 0.5;
            let mut span_top = p.y;
            let mut span_bot = p.y + p.height;
            let has_blob = p.style.blob.width > 0.5 && p.style.blob.height > 0.5;
            if has_blob {
                let by = cy + p.style.blob.dy;
                span_top = span_top.min(by - p.style.blob.height * 0.5);
                span_bot = span_bot.max(by + p.style.blob.height * 0.5);
            }
            let mut has_droplets = false;
            for d in &p.style.droplets {
                if d.radius > 0.5 {
                    has_droplets = true;
                    span_top = span_top.min(cy + d.dy - d.radius);
                    span_bot = span_bot.max(cy + d.dy + d.radius);
                }
            }

            let top_bound = if clip_top { min_y } else { 0.0 };
            if span_bot <= top_bound + 1.0 || span_top >= max_y - 1.0 {
                false
            } else if clip_top && p.y < min_y {
                if has_blob || has_droplets {
                    // 带融液颈部/卫星水滴的复合体若顶部越过页眉线，整体隐藏避免水滴穿透页眉
                    false
                } else {
                    let new_h = (p.y + p.height) - min_y;
                    if new_h < 6.0 {
                        false
                    } else {
                        p.y = min_y;
                        p.height = new_h;
                        p.style.corner_radii[0] = 0.0;
                        p.style.corner_radii[1] = 0.0;
                        p.style.corner_radius = p.style.corner_radius.min(new_h * 0.5);
                        true
                    }
                }
            } else if p.y + p.height > max_y {
                if has_blob || has_droplets {
                    // 底部被裁剪的复合体仅在主体仍可见时保留
                    p.y < max_y - 6.0
                } else {
                    let new_h = max_y - p.y;
                    if new_h < 6.0 {
                        false
                    } else {
                        p.height = new_h;
                        p.style.corner_radii[2] = 0.0;
                        p.style.corner_radii[3] = 0.0;
                        p.style.corner_radius = p.style.corner_radius.min(new_h * 0.5);
                        true
                    }
                }
            } else {
                true
            }
        };
        if keep {
            i += 1;
        } else {
            panels.remove(i);
        }
    }
}

fn draw_section_card_bg(frame: &mut GlassFrameBuilder, rect: RectF, title: &str, subtitle: &str) {
    let light = frame.palette.is_light();
    let card_bg = if light {
        Color::from_rgba8(255, 255, 255, 132)
    } else {
        Color::from_rgba8(20, 28, 44, 148)
    };
    let border = if light {
        Color::from_rgba8(15, 23, 42, 22)
    } else {
        Color::from_rgba8(255, 255, 255, 26)
    };
    KitPainter::fill_rounded_rect(frame.underlay, rect, 22.0, card_bg);
    KitPainter::stroke_rounded_rect(frame.underlay, rect, 22.0, 1.0, border);

    frame.painter.draw_text_left(
        frame.overlay,
        title,
        rect.x + 18.0,
        rect.y + 13.0,
        (rect.w - 36.0).max(40.0),
        13.5,
        true,
        frame.palette.ink_primary,
    );
    frame.painter.draw_text_left(
        frame.overlay,
        subtitle,
        rect.x + 18.0,
        rect.y + 31.0,
        (rect.w - 36.0).max(40.0),
        11.0,
        false,
        frame.palette.ink_muted,
    );
}

fn draw_header(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) {
    let lay = &cfg.layout;
    let light = frame.palette.is_light();

    // 滚动状态下铺设吸顶半透明顶栏底衬与分隔线，清晰隔离下方滚动卡片
    if lay.scroll_y > 0.5 {
        let scrim = if light {
            Color::from_rgba8(244, 247, 252, 228)
        } else {
            Color::from_rgba8(12, 18, 32, 234)
        };
        let sep = if light {
            Color::from_rgba8(15, 23, 42, 28)
        } else {
            Color::from_rgba8(255, 255, 255, 28)
        };
        KitPainter::fill_rounded_rect(
            frame.underlay,
            RectF::new(0.0, 0.0, lay.viewport_w, lay.header_h),
            0.0,
            scrim,
        );
        KitPainter::fill_rounded_rect(
            frame.overlay,
            RectF::new(0.0, lay.header_h - 1.0, lay.viewport_w, 1.0),
            0.0,
            sep,
        );
    }

    if !lay.header_compact {
        let title_w = (lay.nav_rects[0].1.x - lay.stage_x - 16.0).max(200.0);
        let title_sz = if title_w < 540.0 { 14.0 } else { 15.5 };
        frame.painter.draw_text_left(
            frame.overlay,
            "LIQUID GLASS KIT — 23/23 COMPONENTS (WAYLAND + VULKAN 1.3)",
            lay.stage_x,
            20.0,
            title_w,
            title_sz,
            true,
            frame.palette.ink_primary,
        );
        frame.painter.draw_text_left(
            frame.overlay,
            "Wayland v4 (z_glass_shell_v1) · Glass Sandwich · pageL Dark Optics · MIRROR Rim · [T] Theme · [W] Wave",
            lay.stage_x,
            43.0,
            title_w,
            11.0,
            false,
            frame.palette.ink_secondary,
        );
    } else {
        let compact_title_w = (lay.theme_toggle_rect.x - lay.stage_x - 12.0).max(160.0);
        frame.painter.draw_text_left(
            frame.overlay,
            "LIQUID GLASS KIT — 23/23 COMPONENTS",
            lay.stage_x,
            12.0,
            compact_title_w,
            14.0,
            true,
            frame.palette.ink_primary,
        );
        frame.painter.draw_text_left(
            frame.overlay,
            "Wayland v4 · Vulkan 1.3 · [T] Theme · [W] Wave",
            lay.stage_x,
            34.0,
            compact_title_w,
            11.0,
            false,
            frame.palette.ink_secondary,
        );
    }

    for (page, rect, label) in lay.nav_rects {
        let active = page == cfg.page;
        let btn = if active {
            GlassButton::tinted(label, rect, ControlSize::Sm, frame.palette.accent_blue)
        } else {
            GlassButton::clear(label, rect, ControlSize::Sm, 0.14)
        };
        btn.render(frame);
    }

    // 实时主题切换按钮（浅色/深色；Wave Off 时瞬间切换，Wave On 时触发双内容波浪翻面 Theme Turn）
    let theme_btn = if light {
        GlassButton::clear("Light", lay.theme_toggle_rect, ControlSize::Sm, 0.14)
            .with_icon(IconKind::Sun)
    } else {
        GlassButton::clear("Dark", lay.theme_toggle_rect, ControlSize::Sm, 0.16)
            .with_icon(IconKind::Moon)
    };
    theme_btn.render(frame);

    // 可选波浪附加动画开关（默认关闭 Wave: Off）
    let wave_btn = if cfg.wave_effects_enabled {
        GlassButton::tinted(
            "Wave: On",
            lay.wave_toggle_rect,
            ControlSize::Sm,
            frame.palette.accent_green,
        )
    } else {
        GlassButton::clear("Wave: Off", lay.wave_toggle_rect, ControlSize::Sm, 0.12)
    };
    wave_btn.render(frame);
}

fn draw_scrollbar(frame: &mut GlassFrameBuilder, lay: &GalleryLayout) {
    if lay.max_scroll <= 0.5 || lay.content_height <= lay.viewport_h {
        return;
    }
    let light = frame.palette.is_light();
    let track_x = (lay.viewport_w - 10.0).max(lay.stage_x + lay.stage_w + 3.0);
    let track_y = lay.header_h + 6.0;
    let track_h = (lay.viewport_h - lay.header_h - 14.0).max(24.0);
    let track_col = if light {
        Color::from_rgba8(15, 23, 42, 24)
    } else {
        Color::from_rgba8(255, 255, 255, 24)
    };
    let thumb_col = if light {
        Color::from_rgba8(15, 23, 42, 92)
    } else {
        Color::from_rgba8(248, 250, 252, 108)
    };
    KitPainter::fill_rounded_rect(
        frame.overlay,
        RectF::new(track_x, track_y, 5.0, track_h),
        2.5,
        track_col,
    );
    let ratio = (lay.viewport_h / lay.content_height).clamp(0.08, 1.0);
    let thumb_h = (track_h * ratio).clamp(28.0, track_h);
    let frac = (lay.scroll_y / lay.max_scroll).clamp(0.0, 1.0);
    let thumb_y = track_y + (track_h - thumb_h) * frac;
    KitPainter::fill_rounded_rect(
        frame.overlay,
        RectF::new(track_x, thumb_y, 5.0, thumb_h),
        2.5,
        thumb_col,
    );
}

/// Layer 3（Transient Layer · 瞬态层）状态：光标、临时提示、拖动预览、过渡特效
#[derive(Debug, Clone, Default)]
pub struct TransientOverlayState {
    pub cursor_visible: bool,
    pub cursor_pos: (f32, f32),
    pub tooltip: Option<String>,
    pub drag_preview: Option<(RectF, String)>,
    pub transition_alpha: f32,
}

#[cfg(test)]
pub fn render_gallery_page_all_three(
    frame: &mut GlassFrameBuilder,
    cfg: &GalleryConfig,
    transient: &TransientOverlayState,
) {
    render_gallery_page_static(frame, cfg);
    let _ = render_gallery_page_dynamic(frame, cfg);
    let _ = render_gallery_page_transient(frame, transient);
}

/// Layer 1（Static Layer · 静态层）：背景、固定面板、静态装饰、固定文字与按需更新的交互控件
pub fn render_gallery_page_static(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) {
    let lay = &cfg.layout;
    let scrolled = lay.scroll_y > 0.5;

    match cfg.page {
        GalleryPage::Controls => render_page_controls_static(frame, cfg),
        GalleryPage::Overlays => render_page_overlays_static(frame, cfg),
        GalleryPage::Surfaces => render_page_surfaces_static(frame, cfg),
        GalleryPage::Sweep => render_page_sweep_static(frame, cfg),
    }

    // 裁剪落在内容可视带外或滑入吸顶页眉的静态玻璃面板
    clip_panels_to_content_band(frame.panels, 0, lay.header_h, lay.viewport_h, scrolled);

    // 若已向下滚动，先清空页眉带像素（含夹层 inner）再绘制吸顶页眉，彻底阻断卡片图文穿透导航栏
    if scrolled {
        let scale = frame.painter.scale().max(1.0);
        let strip_h = ((lay.header_h * scale).ceil() as u32).min(frame.overlay.height());
        clear_top_strip(frame.underlay, strip_h);
        if let Some(ref mut ipx) = frame.inner {
            clear_top_strip(ipx, strip_h);
        }
        clear_top_strip(frame.overlay, strip_h);
    }

    draw_header(frame, cfg);
    draw_scrollbar(frame, lay);
}

/// Layer 2（Dynamic Layer · 动态层）：Sweep、波纹、悬停、按压、滚动和弹簧动画
pub fn render_gallery_page_dynamic(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) -> Vec<RectF> {
    let lay = &cfg.layout;
    let scrolled = lay.scroll_y > 0.5;
    let panel_start = frame.panels.len();

    // 滚动状态下保护吸顶页眉带像素：动态控件若半截滑入页眉带，渲染后立即恢复页眉带以维持精确裁剪与缓存一致性
    let saved_header = if scrolled {
        let scale = frame.painter.scale().max(1.0);
        let strip_h = ((lay.header_h * scale).ceil() as u32).min(frame.overlay.height()) as usize;
        let bytes = strip_h * frame.overlay.width() as usize * 4;
        if bytes > 0 {
            let hi = frame
                .inner
                .as_deref()
                .filter(|p| p.data().len() >= bytes)
                .map(|p| p.data()[..bytes].to_vec());
            Some((
                frame.underlay.data()[..bytes].to_vec(),
                hi,
                frame.overlay.data()[..bytes].to_vec(),
            ))
        } else {
            None
        }
    } else {
        None
    };

    let raw_dirty = match cfg.page {
        GalleryPage::Controls => render_page_controls_dynamic(frame, cfg),
        GalleryPage::Overlays => render_page_overlays_dynamic(frame, cfg),
        GalleryPage::Surfaces => render_page_surfaces_dynamic(frame, cfg),
        GalleryPage::Sweep => render_page_sweep_dynamic(frame, cfg),
    };

    // 跨页全局 Theme Turn 双内容波浪翻面（仅在用户主动开启 wave_effects_enabled 时发射 Pass 5）
    if cfg.wave_effects_enabled && cfg.theme_turn_sweep.active {
        cfg.theme_turn_sweep.render(frame);
    }

    if let Some((hu, hi, ho)) = saved_header {
        let bytes = hu.len();
        frame.underlay.data_mut()[..bytes].copy_from_slice(&hu);
        if let (Some(ipx), Some(hi_bytes)) = (frame.inner.as_deref_mut(), hi) {
            if ipx.data().len() >= bytes {
                ipx.data_mut()[..bytes].copy_from_slice(&hi_bytes);
            }
        }
        frame.overlay.data_mut()[..bytes].copy_from_slice(&ho);
    }

    clip_panels_to_content_band(frame.panels, panel_start, lay.header_h, lay.viewport_h, scrolled);

    let min_y = if scrolled { lay.header_h } else { 0.0 };
    raw_dirty
        .into_iter()
        .filter_map(|r| clip_rect_to_band(r, lay.viewport_w, min_y, lay.viewport_h))
        .collect()
}

/// Layer 3（Transient Layer · 瞬态层）：光标、临时提示、拖动预览、过渡特效（严格绘制于动态层之上）
pub fn render_gallery_page_transient(
    frame: &mut GlassFrameBuilder,
    tr: &TransientOverlayState,
) -> Vec<RectF> {
    let mut dirty = Vec::new();
    let light = frame.palette.is_light();
    let inv_s = 1.0 / frame.painter.scale().max(1.0);
    let vw = frame.overlay.width() as f32 * inv_s;
    let vh = frame.overlay.height() as f32 * inv_s;

    // 1. 拖动预览胶囊（独立浮于动态层与静态层之上）
    if let Some((rect, label)) = &tr.drag_preview {
        let preview_bg = if light {
            Color::from_rgba8(255, 255, 255, 215)
        } else {
            Color::from_rgba8(28, 38, 56, 224)
        };
        let border = if light {
            Color::from_rgba8(14, 165, 233, 210)
        } else {
            Color::from_rgba8(56, 189, 248, 225)
        };
        KitPainter::fill_rounded_rect(frame.overlay, *rect, rect.h * 0.45, preview_bg);
        KitPainter::stroke_rounded_rect(frame.overlay, *rect, rect.h * 0.45, 1.5, border);
        frame.painter.draw_text_centered(
            frame.overlay,
            label,
            *rect,
            12.0,
            true,
            frame.palette.ink_primary,
        );
        dirty.push(RectF::new(
            rect.x - 4.0,
            rect.y - 4.0,
            rect.w + 8.0,
            rect.h + 8.0,
        ));
    }

    // 2. 光标与随动临时提示 Tooltip
    if tr.cursor_visible {
        let (cx, cy) = tr.cursor_pos;
        let outer_halo = if light {
            Color::from_rgba8(14, 165, 233, 72)
        } else {
            Color::from_rgba8(56, 189, 248, 92)
        };
        let core_col = if light {
            Color::from_rgba8(15, 23, 42, 235)
        } else {
            Color::from_rgba8(248, 250, 252, 242)
        };
        KitPainter::fill_circle(frame.overlay, cx, cy, 13.0, outer_halo);
        KitPainter::stroke_rounded_rect(
            frame.overlay,
            RectF::new(cx - 10.0, cy - 10.0, 20.0, 20.0),
            10.0,
            1.5,
            Color::from_rgba8(56, 189, 248, 225),
        );
        KitPainter::fill_circle(frame.overlay, cx, cy, 3.2, core_col);
        dirty.push(RectF::new(cx - 16.0, cy - 16.0, 32.0, 32.0));
    }

    if let Some(tip) = &tr.tooltip {
        let (cx, cy) = tr.cursor_pos;
        let tw = (frame.painter.measure_text_width(tip, 11.5, true) + 22.0)
            .clamp(80.0, (vw - 24.0).clamp(120.0, 360.0));
        let th = 26.0;
        let tx = (cx + 18.0).min((vw - tw - 12.0).max(12.0)).max(12.0);
        let ty = (cy - 34.0).clamp(12.0, (vh - th - 12.0).max(12.0));
        let tip_rect = RectF::new(tx, ty, tw, th);
        let tip_bg = if light {
            Color::from_rgba8(15, 23, 42, 220)
        } else {
            Color::from_rgba8(241, 245, 249, 228)
        };
        let tip_ink = if light {
            Color::from_rgba8(248, 250, 252, 255)
        } else {
            Color::from_rgba8(15, 23, 42, 255)
        };
        KitPainter::fill_rounded_rect(frame.overlay, tip_rect, 13.0, tip_bg);
        frame
            .painter
            .draw_text_centered(frame.overlay, tip, tip_rect, 11.5, true, tip_ink);
        dirty.push(RectF::new(tx - 4.0, ty - 4.0, tw + 8.0, th + 8.0));
    }

    // 3. 过渡特效微章（如页面切换过渡或脉冲提示，锚定在视口右下角）
    if tr.transition_alpha > 0.01 {
        let a = (tr.transition_alpha.clamp(0.0, 1.0) * 210.0).round() as u8;
        let badge = RectF::new((vw - 192.0).max(12.0), (vh - 54.0).max(12.0), 156.0, 24.0);
        KitPainter::fill_rounded_rect(
            frame.overlay,
            badge,
            12.0,
            Color::from_rgba8(56, 189, 248, a),
        );
        frame.painter.draw_text_centered(
            frame.overlay,
            "Transient Transition",
            badge,
            10.5,
            true,
            Color::from_rgba8(255, 255, 255, a),
        );
        dirty.push(RectF::new(
            badge.x - 4.0,
            badge.y - 4.0,
            badge.w + 8.0,
            badge.h + 8.0,
        ));
    }

    dirty
}

/// Page 1 静态层：Components #1..#6, #8..#10（静息/背景/渐变/交互式静态控件，配合 RetainedLayerCache 仅在变更时构建）
fn render_page_controls_static(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) {
    let lay = &cfg.layout;
    let p1 = &lay.p1;
    let stage = &cfg.stage;

    // --- Card 1: #1 GlassButton ---
    if lay.is_card_visible(p1.c1) {
        draw_section_card_bg(
            frame,
            p1.c1,
            "#1 GlassButton — Tint 0→1 · Square · Auto-Contrast · Press Light · Cohesion",
            "Click any button · Drag Pull · Coral #FF6B35 calibration discs prove optical refraction",
        );

        let disc_r = (p1.tint_btns[0].w * 0.22).clamp(18.0, 25.0);
        for btn in &stage.tint_btns {
            let (cx, cy) = btn.rect.center();
            KitPainter::fill_circle(
                frame.underlay,
                cx,
                cy,
                disc_r,
                Color::from_rgba8(255, 107, 53, 245),
            );
            btn.render(frame);
        }

        for btn in &stage.row2_btns {
            btn.render(frame);
        }

        // Row 3: Neighbor Cohesion SDF Melt Bridge (with conducted press light) + Rubber-band Pull
        let coh_bar_x = (p1.coh_l.x - 8.0).max(p1.c1.x + 12.0);
        let coh_bar_right = (p1.coh_r.x + p1.coh_r.w + 8.0).min(p1.c1.x + p1.c1.w - 12.0);
        let coh_bar = RectF::new(
            coh_bar_x,
            p1.coh_l.y + 10.0,
            (coh_bar_right - coh_bar_x).max(40.0),
            24.0,
        );
        KitPainter::fill_gradient_rounded_rect(
            frame.underlay,
            coh_bar,
            12.0,
            Point::from_xy(coh_bar.x, coh_bar.y),
            Point::from_xy(coh_bar.x + coh_bar.w, coh_bar.y),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(14, 165, 233, 215)),
                GradientStop::new(1.0, Color::from_rgba8(139, 92, 246, 215)),
            ],
        );
        GlassButton::render_cohesion_pair(&stage.coh_l, &stage.coh_r, 24.0, frame);

        let hint_x = p1.pulled.x + p1.pulled.w + 14.0;
        let hint_w = p1.c1.x + p1.c1.w - 16.0 - hint_x;
        if hint_w >= 80.0 {
            frame.painter.draw_text_left(
                frame.overlay,
                "Cohesion conducts press light · Drag Pull",
                hint_x,
                p1.pulled.y + 14.0,
                hint_w,
                11.0,
                false,
                frame.palette.ink_secondary,
            );
        }
    }

    // --- Card 2: #2 GlassActionButton & #3 GlassButtonGroup ---
    if lay.is_card_visible(p1.c2) {
        draw_section_card_bg(
            frame,
            p1.c2,
            "#2 GlassActionButton (Idle/Melt/Done/Error) & #3 GlassButtonGroup (H/V/Reveal)",
            "Click ActionButtons to run full 6-phase lifecycle · Click ButtonGroup items to press & reveal",
        );

        stage.act_idle.render(frame);
        stage.act_done.render(frame);
        stage.act_err.render(frame);

        for (r, cap) in [
            (p1.act_idle, "Idle Droplet"),
            (p1.act_melt, "SDF Melt Bridge"),
            (p1.act_done, "Done + Burst"),
            (p1.act_err, "Error Split Retry"),
        ] {
            let max_w = (p1.c2.x + p1.c2.w - 12.0 - r.x).max(60.0);
            frame.painter.draw_text_left(
                frame.overlay,
                cap,
                r.x + 2.0,
                r.y + r.h + 6.0,
                (r.w + 34.0).min(max_w),
                10.5,
                false,
                frame.palette.ink_muted,
            );
        }

        stage.bg_h.render(frame);
        frame.painter.draw_text_left(
            frame.overlay,
            "Horizontal: Reveal label · Separator · Text slot · Press light",
            p1.bg_h.x + 2.0,
            p1.bg_h.y + p1.bg_h.h + 10.0,
            p1.bg_h.w,
            11.0,
            false,
            frame.palette.ink_muted,
        );
        stage.bg_v.render(frame);
    }

    // --- Row 2: Card A (#4 Tabs + #5 Badge + #22 Counter) ---
    if lay.is_card_visible(p1.ca) {
        draw_section_card_bg(
            frame,
            p1.ca,
            "#4 GlassTabs · #5 Badge · #22 Counter",
            "Click/drag Tabs to spin #22 Counter drum · Hover/click Badges",
        );
        stage.tabs_icons.render(frame);
        frame.painter.draw_text_left(
            frame.overlay,
            "Mid-travel crystal lens (0.20x optical mag + stretch)",
            p1.tabs_move.x + 2.0,
            p1.tabs_move.y + p1.tabs_move.h + 8.0,
            p1.tabs_move.w,
            10.5,
            false,
            frame.palette.ink_muted,
        );
        stage.tabs_v.render(frame);
    }

    // --- Row 2: Card B (#6 Slide + #10 Checkbox) ---
    if lay.is_card_visible(p1.cb) {
        draw_section_card_bg(
            frame,
            p1.cb,
            "#6 GlassSlideToConfirm & #10 GlassCheckbox",
            "Drag slider pills to confirm · Click Checkboxes to toggle",
        );
        KitPainter::fill_gradient_rounded_rect(
            frame.underlay,
            p1.slide_bare,
            20.0,
            Point::from_xy(p1.slide_bare.x, p1.slide_bare.y),
            Point::from_xy(p1.slide_bare.x + p1.slide_bare.w, p1.slide_bare.y),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(56, 189, 248, 225)),
                GradientStop::new(0.5, Color::from_rgba8(168, 85, 247, 225)),
                GradientStop::new(1.0, Color::from_rgba8(249, 115, 22, 225)),
            ],
        );
        stage.slide_done.render(frame);
        for cb_item in &stage.checkboxes {
            cb_item.render(frame);
        }
    }

    // --- Row 2: Card C (#8 Slider + #9 Switch) ---
    if lay.is_card_visible(p1.cc) {
        draw_section_card_bg(
            frame,
            p1.cc,
            "#8 GlassSlider / Range & #9 GlassSwitch",
            "Click/drag Sliders & Range handles · Click Switches to toggle",
        );
        stage.sl_labeled.render(frame);
        stage.sl_range.render(frame);
        stage.sw_off.render(frame);
        stage.sw_mid.render(frame);
        stage.sw_labeled.render(frame);

        frame.painter.draw_text_left(
            frame.overlay,
            "Off",
            p1.sw_off.x + 20.0,
            p1.sw_off.y + p1.sw_off.h + 4.0,
            40.0,
            10.5,
            false,
            frame.palette.ink_muted,
        );
        frame.painter.draw_text_left(
            frame.overlay,
            "Lens",
            p1.sw_mid.x + 17.0,
            p1.sw_mid.y + p1.sw_mid.h + 4.0,
            50.0,
            10.5,
            true,
            frame.palette.ink_secondary,
        );
    }

    // --- Row 3: Live Optical Refraction & Kinetic Calibration Bench (Static Backdrop) ---
    if lay.is_card_visible(p1.strip) {
        draw_section_card_bg(
            frame,
            p1.strip,
            "Live Optical Refraction & Kinetic Calibration Bench (Interactive + --anim-t)",
            "Click or drag any bench control to take manual control over the high-contrast spectrum rail",
        );
        for &rail in &p1.strip_rails {
            KitPainter::fill_gradient_rounded_rect(
                frame.underlay,
                rail,
                rail.h * 0.5,
                Point::from_xy(rail.x, rail.y),
                Point::from_xy(rail.x + rail.w, rail.y),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(255, 82, 82, 235)),
                    GradientStop::new(0.25, Color::from_rgba8(255, 179, 0, 235)),
                    GradientStop::new(0.50, Color::from_rgba8(34, 197, 94, 235)),
                    GradientStop::new(0.75, Color::from_rgba8(14, 165, 233, 235)),
                    GradientStop::new(1.0, Color::from_rgba8(139, 92, 246, 235)),
                ],
            );
            let stripe_h = if p1.strip_two_rows { 76.0 } else { 114.0 };
            let stripe_y = rail.y + (rail.h - stripe_h) * 0.5;
            let mut sx = rail.x + 30.0;
            let sx_max = rail.x + rail.w - 28.0;
            while sx < sx_max {
                KitPainter::fill_rounded_rect(
                    frame.underlay,
                    RectF::new(sx, stripe_y, 8.0, stripe_h),
                    4.0,
                    Color::from_rgba8(15, 23, 42, 46),
                );
                sx += 60.0;
            }
        }
    }
}

/// Page 1 动态层：绘制运动/拖拽控件并返回精确脏矩形集合
fn render_page_controls_dynamic(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) -> Vec<RectF> {
    let t = cfg.anim_t;
    let lay = &cfg.layout;
    let p1 = &lay.p1;
    let stage = &cfg.stage;
    let mut dirty = Vec::with_capacity(10);

    if lay.is_card_visible(p1.c1) {
        if stage.pulled_user_active {
            stage.pulled.render(frame);
            dirty.push(RectF::new(
                p1.pulled.x - 32.0,
                p1.pulled.y - 26.0,
                p1.pulled.w + 64.0,
                p1.pulled.h + 52.0,
            ));
        } else {
            let mut pulled = stage.pulled.clone();
            pulled.set_drag_delta(16.0 * (t * 2.2).sin().max(0.45), -4.0);
            pulled.render(frame);
            dirty.push(RectF::new(
                p1.pulled.x - 16.0,
                p1.pulled.y - 16.0,
                p1.pulled.w + 48.0,
                p1.pulled.h + 32.0,
            ));
        }
    }

    if lay.is_card_visible(p1.c2) {
        if stage.act_melt_user {
            stage.act_melt.render(frame);
        } else {
            let mut act_melt = stage.act_melt.clone();
            act_melt.phase = ActionPhase::Melting(0.32 + 0.12 * (t * 2.0).sin());
            act_melt.press_spring.snap(0.80);
            act_melt.render(frame);
        }
        dirty.push(RectF::new(
            p1.act_melt.x - 10.0,
            p1.act_melt.y - 8.0,
            p1.act_melt.w + 66.0,
            p1.act_melt.h + 16.0,
        ));
    }

    if lay.is_card_visible(p1.ca) {
        if stage.tabs_move_user {
            stage.tabs_move.render(frame);
        } else {
            let mut tabs_move = stage.tabs_move.clone();
            tabs_move.thumb_pos.value = 0.72 + 0.55 * (t * 1.4).sin().abs();
            tabs_move.thumb_pos.velocity = 3.2;
            tabs_move.press_spring.snap(0.95);
            tabs_move.render(frame);
        }
        dirty.push(RectF::new(
            p1.tabs_move.x - 8.0,
            p1.tabs_move.y - 8.0,
            p1.tabs_move.w + 16.0,
            p1.tabs_move.h + 16.0,
        ));

        if cfg.live_interactive {
            for b in &stage.badges {
                b.render(frame);
            }
        } else {
            let speeds = [(44.0f32, 0.0f32), (52.0, 18.0), (38.0, 36.0)];
            for (i, b_src) in stage.badges.iter().enumerate() {
                let mut b = b_src.clone();
                b.marquee_offset = t * speeds[i].0 + speeds[i].1;
                b.render(frame);
            }
        }
        let b_left = p1.badges[0].x - 6.0;
        let b_right = p1.badges[2].x + p1.badges[2].w + 6.0;
        dirty.push(RectF::new(
            b_left,
            p1.badges[0].y - 6.0,
            b_right - b_left,
            p1.badges[0].h + 12.0,
        ));

        let cnt_col = if frame.palette.is_light() {
            Color::from_rgba8(14, 116, 144, 245)
        } else {
            Color::from_rgba8(56, 189, 248, 248)
        };
        let cnt_rect = stage.p1_tabs_counter.render_right_aligned(
            frame.painter,
            frame.overlay,
            p1.ca.x + p1.ca.w - 18.0,
            p1.ca.y + 9.0,
            14.5,
            true,
            cnt_col,
        );
        dirty.push(RectF::new(
            cnt_rect.x - 4.0,
            cnt_rect.y - 4.0,
            cnt_rect.w + 8.0,
            cnt_rect.h + 8.0,
        ));
    }

    if lay.is_card_visible(p1.cb) {
        let mut s1 = stage.slide_fill.clone();
        if !cfg.live_interactive {
            s1.shimmer_phase = (t * 0.8) % 1.0;
        }
        s1.render(frame);

        if stage.slide_bare_user {
            stage.slide_bare.render(frame);
        } else {
            let mut s2 = stage.slide_bare.clone();
            s2.set_progress(0.45 + 0.16 * (t * 1.6).sin(), true);
            s2.press_spring.snap(0.95);
            s2.shimmer_phase = (t * 0.8 + 0.35) % 1.0;
            s2.render(frame);
        }

        if stage.slide_pend_user {
            stage.slide_pend.render(frame);
        } else {
            let mut s3_pend = stage.slide_pend.clone();
            s3_pend.set_pending(t * 2.5);
            s3_pend.render(frame);
        }
        let s_top = p1.slide_fill.y - 6.0;
        let s_bot = p1.slide_bare.y + p1.slide_bare.h + 6.0;
        dirty.push(RectF::new(
            p1.slide_fill.x - 6.0,
            s_top,
            p1.slide_fill.w + 12.0,
            s_bot - s_top,
        ));
        dirty.push(RectF::new(
            p1.slide_pend.x - 6.0,
            p1.slide_pend.y - 6.0,
            p1.slide_pend.w + 12.0,
            p1.slide_pend.h + 12.0,
        ));
    }

    if lay.is_card_visible(p1.cc) {
        if stage.sl_held_user {
            stage.sl_held.render(frame);
        } else {
            let mut sl_held = stage.sl_held.clone();
            sl_held.value = 0.56 + 0.12 * (t * 1.5).sin();
            sl_held.press_spring.snap(1.0);
            sl_held.velocity = 320.0;
            sl_held.render(frame);
        }
        dirty.push(RectF::new(
            p1.sl_held.x - 10.0,
            p1.sl_held.y - 10.0,
            p1.sl_held.w + 20.0,
            p1.sl_held.h + 20.0,
        ));
    }

    if lay.is_card_visible(p1.strip) {
        if stage.k_btn_user {
            stage.k_btn.render(frame);
        } else {
            let mut k_btn = stage.k_btn.clone();
            k_btn.hover_wobble.x.value = 1.0 + 0.04 * (t * 3.0).sin();
            k_btn.hover_wobble.y.value = 1.0 + 0.04 * (t * 2.2 - 0.8).sin();
            k_btn.render(frame);
        }

        if stage.k_act_user {
            stage.k_act.render(frame);
        } else {
            let mut k_act = stage.k_act.clone();
            k_act.phase = ActionPhase::Pending(t * 2.6);
            k_act.render(frame);
        }

        if stage.k_tabs_user {
            stage.k_tabs.render(frame);
        } else {
            let mut k_tabs = stage.k_tabs.clone();
            k_tabs.thumb_pos.value = 1.0 + 0.85 * (t * 1.8).sin();
            k_tabs.thumb_pos.velocity = 2.8 * (t * 1.8).cos();
            k_tabs.press_spring.snap(0.95);
            k_tabs.render(frame);
        }

        if stage.k_slider_user {
            stage.k_slider.render(frame);
        } else {
            let mut k_slider = stage.k_slider.clone();
            k_slider.value = 0.5 + 0.32 * (t * 1.6).sin();
            k_slider.press_spring.snap(1.0);
            k_slider.velocity = 400.0 * (t * 1.6).cos();
            k_slider.render(frame);
        }

        if stage.k_sw_user {
            stage.k_sw.render(frame);
        } else {
            let mut k_sw = stage.k_sw.clone();
            k_sw.travel.value = 0.5 + 0.42 * (t * 1.8).sin();
            k_sw.press_spring.snap(0.95);
            k_sw.render(frame);
        }

        if cfg.live_interactive {
            stage.k_badge.render(frame);
        } else {
            let mut k_badge = stage.k_badge.clone();
            k_badge.marquee_offset = t * 56.0;
            k_badge.render(frame);
        }

        let status_y = p1.strip.y + p1.strip.h - 32.0;
        frame.painter.draw_text_left(
            frame.overlay,
            &format!(
                "Interactive Stage: anim_t = {:.2}s  |  Single Instanced Vulkan 1.3 Draw  |  [1-4] Pages · [T] Theme · [F11] Fullscreen",
                t
            ),
            p1.strip.x + 24.0,
            status_y,
            (p1.strip.w - 48.0).max(200.0),
            12.0,
            false,
            frame.palette.ink_secondary,
        );
        dirty.push(RectF::new(
            p1.strip.x + 12.0,
            p1.strip.y + 56.0,
            p1.strip.w - 24.0,
            p1.strip.h - 62.0,
        ));
    }

    dirty
}

/// Page 2 静态层：Components #11..#16, #18（静息与点击切换的弹层/菜单/表单/手风琴）
fn render_page_overlays_static(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) {
    let lay = &cfg.layout;
    let p2 = &lay.p2;
    let stage = &cfg.stage;

    if lay.is_card_visible(p2.c1) {
        draw_section_card_bg(
            frame,
            p2.c1,
            "#11 GlassSelect",
            "Click triggers to open/select · Stretch→Parted neck",
        );
        KitPainter::fill_gradient_rounded_rect(
            frame.underlay,
            RectF::new(p2.c1.x + 18.0, p2.c1.y + 172.0, p2.c1.w - 36.0, 28.0),
            14.0,
            Point::from_xy(p2.c1.x + 18.0, p2.c1.y + 172.0),
            Point::from_xy(p2.c1.x + p2.c1.w - 18.0, p2.c1.y + 172.0),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(56, 189, 248, 210)),
                GradientStop::new(1.0, Color::from_rgba8(129, 140, 248, 210)),
            ],
        );
        stage.sel_closed.render(frame);
    }

    if lay.is_card_visible(p2.c2) {
        draw_section_card_bg(
            frame,
            p2.c2,
            "#12 GlassDropdownMenu",
            "Click to open/close & select actions",
        );
        KitPainter::fill_circle(
            frame.underlay,
            p2.c2.x + p2.c2.w * 0.71,
            p2.c2.y + 240.0,
            56.0,
            Color::from_rgba8(255, 107, 53, 195),
        );
        stage.dropdown.render(frame);
    }

    if lay.is_card_visible(p2.c3) {
        draw_section_card_bg(
            frame,
            p2.c3,
            "#13 GlassPopover",
            "Click triggers & Cancel/Apply to morph open/close",
        );
        KitPainter::fill_circle(
            frame.underlay,
            p2.c3.x + p2.c3.w * 0.24,
            p2.c3.y + 280.0,
            56.0,
            Color::from_rgba8(34, 197, 94, 185),
        );
        stage.pop_closed.render(frame);
        stage.pop_open.render(frame);
    }

    if lay.is_card_visible(p2.c4) {
        draw_section_card_bg(
            frame,
            p2.c4,
            "#14 GlassMenu (iOS 26 4-Spring Throw)",
            "Click Menu pill to throw open · Checkbox / Theme / Submenu",
        );
        KitPainter::fill_gradient_rounded_rect(
            frame.underlay,
            RectF::new(p2.c4.x + 16.0, p2.c4.y + 224.0, p2.c4.w - 32.0, 44.0),
            22.0,
            Point::from_xy(p2.c4.x + 16.0, p2.c4.y + 224.0),
            Point::from_xy(p2.c4.x + p2.c4.w - 16.0, p2.c4.y + 224.0),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(236, 72, 153, 185)),
                GradientStop::new(1.0, Color::from_rgba8(59, 130, 246, 185)),
            ],
        );
        stage.menu.render(frame);
    }

    if lay.is_card_visible(p2.b1) {
        draw_section_card_bg(
            frame,
            p2.b1,
            "#15 GlassSearch",
            "Click bar or 4 layer droplets to toggle query & filters",
        );
        frame.painter.draw_text_left(
            frame.overlay,
            "Idle: click bar to type or click 4 trailing layer droplets",
            p2.b1.x + 22.0,
            p2.srch_idle.y + p2.srch_idle.h + 6.0,
            (p2.b1.w - 44.0).max(160.0),
            10.5,
            false,
            frame.palette.ink_muted,
        );
        stage.srch_active.render(frame);
    }

    if lay.is_card_visible(p2.b2) {
        draw_section_card_bg(
            frame,
            p2.b2,
            "#16 GlassInput",
            "Click inputs to focus · Click × clear droplet · Click Error to shake",
        );
        stage.inp_adorn.render(frame);
        stage.inp_typed.render(frame);
    }

    if lay.is_card_visible(p2.b3) {
        draw_section_card_bg(
            frame,
            p2.b3,
            "#18 GlassAccordion — Compact Pills & Bouncing Tiles",
            "Click any Pill/Tile row or ↑/↓/× nav discs to expand & collapse",
        );
        frame.painter.draw_text_left(
            frame.overlay,
            "Compact Pills + Nav Discs",
            p2.acc_pills_origin.0 + 2.0,
            p2.b3.y + 56.0,
            p2.acc_pills_w,
            11.0,
            true,
            frame.palette.ink_secondary,
        );
        stage.acc_pills.render(frame);

        frame.painter.draw_text_left(
            frame.overlay,
            "Bouncing Tiles (4-Corner SDF)",
            p2.acc_tiles_origin.0,
            p2.b3.y + 56.0,
            p2.acc_tiles_w,
            11.0,
            true,
            frame.palette.ink_secondary,
        );
        stage.acc_tiles.render(frame);
    }
}

/// Page 2 动态层：绘制 `sel_open` / `srch_idle` / `inp_err` 并返回精确脏矩形
fn render_page_overlays_dynamic(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) -> Vec<RectF> {
    let t = cfg.anim_t;
    let lay = &cfg.layout;
    let p2 = &lay.p2;
    let stage = &cfg.stage;
    let mut dirty = Vec::with_capacity(3);

    if lay.is_card_visible(p2.c1) {
        if stage.sel_open_user {
            stage.sel_open.render(frame);
        } else {
            let mut sel_open = stage.sel_open.clone();
            sel_open.open_spring.value = (0.80 + 0.08 * (t * 1.5).sin()).clamp(0.72, 0.90);
            sel_open.render(frame);
        }
        dirty.push(RectF::new(
            p2.sel_open.x - 10.0,
            p2.sel_open.y - 28.0,
            p2.sel_open.w + 20.0,
            246.0,
        ));
    }

    if lay.is_card_visible(p2.b1) {
        let mut srch_idle = stage.srch_idle.clone();
        srch_idle.pulse_phase = t * 3.0;
        srch_idle.render(frame);
        let srch_h =
            if !stage.srch_idle.query.is_empty() || stage.srch_idle.expand_spring.value > 0.02 {
                196.0
            } else {
                50.0
            };
        dirty.push(RectF::new(
            p2.srch_idle.x - 8.0,
            p2.srch_idle.y - 6.0,
            p2.srch_idle.w + 16.0,
            srch_h,
        ));
    }

    if lay.is_card_visible(p2.b2) {
        if stage.inp_err_user {
            stage.inp_err.render(frame);
        } else {
            let mut inp_err = stage.inp_err.clone();
            inp_err.shake_progress = 0.20 + 0.35 * (t * 2.0).sin().abs();
            inp_err.clear_drop_spring.snap(0.62);
            inp_err.render(frame);
        }
        dirty.push(RectF::new(
            p2.inp_err.x - 16.0,
            p2.inp_err.y - 28.0,
            p2.inp_err.w + 32.0,
            118.0,
        ));
    }

    dirty
}

/// Page 3 静态层：Components #7/#17/#19/#20 卡片底板、Toasters 与双 GlassDialog 复杂渐变舞台
fn render_page_surfaces_static(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) {
    let lay = &cfg.layout;
    let p3 = &lay.p3;
    let stage = &cfg.stage;

    if lay.is_card_visible(p3.c_cards) {
        draw_section_card_bg(
            frame,
            p3.c_cards,
            "#7 GlassCard — Weather · Activity Ring · Batteries over Scrolling Pill Marquee",
            "Hover cards to accelerate counter-scrolling edge-faded pill rows beneath convex glass rims",
        );
    }

    if lay.is_card_visible(p3.c_reel) {
        draw_section_card_bg(
            frame,
            p3.c_reel,
            "#20 GlassDateReel — 5-Wheel DateTime & 3-Wheel Time (20°/row 3D Drum)",
            "Click upper/lower rows, drag vertically to flick with inertia, or scroll mouse wheel over any column",
        );
    }

    if lay.is_card_visible(p3.c_toast) {
        draw_section_card_bg(
            frame,
            p3.c_toast,
            "#19 GlassToaster — Collapsed Pile & Expanded Notification Center (6 Types + Avatar)",
            "Click pile to cycle · Click Show less / Clear / Retry to interact",
        );
        let toast_stops = vec![
            GradientStop::new(0.0, Color::from_rgba8(16, 185, 129, 175)),
            GradientStop::new(0.5, Color::from_rgba8(59, 130, 246, 175)),
            GradientStop::new(1.0, Color::from_rgba8(249, 115, 22, 175)),
        ];
        if !p3.toast_stacked {
            let strip = RectF::new(p3.c_toast.x + 20.0, p3.c_toast.y + 98.0, p3.c_toast.w - 40.0, 26.0);
            KitPainter::fill_gradient_rounded_rect(
                frame.underlay,
                strip,
                13.0,
                Point::from_xy(strip.x, strip.y),
                Point::from_xy(strip.x + strip.w, strip.y),
                toast_stops,
            );
        } else {
            let s1 = RectF::new(p3.c_toast.x + 20.0, p3.toaster_pile.y + 18.0, p3.c_toast.w - 40.0, 24.0);
            let s2 = RectF::new(p3.c_toast.x + 20.0, p3.toaster_expanded.y + 30.0, p3.c_toast.w - 40.0, 24.0);
            KitPainter::fill_gradient_rounded_rect(
                frame.underlay,
                s1,
                12.0,
                Point::from_xy(s1.x, s1.y),
                Point::from_xy(s1.x + s1.w, s1.y),
                toast_stops.clone(),
            );
            KitPainter::fill_gradient_rounded_rect(
                frame.underlay,
                s2,
                12.0,
                Point::from_xy(s2.x, s2.y),
                Point::from_xy(s2.x + s2.w, s2.y),
                toast_stops,
            );
        }

        stage.toaster_pile.render(frame);
        let pile_cap_y = if p3.toast_stacked {
            p3.toaster_pile.y + 76.0
        } else {
            p3.c_toast.y + 186.0
        };
        frame.painter.draw_text_left(
            frame.overlay,
            "Collapsed pile (click to cycle stack)",
            p3.toaster_pile.x + 4.0,
            pile_cap_y,
            p3.toaster_pile.w,
            10.5,
            false,
            frame.palette.ink_muted,
        );
        stage.toaster_expanded.render(frame);
        if stage.toaster_expanded.toasts.is_empty() {
            frame.painter.draw_text_left(
                frame.overlay,
                "All cleared — click here to restore",
                p3.toaster_expanded.x + 16.0,
                p3.toaster_expanded.y + 42.0,
                (p3.toaster_expanded.w - 24.0).max(120.0),
                12.0,
                true,
                frame.palette.ink_secondary,
            );
        }
    }

    if lay.is_card_visible(p3.c_dlg) {
        draw_section_card_bg(
            frame,
            p3.c_dlg,
            "#17 GlassDialog — Center-Scale Spring · Icon · Form · Checkbox · 3-Button Stack",
            "Click Checkbox or Cancel/Save buttons to dismiss with center-scale spring; click stage to reopen",
        );

        let stage1 = p3.stage1;
        KitPainter::fill_gradient_rounded_rect(
            frame.underlay,
            stage1,
            22.0,
            Point::from_xy(stage1.x, stage1.y),
            Point::from_xy(stage1.x + stage1.w, stage1.y + stage1.h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(56, 189, 248, 220)),
                GradientStop::new(0.5, Color::from_rgba8(129, 140, 248, 215)),
                GradientStop::new(1.0, Color::from_rgba8(244, 114, 182, 220)),
            ],
        );
        KitPainter::fill_circle(
            frame.underlay,
            stage1.x + stage1.w * 0.19,
            stage1.y + stage1.h * 0.32,
            74.0,
            Color::from_rgba8(255, 210, 90, 220),
        );
        KitPainter::fill_circle(
            frame.underlay,
            stage1.x + stage1.w * 0.83,
            stage1.y + stage1.h * 0.76,
            80.0,
            Color::from_rgba8(16, 185, 129, 210),
        );
        stage.dlg1.render(frame);
        if !stage.dlg1.open && stage.dlg1.open_spring.value < 0.05 {
            GlassButton::clear(
                "Reopen Preset Dialog",
                RectF::new(
                    stage1.x + (stage1.w - 200.0) * 0.5,
                    stage1.y + (stage1.h - 42.0) * 0.5,
                    200.0,
                    42.0,
                ),
                ControlSize::Md,
                0.16,
            )
            .render(frame);
        }

        let stage2 = p3.stage2;
        KitPainter::fill_gradient_rounded_rect(
            frame.underlay,
            stage2,
            22.0,
            Point::from_xy(stage2.x, stage2.y),
            Point::from_xy(stage2.x + stage2.w, stage2.y + stage2.h),
            vec![
                GradientStop::new(0.0, Color::from_rgba8(30, 41, 59, 235)),
                GradientStop::new(0.55, Color::from_rgba8(91, 33, 182, 225)),
                GradientStop::new(1.0, Color::from_rgba8(239, 68, 68, 215)),
            ],
        );
        KitPainter::fill_circle(
            frame.underlay,
            stage2.x + stage2.w * 0.22,
            stage2.y + stage2.h * 0.69,
            74.0,
            Color::from_rgba8(251, 146, 60, 210),
        );
        stage.dlg2.render(frame);
        if !stage.dlg2.open && stage.dlg2.open_spring.value < 0.05 {
            GlassButton::clear(
                "Reopen Alert Dialog",
                RectF::new(
                    stage2.x + (stage2.w - 192.0) * 0.5,
                    stage2.y + (stage2.h - 42.0) * 0.5,
                    192.0,
                    42.0,
                ),
                ControlSize::Md,
                0.16,
            )
            .render(frame);
        }
    }

    if lay.is_card_visible(p3.c_carousel) {
        draw_section_card_bg(
            frame,
            p3.c_carousel,
            "#23 GlassCarousel — Horizontal & Vertical · Glisse Bezel Edge Glass · Budding Controls",
            "Drag slides with iOS rubber-band overdrag · Click arrows, dots, play droplet, or wheel over track",
        );
    }
}

/// Page 3 动态层：仅重绘滚动跑马灯 + 3 枚 GlassCard + 双交互式 GlassDateReel + 双向 GlassCarousel
fn render_page_surfaces_dynamic(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) -> Vec<RectF> {
    let t = cfg.anim_t;
    let lay = &cfg.layout;
    let p3 = &lay.p3;
    let stage = &cfg.stage;
    let mut dirty = Vec::with_capacity(3);

    if lay.is_card_visible(p3.c_cards) {
        GlassCard::paint_marquee_pills_underlay(
            frame,
            RectF::new(p3.c_cards.x + 16.0, p3.c_cards.y + 56.0, p3.c_cards.w - 32.0, 198.0),
            t * 1.4 * stage.card_boost,
        );

        let mut weather = stage.card_weather.clone();
        weather.scroll_phase = t * 1.5;
        weather.render(frame);

        let mut activity = stage.card_activity.clone();
        activity.scroll_phase = t * 1.3;
        activity.render(frame);

        let mut batteries = stage.card_batteries.clone();
        batteries.scroll_phase = t * 1.1;
        batteries.render(frame);
        dirty.push(RectF::new(
            p3.c_cards.x + 10.0,
            p3.c_cards.y + 50.0,
            p3.c_cards.w - 20.0,
            212.0,
        ));
    }

    if lay.is_card_visible(p3.c_reel) {
        // 双 3D 圆柱滚轮完全由真实交互状态（点击/拖拽惯性/滚轮）驱动，静息时绝对静止零异常晃动！
        stage.dt_reel.render(frame);
        stage.time_reel.render(frame);
        dirty.push(RectF::new(
            p3.c_reel.x + 14.0,
            p3.c_reel.y + 54.0,
            p3.c_reel.w - 28.0,
            p3.c_reel.h - 62.0,
        ));
    }

    if lay.is_card_visible(p3.c_carousel) {
        stage.carousel_h.render(frame);
        stage.carousel_v.render(frame);
        dirty.push(RectF::new(
            p3.c_carousel.x + 12.0,
            p3.c_carousel.y + 48.0,
            p3.c_carousel.w - 24.0,
            p3.c_carousel.h - 52.0,
        ));
    }

    dirty
}

/// Page 4 静态层：Hero 渐变舞台、5 枚光学折射圆、NowPlaying/Schedule 卡片、DateReel、Tabs、按钮与 Toast
fn render_page_sweep_static(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) {
    let p4 = &cfg.layout.p4;
    let stage = &cfg.stage;
    let hero = p4.hero;
    let hero_stops = if frame.palette.is_light() {
        vec![
            GradientStop::new(0.0, Color::from_rgba8(224, 242, 254, 235)),
            GradientStop::new(0.5, Color::from_rgba8(237, 233, 254, 235)),
            GradientStop::new(1.0, Color::from_rgba8(254, 243, 199, 235)),
        ]
    } else {
        vec![
            GradientStop::new(0.0, Color::from_rgba8(14, 22, 40, 240)),
            GradientStop::new(0.5, Color::from_rgba8(24, 20, 52, 240)),
            GradientStop::new(1.0, Color::from_rgba8(16, 32, 46, 240)),
        ]
    };
    KitPainter::fill_gradient_rounded_rect(
        frame.underlay,
        hero,
        28.0,
        Point::from_xy(hero.x, hero.y),
        Point::from_xy(hero.x + hero.w, hero.y + hero.h),
        hero_stops,
    );
    let circle_colors = [
        Color::from_rgba8(14, 165, 233, 210),
        Color::from_rgba8(255, 107, 53, 205),
        Color::from_rgba8(139, 92, 246, 205),
        Color::from_rgba8(16, 185, 129, 205),
        Color::from_rgba8(236, 72, 153, 200),
    ];
    for (&(cx, cy, r), col) in p4.circles.iter().zip(circle_colors) {
        KitPainter::fill_circle(frame.underlay, cx, cy, r, col);
    }

    stage.p4_now_playing.render(frame);
    stage.p4_schedule.render(frame);
    stage.p4_reel.render(frame);

    let mut tabs = stage.p4_tabs.clone();
    if !cfg.live_interactive {
        let sel = if cfg.gather_mode {
            2
        } else {
            match cfg.sweep_origin {
                SweepOrigin::Top => 0,
                SweepOrigin::Center => 1,
                _ => 3,
            }
        };
        tabs.selected = sel;
        tabs.thumb_pos.snap(sel as f32);
    }
    tabs.render(frame);

    stage.p4_trigger_btn.render(frame);

    let mut toast = stage.p4_toast.clone();
    toast.message = if !cfg.wave_effects_enabled {
        "Wave Effects: OFF (Optional)".into()
    } else if cfg.gather_mode {
        "Pass 5 Page Gather + Ripple".into()
    } else {
        "Pass 5 Wave Sweep Active".into()
    };
    toast.render(frame);
}

/// Page 4 动态层：仅在 `cfg.wave_effects_enabled` 开启时发射 Pass 5 GPU 色波/汇聚参数 + 更新底部 1 行状态文字
fn render_page_sweep_dynamic(frame: &mut GlassFrameBuilder, cfg: &GalleryConfig) -> Vec<RectF> {
    let lay = &cfg.layout;
    let p4 = &lay.p4;
    let stage = &cfg.stage;
    let is_light = frame.palette.is_light();
    if cfg.wave_effects_enabled {
        if stage.p4_live_playing {
            if cfg.gather_mode {
                frame.set_sweep(stage.p4_live_gather.to_wave_params_for_surface(is_light));
            } else {
                stage.p4_live_sweep.render(frame);
            }
        } else if cfg.gather_mode {
            let (tx, ty) = p4.toast.center();
            let mut gather = GlassGather::new([tx, ty]);
            gather.set_manual([tx, ty], 0.85, cfg.sweep_progress, cfg.sweep_dusk);
            frame.set_sweep(gather.to_wave_params_for_surface(is_light));
        } else {
            let origin_px = lay.sweep_origin_px(cfg.sweep_origin);
            let mut sweep = GlassSweep::new(cfg.sweep_origin, origin_px, cfg.sweep_palette);
            sweep.dusk = cfg.sweep_dusk;
            sweep.set_static_progress(cfg.sweep_progress);
            sweep.render(frame);
        }
    }

    let surface_tag = if is_light { "Light Surface" } else { "Dark Surface" };
    let status = if !cfg.wave_effects_enabled {
        format!(
            "#21 Wave Effects: OFF (Optional · {surface_tag})  |  Click 'Wave: Off' in header or press [W] to enable Pass 5 waves"
        )
    } else if cfg.gather_mode {
        format!(
            "#21 GlassGather (Pass 5 Mode 5 · {surface_tag}) — Gravitational Page Lean + Outward Ripple ({:.0}%)  |  Click anywhere to ripple",
            cfg.sweep_progress * 100.0
        )
    } else {
        let phase_tag = if stage.p4_live_playing {
            match stage.p4_live_sweep.phase {
                harness_glass_kit::SweepPhase::Gather { lean } => {
                    format!("Gathering {:.0}%", lean * 100.0)
                }
                _ => format!("Progress: {:.0}%", cfg.sweep_progress * 100.0),
            }
        } else {
            format!("Progress: {:.0}%", cfg.sweep_progress * 100.0)
        };
        format!(
            "#21 GlassSweep ({surface_tag}) — Origin: {:?}  |  Palette: {:?}  |  {phase_tag}  |  Click stage for Ring Wave",
            cfg.sweep_origin,
            cfg.sweep_palette,
        )
    };
    let status_x = p4.hero.x + 28.0;
    let status_w = (p4.hero.w - 56.0).max(200.0);
    frame.painter.draw_text_left(
        frame.overlay,
        &status,
        status_x,
        p4.status_y,
        status_w,
        14.0,
        true,
        frame.palette.ink_primary,
    );
    vec![RectF::new(status_x - 6.0, p4.status_y - 8.0, status_w + 12.0, 32.0)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use harness_glass_kit::{
        GlassPalette, InvalidationDomain, InvalidationTracker, RetainedLayerCache,
    };
    use tiny_skia::Pixmap;

    #[test]
    fn retained_cache_matches_full_render_bit_exact_on_all_four_pages() {
        let mut painter = KitPainter::new();
        let mut u_cached = Pixmap::new(1440, 900).unwrap();
        let mut o_cached = Pixmap::new(1440, 900).unwrap();
        let mut u_fresh = Pixmap::new(1440, 900).unwrap();
        let mut o_fresh = Pixmap::new(1440, 900).unwrap();
        let mut panels_cached = Vec::with_capacity(64);
        let mut panels_fresh = Vec::with_capacity(64);
        let mut retained = RetainedLayerCache::new(true);
        let mut tracker = InvalidationTracker::new(1440, 900, 1.0);

        for page in [
            GalleryPage::Controls,
            GalleryPage::Overlays,
            GalleryPage::Surfaces,
            GalleryPage::Sweep,
        ] {
            tracker.bump(InvalidationDomain::Content);
            let palette = if matches!(page, GalleryPage::Overlays | GalleryPage::Sweep) {
                tracker.bump(InvalidationDomain::Style);
                GlassPalette::dark()
            } else {
                tracker.bump(InvalidationDomain::Style);
                GlassPalette::light()
            };
            let mut cfg = GalleryConfig::default();
            cfg.set_page(page);
            cfg.relayout(1440.0, 900.0);

            // 连续渲染 3 帧不同动画相位 + 瞬态光标/Tooltip 移动，验证三层分离与脏矩形无残影
            for (step, t) in [0.45f32, 1.15f32, 2.30f32].into_iter().enumerate() {
                cfg.anim_t = t;
                cfg.sweep_progress = (0.20 + step as f32 * 0.25) % 1.0;
                if step > 0 {
                    tracker.bump(InvalidationDomain::Dynamic);
                    tracker.bump(InvalidationDomain::Transient);
                }
                let tr = TransientOverlayState {
                    cursor_visible: true,
                    cursor_pos: (280.0 + step as f32 * 240.0, 260.0 + step as f32 * 140.0),
                    tooltip: Some(format!("Layer3 Step {step}")),
                    drag_preview: None,
                    transition_alpha: if step == 1 { 0.85 } else { 0.0 },
                };

                let mut sweep_c = None;
                let res = retained.render_three_layers(
                    &mut painter,
                    tracker.static_stamp(),
                    tracker.dynamic_version(),
                    tracker.transient_version(),
                    &mut u_cached,
                    &mut o_cached,
                    &mut panels_cached,
                    &mut sweep_c,
                    |painter, u, o, p| {
                        let mut static_sweep = None;
                        let mut sf = GlassFrameBuilder {
                            palette,
                            painter,
                            underlay: u,
                        inner: None,
                            overlay: o,
                            panels: p,
                            sweep: &mut static_sweep,
                            pointer_pos: tr.cursor_pos,
                        };
                        render_gallery_page_static(&mut sf, &cfg);
                    },
                    |painter, u, o, p, sw| {
                        let mut df = GlassFrameBuilder {
                            palette,
                            painter,
                            underlay: u,
                        inner: None,
                            overlay: o,
                            panels: p,
                            sweep: sw,
                            pointer_pos: tr.cursor_pos,
                        };
                        render_gallery_page_dynamic(&mut df, &cfg)
                    },
                    |painter, u, o, p| {
                        let mut ts = None;
                        let mut tf = GlassFrameBuilder {
                            palette,
                            painter,
                            underlay: u,
                        inner: None,
                            overlay: o,
                            panels: p,
                            sweep: &mut ts,
                            pointer_pos: tr.cursor_pos,
                        };
                        render_gallery_page_transient(&mut tf, &tr)
                    },
                );
                assert_eq!(res.static_hit, step > 0, "page={page:?} step={step}");

                // 对照组：从零全屏重建同一帧三层
                u_fresh.data_mut().fill(0);
                o_fresh.data_mut().fill(0);
                panels_fresh.clear();
                let mut sweep_f = None;
                {
                    let mut f = GlassFrameBuilder {
                        palette,
                        painter: &mut painter,
                        underlay: &mut u_fresh,
                        inner: None,
                        overlay: &mut o_fresh,
                        panels: &mut panels_fresh,
                        sweep: &mut sweep_f,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_all_three(&mut f, &cfg, &tr);
                }

                assert_eq!(
                    u_cached.data(),
                    u_fresh.data(),
                    "Underlay mismatch on page={page:?} step={step}"
                );
                assert_eq!(
                    o_cached.data(),
                    o_fresh.data(),
                    "Overlay mismatch on page={page:?} step={step}"
                );
                assert_eq!(
                    panels_cached.len(),
                    panels_fresh.len(),
                    "Panel count mismatch on page={page:?} step={step}"
                );
            }
        }
    }

    #[test]
    fn responsive_retained_cache_matches_full_render_bit_exact_at_1080p_and_narrow_scrolled() {
        let mut painter = KitPainter::new();
        let cases = [
            (1920u32, 1080u32, 0.0f32),
            (860u32, 900u32, 220.0f32),
        ];

        for &(w, h, scroll_y) in &cases {
            let mut u_cached = Pixmap::new(w, h).unwrap();
            let mut o_cached = Pixmap::new(w, h).unwrap();
            let mut u_fresh = Pixmap::new(w, h).unwrap();
            let mut o_fresh = Pixmap::new(w, h).unwrap();
            let mut panels_cached = Vec::with_capacity(64);
            let mut panels_fresh = Vec::with_capacity(64);
            let mut retained = RetainedLayerCache::new(true);
            let mut tracker = InvalidationTracker::new(w, h, 1.0);

            for page in [
                GalleryPage::Controls,
                GalleryPage::Overlays,
                GalleryPage::Surfaces,
                GalleryPage::Sweep,
            ] {
                tracker.bump(InvalidationDomain::Content);
                let palette = if matches!(page, GalleryPage::Overlays | GalleryPage::Sweep) {
                    GlassPalette::dark()
                } else {
                    GlassPalette::light()
                };
                tracker.bump(InvalidationDomain::Style);

                let mut cfg = GalleryConfig::default();
                cfg.set_page(page);
                cfg.relayout(w as f32, h as f32);
                if scroll_y > 0.0 {
                    let _ = cfg.scroll_to(scroll_y);
                }

                for (step, t) in [0.40f32, 1.35f32].into_iter().enumerate() {
                    cfg.anim_t = t;
                    cfg.sweep_progress = (0.25 + step as f32 * 0.35) % 1.0;
                    if step > 0 {
                        tracker.bump(InvalidationDomain::Dynamic);
                        tracker.bump(InvalidationDomain::Transient);
                    }
                    let tr = TransientOverlayState {
                        cursor_visible: true,
                        cursor_pos: (w as f32 * 0.42 + step as f32 * 80.0, h as f32 * 0.55),
                        tooltip: Some(format!("{w}x{h} s={:.0} step={step}", cfg.scroll_y)),
                        drag_preview: None,
                        transition_alpha: if step == 1 { 0.65 } else { 0.0 },
                    };

                    let mut sweep_c = None;
                    let res = retained.render_three_layers(
                        &mut painter,
                        tracker.static_stamp(),
                        tracker.dynamic_version(),
                        tracker.transient_version(),
                        &mut u_cached,
                        &mut o_cached,
                        &mut panels_cached,
                        &mut sweep_c,
                        |painter, u, o, p| {
                            let mut ss = None;
                            let mut sf = GlassFrameBuilder {
                                palette,
                                painter,
                                underlay: u,
                        inner: None,
                                overlay: o,
                                panels: p,
                                sweep: &mut ss,
                                pointer_pos: tr.cursor_pos,
                            };
                            render_gallery_page_static(&mut sf, &cfg);
                        },
                        |painter, u, o, p, sw| {
                            let mut df = GlassFrameBuilder {
                                palette,
                                painter,
                                underlay: u,
                        inner: None,
                                overlay: o,
                                panels: p,
                                sweep: sw,
                                pointer_pos: tr.cursor_pos,
                            };
                            render_gallery_page_dynamic(&mut df, &cfg)
                        },
                        |painter, u, o, p| {
                            let mut ts = None;
                            let mut tf = GlassFrameBuilder {
                                palette,
                                painter,
                                underlay: u,
                        inner: None,
                                overlay: o,
                                panels: p,
                                sweep: &mut ts,
                                pointer_pos: tr.cursor_pos,
                            };
                            render_gallery_page_transient(&mut tf, &tr)
                        },
                    );
                    assert_eq!(res.static_hit, step > 0, "{w}x{h} page={page:?} step={step}");

                    u_fresh.data_mut().fill(0);
                    o_fresh.data_mut().fill(0);
                    panels_fresh.clear();
                    let mut sweep_f = None;
                    {
                        let mut f = GlassFrameBuilder {
                            palette,
                            painter: &mut painter,
                            underlay: &mut u_fresh,
                        inner: None,
                            overlay: &mut o_fresh,
                            panels: &mut panels_fresh,
                            sweep: &mut sweep_f,
                            pointer_pos: tr.cursor_pos,
                        };
                        render_gallery_page_all_three(&mut f, &cfg, &tr);
                    }

                    assert_eq!(
                        u_cached.data(),
                        u_fresh.data(),
                        "Responsive underlay mismatch at {w}x{h} scroll={} page={page:?} step={step}",
                        cfg.scroll_y
                    );
                    assert_eq!(
                        o_cached.data(),
                        o_fresh.data(),
                        "Responsive overlay mismatch at {w}x{h} scroll={} page={page:?} step={step}",
                        cfg.scroll_y
                    );
                    assert_eq!(
                        panels_cached.len(),
                        panels_fresh.len(),
                        "Responsive panel count mismatch at {w}x{h} page={page:?} step={step}"
                    );
                }
            }
        }
    }

    #[test]
    fn wave_effects_default_off_emits_no_sweep_pass5() {
        let mut painter = KitPainter::new();
        let palette = GlassPalette::dark();
        let mut cfg = GalleryConfig::default();
        assert!(!cfg.wave_effects_enabled, "GalleryConfig must default wave_effects_enabled = false");
        cfg.set_page(GalleryPage::Sweep);

        let mut u = Pixmap::new(1440, 900).unwrap();
        let mut o = Pixmap::new(1440, 900).unwrap();
        let mut panels = Vec::with_capacity(32);
        let mut sweep = None;
        let mut frame = GlassFrameBuilder {
            palette,
            painter: &mut painter,
            underlay: &mut u,
            inner: None,
            overlay: &mut o,
            panels: &mut panels,
            sweep: &mut sweep,
            pointer_pos: (500.0, 240.0),
        };
        render_gallery_page_static(&mut frame, &cfg);
        let _ = render_gallery_page_dynamic(&mut frame, &cfg);
        assert!(
            sweep.is_none(),
            "Page 4 must emit zero Pass 5 SweepWaveParams while wave_effects_enabled == false"
        );
    }

    #[test]
    fn sweep_continuous_animation_separates_layers_and_never_retains_stale_frames() {
        let mut painter = KitPainter::new();
        let palette = GlassPalette::dark();
        let mut cfg = GalleryConfig {
            sweep_origin: SweepOrigin::Center,
            sweep_palette: SweepPalettePreset::GlacierCyan,
            sweep_progress: 0.08,
            wave_effects_enabled: true,
            ..Default::default()
        };
        cfg.set_page(GalleryPage::Sweep);
        let mut retained = RetainedLayerCache::new(true);
        let mut tracker = InvalidationTracker::new(1440, 900, 1.0);

        let mut u_c = Pixmap::new(1440, 900).unwrap();
        let mut o_c = Pixmap::new(1440, 900).unwrap();
        let mut p_c = Vec::with_capacity(32);
        let mut sw_c = None;

        let mut u_f = Pixmap::new(1440, 900).unwrap();
        let mut o_f = Pixmap::new(1440, 900).unwrap();
        let mut p_f = Vec::with_capacity(32);

        let mut static_builds = 0u32;
        let mut dynamic_builds = 0u32;
        let mut transient_builds = 0u32;
        let mut prev_overlay_bytes: Option<Vec<u8>> = None;

        // 连续推进 8 个 Sweep 位置，验证静态层仅构建 1 次、动态层实时更新绝不保留旧帧
        for (i, progress) in [0.08f32, 0.20, 0.34, 0.48, 0.62, 0.76, 0.88, 0.96]
            .into_iter()
            .enumerate()
        {
            cfg.sweep_progress = progress;
            if i > 0 {
                tracker.bump(InvalidationDomain::Dynamic);
                tracker.bump(InvalidationDomain::Transient);
            }
            let tr = TransientOverlayState {
                cursor_visible: true,
                cursor_pos: (180.0 + i as f32 * 140.0, 220.0 + i as f32 * 65.0),
                tooltip: Some(format!("Sweep {:.0}%", progress * 100.0)),
                drag_preview: Some((
                    RectF::new(160.0 + i as f32 * 110.0, 480.0, 170.0, 34.0),
                    "Dragging Preset".into(),
                )),
                transition_alpha: 0.0,
            };

            let res = retained.render_three_layers(
                &mut painter,
                tracker.static_stamp(),
                tracker.dynamic_version(),
                tracker.transient_version(),
                &mut u_c,
                &mut o_c,
                &mut p_c,
                &mut sw_c,
                |painter, u, o, p| {
                    static_builds += 1;
                    let mut ss = None;
                    let mut sf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ss,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_static(&mut sf, &cfg);
                },
                |painter, u, o, p, sw| {
                    dynamic_builds += 1;
                    let mut df = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: sw,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_dynamic(&mut df, &cfg)
                },
                |painter, u, o, p| {
                    transient_builds += 1;
                    let mut ts = None;
                    let mut tf = GlassFrameBuilder {
                        palette,
                        painter,
                        underlay: u,
                        inner: None,
                        overlay: o,
                        panels: p,
                        sweep: &mut ts,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_transient(&mut tf, &tr)
                },
            );

            assert_eq!(static_builds, 1, "Static layer must never rebuild during Sweep motion");
            assert_eq!(res.static_hit, i > 0);
            assert!(!res.dynamic_hit);

            // 验证 Pass 5 Sweep 参数实时推进，未滞留旧帧
            let cur_sw = sw_c.expect("Sweep page must emit Pass 5 wave params");
            assert!(cur_sw.active);
            assert!(
                (cur_sw.progress - progress).abs() < 1e-4,
                "Sweep progress stale: expected {progress}, got {}",
                cur_sw.progress
            );

            // 验证每帧与从零全屏重建 100% bit-exact
            u_f.data_mut().fill(0);
            o_f.data_mut().fill(0);
            p_f.clear();
            let mut sw_f = None;
            {
                let mut f = GlassFrameBuilder {
                    palette,
                    painter: &mut painter,
                    underlay: &mut u_f,
                    inner: None,
                    overlay: &mut o_f,
                    panels: &mut p_f,
                    sweep: &mut sw_f,
                    pointer_pos: tr.cursor_pos,
                };
                render_gallery_page_all_three(&mut f, &cfg, &tr);
            }
            assert_eq!(u_c.data(), u_f.data(), "Sweep step {i} underlay stale");
            assert_eq!(o_c.data(), o_f.data(), "Sweep step {i} overlay stale");

            // 验证连续帧确实发生变化（绝无旧帧冻结）
            if let Some(prev) = &prev_overlay_bytes {
                assert_ne!(o_c.data(), prev.as_slice(), "Sweep step {i} retained previous frame!");
            }
            prev_overlay_bytes = Some(o_c.data().to_vec());
        }

        // 附加步骤：仅移动 Transient 光标（Sweep 暂停）-> Static 与 Dynamic 必须同时命中！
        tracker.bump(InvalidationDomain::Transient);
        let tr_only = TransientOverlayState {
            cursor_visible: true,
            cursor_pos: (1180.0, 260.0),
            tooltip: Some("Transient Only".into()),
            drag_preview: None,
            transition_alpha: 0.7,
        };
        let res_tr = retained.render_three_layers(
            &mut painter,
            tracker.static_stamp(),
            tracker.dynamic_version(),
            tracker.transient_version(),
            &mut u_c,
            &mut o_c,
            &mut p_c,
            &mut sw_c,
            |_, _, _, _| {
                static_builds += 1;
            },
            |_, _, _, _, _| {
                dynamic_builds += 1;
                Vec::new()
            },
            |painter, u, o, p| {
                transient_builds += 1;
                let mut ts = None;
                let mut tf = GlassFrameBuilder {
                    palette,
                    painter,
                    underlay: u,
                        inner: None,
                    overlay: o,
                    panels: p,
                    sweep: &mut ts,
                    pointer_pos: tr_only.cursor_pos,
                };
                render_gallery_page_transient(&mut tf, &tr_only)
            },
        );
        assert!(res_tr.static_hit && res_tr.dynamic_hit && !res_tr.transient_hit);
        assert_eq!(static_builds, 1);
        assert_eq!(dynamic_builds, 8);
        assert_eq!(transient_builds, 9);
        assert!(res_tr.damage_area_pct < 8.0);

        u_f.data_mut().fill(0);
        o_f.data_mut().fill(0);
        p_f.clear();
        let mut sw_f = None;
        {
            let mut f = GlassFrameBuilder {
                palette,
                painter: &mut painter,
                underlay: &mut u_f,
                    inner: None,
                overlay: &mut o_f,
                panels: &mut p_f,
                sweep: &mut sw_f,
                pointer_pos: tr_only.cursor_pos,
            };
            render_gallery_page_all_three(&mut f, &cfg, &tr_only);
        }
        assert_eq!(u_c.data(), u_f.data(), "Transient-only underlay mismatch");
        assert_eq!(o_c.data(), o_f.data(), "Transient-only overlay mismatch");
        assert!((sw_c.unwrap().progress - 0.96).abs() < 1e-4);
    }

    #[test]
    fn hidpi_2x_retained_cache_matches_full_render_bit_exact() {
        // 真实 2372x1624 @ 2x HiDPI 物理像素缓冲 + 1186x812 逻辑布局：
        // 验证三层缓存缩放脏矩形 + KitPainter::push_scale(2.0) 跨帧增量重绘与全量重绘 100% 位等价！
        let (lw, lh) = (1186u32, 812u32);
        let scale = 2u32;
        let (pw, ph) = (lw * scale, lh * scale);

        let mut painter = KitPainter::new();
        let mut u_cached = Pixmap::new(pw, ph).unwrap();
        let mut o_cached = Pixmap::new(pw, ph).unwrap();
        let mut u_fresh = Pixmap::new(pw, ph).unwrap();
        let mut o_fresh = Pixmap::new(pw, ph).unwrap();
        let mut p_cached = Vec::with_capacity(64);
        let mut p_fresh = Vec::with_capacity(64);
        let mut retained = RetainedLayerCache::new(true);
        let mut tracker = InvalidationTracker::new(lw, lh, scale as f32);
        let palette = GlassPalette::light();

        let mut cfg = GalleryConfig::default();
        cfg.set_page(GalleryPage::Controls);
        cfg.relayout(lw as f32, lh as f32);

        for (step, t) in [0.35f32, 1.25f32].into_iter().enumerate() {
            cfg.anim_t = t;
            tracker.bump(InvalidationDomain::Dynamic);
            tracker.bump(InvalidationDomain::Transient);
            let tr = TransientOverlayState {
                cursor_visible: true,
                cursor_pos: (280.0 + step as f32 * 140.0, 210.0),
                tooltip: Some("HiDPI 2x Tooltip".into()),
                drag_preview: None,
                transition_alpha: 1.0,
            };

            let mut sw_c = None;
            let res = {
                let _scale_guard = painter.push_scale(scale as f32);
                retained.render_three_layers(
                    &mut painter,
                    tracker.static_stamp(),
                    tracker.dynamic_version(),
                    tracker.transient_version(),
                    &mut u_cached,
                    &mut o_cached,
                    &mut p_cached,
                    &mut sw_c,
                    |painter, u, o, p| {
                        let mut dummy = None;
                        let mut f = GlassFrameBuilder {
                            palette,
                            painter,
                            underlay: u,
                        inner: None,
                            overlay: o,
                            panels: p,
                            sweep: &mut dummy,
                            pointer_pos: tr.cursor_pos,
                        };
                        render_gallery_page_static(&mut f, &cfg);
                    },
                    |painter, u, o, p, sw| {
                        let mut f = GlassFrameBuilder {
                            palette,
                            painter,
                            underlay: u,
                        inner: None,
                            overlay: o,
                            panels: p,
                            sweep: sw,
                            pointer_pos: tr.cursor_pos,
                        };
                        render_gallery_page_dynamic(&mut f, &cfg)
                    },
                    |painter, u, o, p| {
                        let mut dummy = None;
                        let mut f = GlassFrameBuilder {
                            palette,
                            painter,
                            underlay: u,
                        inner: None,
                            overlay: o,
                            panels: p,
                            sweep: &mut dummy,
                            pointer_pos: tr.cursor_pos,
                        };
                        render_gallery_page_transient(&mut f, &tr)
                    },
                )
            };
            if step == 1 {
                assert!(
                    res.static_hit,
                    "second HiDPI 2x dynamic frame must hit static layer cache"
                );
                assert!(
                    res.damage_area_pct < 60.0,
                    "HiDPI 2x dynamic damage should stay localized, got {:.1}%",
                    res.damage_area_pct
                );
            }

            u_fresh.data_mut().fill(0);
            o_fresh.data_mut().fill(0);
            p_fresh.clear();
            let mut sw_f = None;
            {
                let _scale_guard = painter.push_scale(scale as f32);
                let mut f = GlassFrameBuilder {
                    palette,
                    painter: &mut painter,
                    underlay: &mut u_fresh,
                        inner: None,
                    overlay: &mut o_fresh,
                    panels: &mut p_fresh,
                    sweep: &mut sw_f,
                    pointer_pos: tr.cursor_pos,
                };
                render_gallery_page_all_three(&mut f, &cfg, &tr);
            }

            assert_eq!(
                u_cached.data(),
                u_fresh.data(),
                "HiDPI 2x underlay mismatch at step {step}"
            );
            assert_eq!(
                o_cached.data(),
                o_fresh.data(),
                "HiDPI 2x overlay mismatch at step {step}"
            );
            assert_eq!(p_cached.len(), p_fresh.len());
            // 确认文字清晰绘制在 2x 物理右半区（x > 1186），绝非只画在左上角 1/4 区域！
            let right_half_ink = o_fresh
                .data()
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(idx, px)| (idx % pw as usize) > lw as usize && px[3] > 200)
                .count();
            assert!(
                right_half_ink > 5_000,
                "HiDPI 2x overlay must populate full 2372px width (found {right_half_ink} opaque pixels past x=1186)"
            );
        }
    }

    #[test]
    fn retained_cache_three_pixmap_inner_layer_bit_exact_1x_and_2x() {
        let palette = GlassPalette::light();
        let mut painter = KitPainter::new();

        for (page, scale, lw, lh, scroll_y) in [
            (GalleryPage::Controls, 1u32, 1280u32, 820u32, 0.0f32),
            (GalleryPage::Surfaces, 2u32, 960u32, 680u32, 140.0f32),
        ] {
            let pw = lw * scale;
            let ph = lh * scale;
            let mut cfg = GalleryConfig::default();
            cfg.set_page(page);
            cfg.anim_t = 0.35;
            cfg.relayout(lw as f32, lh as f32);
            let _ = cfg.scroll_to(scroll_y);
            cfg.stage
                .sync_initial_state(palette, cfg.anim_t, cfg.sweep_origin, cfg.gather_mode);

            let mut cache = RetainedLayerCache::new(true);
            let mut tracker = InvalidationTracker::new(lw, lh, scale as f32);
            let mut u_c = Pixmap::new(pw, ph).unwrap();
            let mut i_c = Pixmap::new(pw, ph).unwrap();
            let mut o_c = Pixmap::new(pw, ph).unwrap();
            let mut p_c = Vec::new();

            let mut u_f = Pixmap::new(pw, ph).unwrap();
            let mut i_f = Pixmap::new(pw, ph).unwrap();
            let mut o_f = Pixmap::new(pw, ph).unwrap();
            let mut p_f = Vec::new();

            for step in 0..2 {
                cfg.anim_t = 0.25 + step as f32 * 0.25;
                cfg.stage.sync_initial_state(
                    palette,
                    cfg.anim_t,
                    cfg.sweep_origin,
                    cfg.gather_mode,
                );
                if step == 1 {
                    tracker.bump(InvalidationDomain::Dynamic);
                }
                let tr = TransientOverlayState {
                    cursor_visible: true,
                    cursor_pos: (260.0 + step as f32 * 40.0, 210.0),
                    tooltip: None,
                    drag_preview: None,
                    transition_alpha: 0.0,
                };
                let mut sw_c = None;
                let res = {
                    let _sg = painter.push_scale(scale as f32);
                    cache.render_three_layers_with_inner(
                        &mut painter,
                        tracker.static_stamp(),
                        tracker.dynamic_version(),
                        tracker.transient_version(),
                        &mut u_c,
                        &mut i_c,
                        &mut o_c,
                        &mut p_c,
                        &mut sw_c,
                        |painter, u, inn, o, p| {
                            let mut ss = None;
                            let mut sf = GlassFrameBuilder {
                                palette,
                                painter,
                                underlay: u,
                                inner: Some(inn),
                                overlay: o,
                                panels: p,
                                sweep: &mut ss,
                                pointer_pos: tr.cursor_pos,
                            };
                            render_gallery_page_static(&mut sf, &cfg);
                        },
                        |painter, u, inn, o, p, sw| {
                            let mut df = GlassFrameBuilder {
                                palette,
                                painter,
                                underlay: u,
                                inner: Some(inn),
                                overlay: o,
                                panels: p,
                                sweep: sw,
                                pointer_pos: tr.cursor_pos,
                            };
                            render_gallery_page_dynamic(&mut df, &cfg)
                        },
                        |painter, u, inn, o, p| {
                            let mut ts = None;
                            let mut tf = GlassFrameBuilder {
                                palette,
                                painter,
                                underlay: u,
                                inner: Some(inn),
                                overlay: o,
                                panels: p,
                                sweep: &mut ts,
                                pointer_pos: tr.cursor_pos,
                            };
                            render_gallery_page_transient(&mut tf, &tr)
                        },
                    )
                };
                if step == 1 {
                    assert!(
                        res.static_hit,
                        "step 1 must hit static 3-pixmap cache on {page:?} scale={scale}"
                    );
                }

                u_f.data_mut().fill(0);
                i_f.data_mut().fill(0);
                o_f.data_mut().fill(0);
                p_f.clear();
                let mut sw_f = None;
                {
                    let _sg = painter.push_scale(scale as f32);
                    let mut f = GlassFrameBuilder {
                        palette,
                        painter: &mut painter,
                        underlay: &mut u_f,
                        inner: Some(&mut i_f),
                        overlay: &mut o_f,
                        panels: &mut p_f,
                        sweep: &mut sw_f,
                        pointer_pos: tr.cursor_pos,
                    };
                    render_gallery_page_all_three(&mut f, &cfg, &tr);
                }

                assert_eq!(u_c.data(), u_f.data(), "underlay mismatch on {page:?} scale={scale}");
                assert_eq!(i_c.data(), i_f.data(), "inner mismatch on {page:?} scale={scale}");
                assert_eq!(o_c.data(), o_f.data(), "overlay mismatch on {page:?} scale={scale}");
                assert_eq!(p_c.len(), p_f.len());
                // 验证夹层位图非空且存在带 inner_depth > 0 的面板
                let inner_non_zero = i_c
                    .data()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|px| px[3] > 20)
                    .count();
                assert!(
                    inner_non_zero > 500,
                    "{page:?} scale={scale} must paint embedded icons into inner pixmap (found {inner_non_zero})"
                );
                assert!(
                    p_c.iter().any(|p| p.style.inner_depth > 0.3),
                    "{page:?} scale={scale} must emit glass panels with inner_depth > 0.3"
                );
            }
        }
    }
}

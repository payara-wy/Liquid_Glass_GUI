//! 响应式流式布局引擎（Single Source of Truth）：
//!
//! 统一驱动 4 个演示页面、全部 21 个液态玻璃组件的自适应网格重排、组件内部比例伸缩、
//! 吸顶导航页眉与垂直滚动计算；[`crate::pages`] 渲染、[`crate::interactive::GalleryStage`]
//! 命中交互与 `RetainedLayerCache` 局部脏区均读取同一份 [`GalleryLayout`]，杜绝坐标漂移与重叠。

use harness_glass_kit::{RectF, SweepOrigin};

use crate::pages::GalleryPage;

#[derive(Debug, Clone)]
pub struct Page1Layout {
    pub c1: RectF,
    pub c2: RectF,
    pub ca: RectF,
    pub cb: RectF,
    pub cc: RectF,
    pub strip: RectF,
    pub strip_two_rows: bool,

    pub tint_btns: [RectF; 5],
    pub row2_btns: [RectF; 5],
    pub coh_l: RectF,
    pub coh_r: RectF,
    pub pulled: RectF,

    pub act_idle: RectF,
    pub act_melt: RectF,
    pub act_done: RectF,
    pub act_err: RectF,
    pub bg_h: RectF,
    pub bg_v: RectF,

    pub tabs_icons: RectF,
    pub tabs_move: RectF,
    pub tabs_v: RectF,
    pub badges: [RectF; 3],

    pub slide_fill: RectF,
    pub slide_bare: RectF,
    pub slide_pend: RectF,
    pub slide_done: RectF,
    pub checkbox_origins: [(f32, f32); 4],

    pub sl_labeled: RectF,
    pub sl_held: RectF,
    pub sl_range: RectF,
    pub sw_off: RectF,
    pub sw_mid: RectF,
    pub sw_labeled: RectF,

    pub k_btn: RectF,
    pub k_act: RectF,
    pub k_tabs: RectF,
    pub k_slider: RectF,
    pub k_sw: RectF,
    pub k_badge: RectF,
    pub strip_rails: Vec<RectF>,
    pub content_bottom: f32,
}

#[derive(Debug, Clone)]
pub struct Page2Layout {
    pub c1: RectF,
    pub c2: RectF,
    pub c3: RectF,
    pub c4: RectF,
    pub b1: RectF,
    pub b2: RectF,
    pub b3: RectF,

    pub sel_open: RectF,
    pub sel_closed: RectF,
    pub dropdown: RectF,
    pub pop_closed_rect: RectF,
    pub pop_closed_exp: (f32, f32),
    pub pop_open_rect: RectF,
    pub pop_open_exp: (f32, f32),
    pub menu_trigger: RectF,
    pub menu_panel: RectF,

    pub srch_idle: RectF,
    pub srch_active: RectF,
    pub inp_adorn: RectF,
    pub inp_typed: RectF,
    pub inp_err: RectF,
    pub acc_pills_origin: (f32, f32),
    pub acc_pills_w: f32,
    pub acc_tiles_origin: (f32, f32),
    pub acc_tiles_w: f32,
    pub content_bottom: f32,
}

#[derive(Debug, Clone)]
pub struct Page3Layout {
    pub c_cards: RectF,
    pub c_reel: RectF,
    pub c_toast: RectF,
    pub c_dlg: RectF,

    pub card_weather: RectF,
    pub card_activity: RectF,
    pub card_batteries: RectF,

    pub dt_reel: RectF,
    pub time_reel: RectF,

    pub toaster_pile: RectF,
    pub toaster_expanded: RectF,
    pub toast_stacked: bool,

    pub stage1: RectF,
    pub dlg1_modal: RectF,
    pub stage2: RectF,
    pub dlg2_modal: RectF,

    pub c_carousel: RectF,
    pub carousel_h: RectF,
    pub carousel_v: RectF,
    pub content_bottom: f32,
}

#[derive(Debug, Clone)]
pub struct Page4Layout {
    pub hero: RectF,
    pub circles: [(f32, f32, f32); 5],
    pub now_playing: RectF,
    pub schedule: RectF,
    pub reel: RectF,
    pub tabs: RectF,
    pub trigger_btn: RectF,
    pub toast: RectF,
    pub status_y: f32,
    pub content_bottom: f32,
}

#[derive(Debug, Clone)]
pub struct GalleryLayout {
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub stage_x: f32,
    pub stage_w: f32,
    pub header_h: f32,
    pub header_compact: bool,
    pub nav_rects: [(GalleryPage, RectF, &'static str); 4],
    pub theme_toggle_rect: RectF,
    pub wave_toggle_rect: RectF,
    pub scroll_y: f32,
    pub content_height: f32,
    pub max_scroll: f32,
    pub p1: Page1Layout,
    pub p2: Page2Layout,
    pub p3: Page3Layout,
    pub p4: Page4Layout,
}

impl Default for GalleryLayout {
    fn default() -> Self {
        Self::compute(1440.0, 900.0, GalleryPage::Controls, 0.0)
    }
}

impl GalleryLayout {
    /// 依据当前逻辑视口尺寸、活动页面与滚动偏移计算全量响应式布局。
    pub fn compute(viewport_w: f32, viewport_h: f32, page: GalleryPage, raw_scroll_y: f32) -> Self {
        let vw = viewport_w.max(640.0);
        let vh = viewport_h.max(480.0);
        let pad = (vw * 0.025).clamp(16.0, 40.0).round();
        let gap = (vw * 0.014).clamp(14.0, 22.0).round();
        let max_stage_w = 2240.0;
        let stage_w = (vw - pad * 2.0).min(max_stage_w).max(600.0);
        let stage_x = ((vw - stage_w) * 0.5).floor();

        let header_compact = vw < 1280.0;
        let header_h = if header_compact { 104.0 } else { 76.0 };
        let (nav_rects, theme_toggle_rect, wave_toggle_rect) =
            Self::compute_header_rects(stage_x, stage_w, header_compact);

        // 先以 scroll = 0 计算文档自然高度，确定 max_scroll 并夹紧 scroll_y
        let p1_doc = Self::compute_page1(stage_x, stage_w, header_h, gap, 0.0);
        let p2_doc = Self::compute_page2(stage_x, stage_w, header_h, gap, 0.0);
        let p3_doc = Self::compute_page3(stage_x, stage_w, header_h, gap, 0.0);
        let p4_doc = Self::compute_page4(stage_x, stage_w, header_h, vh, pad, gap, 0.0);

        let bottom_pad = pad.clamp(16.0, 28.0);
        let content_height = match page {
            GalleryPage::Controls => p1_doc.content_bottom + bottom_pad,
            GalleryPage::Overlays => p2_doc.content_bottom + bottom_pad,
            GalleryPage::Surfaces => p3_doc.content_bottom + bottom_pad,
            GalleryPage::Sweep => p4_doc.content_bottom + bottom_pad,
        };
        let max_scroll = (content_height - vh).max(0.0);
        let scroll_y = raw_scroll_y.clamp(0.0, max_scroll);

        let (p1, p2, p3, p4) = if scroll_y > 0.01 {
            (
                Self::compute_page1(stage_x, stage_w, header_h, gap, scroll_y),
                Self::compute_page2(stage_x, stage_w, header_h, gap, scroll_y),
                Self::compute_page3(stage_x, stage_w, header_h, gap, scroll_y),
                Self::compute_page4(stage_x, stage_w, header_h, vh, pad, gap, scroll_y),
            )
        } else {
            (p1_doc, p2_doc, p3_doc, p4_doc)
        };

        Self {
            viewport_w: vw,
            viewport_h: vh,
            stage_x,
            stage_w,
            header_h,
            header_compact,
            nav_rects,
            theme_toggle_rect,
            wave_toggle_rect,
            scroll_y,
            content_height,
            max_scroll,
            p1,
            p2,
            p3,
            p4,
        }
    }

    /// 计算与当前逻辑视口对齐的 Pass 5 色波起始像素坐标
    pub fn sweep_origin_px(&self, origin: SweepOrigin) -> [f32; 2] {
        match origin {
            SweepOrigin::Top => [self.viewport_w * 0.5, 0.0],
            SweepOrigin::Bottom => [self.viewport_w * 0.5, self.viewport_h],
            SweepOrigin::Left => [0.0, self.viewport_h * 0.5],
            SweepOrigin::Right => [self.viewport_w, self.viewport_h * 0.5],
            SweepOrigin::Center => [self.viewport_w * 0.5, self.viewport_h * 0.5],
        }
    }

    /// 判断卡片是否与当前可见内容区 `[header_h, viewport_h]` 相交（用于滚动裁剪）
    pub fn is_card_visible(&self, r: RectF) -> bool {
        r.y + r.h > self.header_h - 4.0 && r.y < self.viewport_h + 4.0
    }

    fn compute_header_rects(
        stage_x: f32,
        stage_w: f32,
        compact: bool,
    ) -> ([(GalleryPage, RectF, &'static str); 4], RectF, RectF) {
        let items = [
            (GalleryPage::Controls, "1 Controls (10)"),
            (GalleryPage::Overlays, "2 Overlays (7)"),
            (GalleryPage::Surfaces, "3 Surfaces (5)"),
            (GalleryPage::Sweep, "4 Sweep & Gather"),
        ];
        if !compact {
            let widths = [116.0f32, 116.0, 116.0, 126.0];
            let theme_w = 86.0f32;
            let wave_w = 96.0f32;
            let nav_gap = 8.0f32;
            let total_w: f32 = widths.iter().sum::<f32>() + theme_w + wave_w + nav_gap * 5.0;
            let mut x = stage_x + stage_w - total_w;
            let mut out = [(GalleryPage::Controls, RectF::new(0.0, 0.0, 0.0, 0.0), ""); 4];
            for i in 0..4 {
                out[i] = (items[i].0, RectF::new(x, 24.0, widths[i], 34.0), items[i].1);
                x += widths[i] + nav_gap;
            }
            let theme_rect = RectF::new(x, 24.0, theme_w, 34.0);
            x += theme_w + nav_gap;
            let wave_rect = RectF::new(x, 24.0, wave_w, 34.0);
            (out, theme_rect, wave_rect)
        } else {
            let nav_gap = 8.0;
            let pill_w = ((stage_w - nav_gap * 3.0) / 4.0).floor();
            let mut out = [(GalleryPage::Controls, RectF::new(0.0, 0.0, 0.0, 0.0), ""); 4];
            for i in 0..4 {
                let x = stage_x + i as f32 * (pill_w + nav_gap);
                out[i] = (items[i].0, RectF::new(x, 60.0, pill_w, 34.0), items[i].1);
            }
            let theme_w = 84.0f32;
            let wave_w = 92.0f32;
            let wave_x = stage_x + stage_w - wave_w;
            let theme_x = wave_x - nav_gap - theme_w;
            let theme_rect = RectF::new(theme_x, 14.0, theme_w, 30.0);
            let wave_rect = RectF::new(wave_x, 14.0, wave_w, 30.0);
            (out, theme_rect, wave_rect)
        }
    }

    fn compute_page1(stage_x: f32, stage_w: f32, top_y: f32, gap: f32, scroll_y: f32) -> Page1Layout {
        let mut cur_y = top_y - scroll_y;

        // --- Row 1: Card 1 (#1 Button) + Card 2 (#2 Action + #3 Group) ---
        let row1_h = 260.0;
        let (c1, c2) = if stage_w >= 1140.0 {
            let cw = ((stage_w - gap) * 0.5).floor();
            let c1 = RectF::new(stage_x, cur_y, cw, row1_h);
            let c2 = RectF::new(stage_x + cw + gap, cur_y, stage_w - cw - gap, row1_h);
            cur_y += row1_h + gap;
            (c1, c2)
        } else {
            let c1 = RectF::new(stage_x, cur_y, stage_w, row1_h);
            cur_y += row1_h + gap;
            let c2 = RectF::new(stage_x, cur_y, stage_w, row1_h);
            cur_y += row1_h + gap;
            (c1, c2)
        };

        // Card 1 internal layout
        let c1_pad = 20.0;
        let c1_in = (c1.w - c1_pad * 2.0).max(300.0);
        let tint_gap = 10.0;
        let tint_w = ((c1_in - tint_gap * 4.0) / 5.0).floor();
        let mut tint_btns = [RectF::new(0.0, 0.0, 0.0, 0.0); 5];
        for (i, slot) in tint_btns.iter_mut().enumerate() {
            *slot = RectF::new(
                c1.x + c1_pad + i as f32 * (tint_w + tint_gap),
                c1.y + 62.0,
                tint_w,
                40.0,
            );
        }

        let r2_weights = [1.0f32, 1.08, 1.02, 1.15, 1.36];
        let r2_sum: f32 = r2_weights.iter().sum();
        let r2_gap = 10.0;
        let r2_avail = c1_in - r2_gap * 4.0;
        let mut row2_btns = [RectF::new(0.0, 0.0, 0.0, 0.0); 5];
        let mut rx = c1.x + c1_pad;
        for i in 0..5 {
            let bw = if i == 4 {
                (c1.x + c1.w - c1_pad - rx).max(80.0)
            } else {
                (r2_avail * (r2_weights[i] / r2_sum)).floor()
            };
            row2_btns[i] = RectF::new(rx, c1.y + 122.0, bw, 42.0);
            rx += bw + r2_gap;
        }

        let coh_w = (c1_in * 0.178).clamp(96.0, 148.0).floor();
        let coh_l = RectF::new(c1.x + c1_pad + 6.0, c1.y + 188.0, coh_w, 42.0);
        let coh_r = RectF::new(coh_l.x + coh_w + 6.0, c1.y + 188.0, coh_w, 42.0);
        let pulled_w = (c1_in * 0.155).clamp(88.0, 128.0).floor();
        let pulled = RectF::new(coh_r.x + coh_w + 26.0, c1.y + 188.0, pulled_w, 42.0);

        // Card 2 internal layout（预留右侧 44px 给 Error Split Retry 卫星水滴）
        let c2_pad = 20.0;
        let c2_in = (c2.w - c2_pad * 2.0).max(300.0);
        let act_col = (c2_in - 44.0) / 4.0;
        let act_w0 = (act_col * 0.68).clamp(86.0, 120.0).floor();
        let act_w2 = (act_col * 0.78).clamp(100.0, 134.0).floor();
        let act_w3 = (act_col * 0.72).clamp(92.0, 122.0).floor();
        let act_idle = RectF::new(c2.x + c2_pad, c2.y + 62.0, act_w0, 38.0);
        let act_melt = RectF::new(c2.x + c2_pad + act_col, c2.y + 62.0, act_w0, 38.0);
        let act_done = RectF::new(c2.x + c2_pad + act_col * 2.0, c2.y + 62.0, act_w2, 38.0);
        let act_err = RectF::new(c2.x + c2_pad + act_col * 3.0, c2.y + 62.0, act_w3, 38.0);

        let bg_v_w = 118.0;
        let bg_v = RectF::new(c2.x + c2.w - c2_pad - bg_v_w, c2.y + 126.0, bg_v_w, 118.0);
        let bg_h_w = (bg_v.x - 18.0 - (c2.x + c2_pad)).max(260.0);
        let bg_h = RectF::new(c2.x + c2_pad, c2.y + 150.0, bg_h_w, 44.0);

        // --- Row 2: Card A (#4 Tabs + #5 Badge), Card B (#6 Slide + #10 Check), Card C (#8 Slider + #9 Switch) ---
        let row2_h = 262.0;
        let (ca, cb, cc) = if stage_w >= 1260.0 {
            let cw = ((stage_w - gap * 2.0) / 3.0).floor();
            let ca = RectF::new(stage_x, cur_y, cw, row2_h);
            let cb = RectF::new(stage_x + cw + gap, cur_y, cw, row2_h);
            let cc_x = stage_x + (cw + gap) * 2.0;
            let cc = RectF::new(cc_x, cur_y, stage_x + stage_w - cc_x, row2_h);
            cur_y += row2_h + gap;
            (ca, cb, cc)
        } else if stage_w >= 820.0 {
            let cw = ((stage_w - gap) * 0.5).floor();
            let ca = RectF::new(stage_x, cur_y, cw, row2_h);
            let cb = RectF::new(stage_x + cw + gap, cur_y, stage_w - cw - gap, row2_h);
            cur_y += row2_h + gap;
            let cc = RectF::new(stage_x, cur_y, stage_w, row2_h);
            cur_y += row2_h + gap;
            (ca, cb, cc)
        } else {
            let ca = RectF::new(stage_x, cur_y, stage_w, row2_h);
            cur_y += row2_h + gap;
            let cb = RectF::new(stage_x, cur_y, stage_w, row2_h);
            cur_y += row2_h + gap;
            let cc = RectF::new(stage_x, cur_y, stage_w, row2_h);
            cur_y += row2_h + gap;
            (ca, cb, cc)
        };

        // Card A internal layout
        let tv_w = 94.0;
        let tabs_v = RectF::new(ca.x + ca.w - 20.0 - tv_w, ca.y + 62.0, tv_w, 120.0);
        let th_w = (tabs_v.x - 14.0 - (ca.x + 20.0)).max(200.0);
        let tabs_icons = RectF::new(ca.x + 20.0, ca.y + 62.0, th_w, 42.0);
        let tabs_move = RectF::new(ca.x + 20.0, ca.y + 120.0, th_w, 42.0);
        let b_gap = 12.0;
        let b_w = ((ca.w - 40.0 - b_gap * 2.0) / 3.0).floor();
        let badges = [
            RectF::new(ca.x + 20.0, ca.y + 206.0, b_w, 28.0),
            RectF::new(ca.x + 20.0 + b_w + b_gap, ca.y + 206.0, b_w, 28.0),
            RectF::new(
                ca.x + 20.0 + (b_w + b_gap) * 2.0,
                ca.y + 206.0,
                ca.x + ca.w - 20.0 - (ca.x + 20.0 + (b_w + b_gap) * 2.0),
                28.0,
            ),
        ];

        // Card B internal layout
        let cb_in = cb.w - 40.0;
        let slide_fill = RectF::new(cb.x + 20.0, cb.y + 56.0, cb_in, 40.0);
        let slide_bare = RectF::new(cb.x + 20.0, cb.y + 106.0, cb_in, 40.0);
        let half_s = ((cb_in - 16.0) * 0.5).floor();
        let slide_pend = RectF::new(cb.x + 20.0, cb.y + 156.0, half_s, 38.0);
        let slide_done = RectF::new(cb.x + 20.0 + half_s + 16.0, cb.y + 156.0, cb_in - half_s - 16.0, 38.0);
        let checkbox_origins = [
            (cb.x + 22.0, cb.y + 216.0),
            (cb.x + 22.0 + cb_in * 0.19, cb.y + 214.0),
            (cb.x + 22.0 + cb_in * 0.47, cb.y + 212.0),
            (cb.x + 22.0 + cb_in * 0.75, cb.y + 212.0),
        ];

        // Card C internal layout
        let cc_in = cc.w - 48.0;
        let sl_labeled = RectF::new(cc.x + 24.0, cc.y + 78.0, cc_in, 26.0);
        let sl_held = RectF::new(cc.x + 24.0, cc.y + 114.0, cc_in, 34.0);
        let sl_range = RectF::new(cc.x + 24.0, cc.y + 156.0, cc_in, 32.0);
        let sw_off = RectF::new(cc.x + 24.0, cc.y + 202.0, 62.0, 32.0);
        let sw_mid = RectF::new(cc.x + 106.0, cc.y + 202.0, 62.0, 32.0);
        let sw_labeled = RectF::new(cc.x + 190.0, cc.y + 202.0, 62.0, 32.0);

        // --- Row 3: Live Optical Refraction & Kinetic Calibration Bench ---
        let strip_two_rows = stage_w < 1160.0;
        let strip_h = if strip_two_rows { 326.0 } else { 238.0 };
        let strip = RectF::new(stage_x, cur_y, stage_w, strip_h);
        cur_y += strip_h;

        let (k_btn, k_act, k_tabs, k_slider, k_sw, k_badge, strip_rails) = if !strip_two_rows {
            let inner_pad = 36.0;
            let avail = strip.w - inner_pad * 2.0;
            let w_btn = (avail * 0.148).clamp(160.0, 224.0).floor();
            let w_act = (avail * 0.114).clamp(132.0, 178.0).floor();
            let w_tabs = (avail * 0.236).clamp(260.0, 380.0).floor();
            let w_sl = (avail * 0.200).clamp(210.0, 360.0).floor();
            let w_sw = 82.0;
            let w_bdg = (avail * 0.105).clamp(112.0, 210.0).floor();
            let used = w_btn + w_act + w_tabs + w_sl + w_sw + w_bdg;
            let bgap = ((avail - used) / 5.0).clamp(16.0, 56.0).floor();
            let total = used + bgap * 5.0;
            let mut x = strip.x + ((strip.w - total) * 0.5).floor();
            let k_btn = RectF::new(x, strip.y + 98.0, w_btn, 64.0);
            x += w_btn + bgap;
            let k_act = RectF::new(x, strip.y + 106.0, w_act, 48.0);
            x += w_act + bgap;
            let k_tabs = RectF::new(x, strip.y + 104.0, w_tabs, 50.0);
            x += w_tabs + bgap;
            let k_slider = RectF::new(x, strip.y + 112.0, w_sl, 36.0);
            x += w_sl + bgap;
            let k_sw = RectF::new(x, strip.y + 110.0, w_sw, 40.0);
            x += w_sw + bgap;
            let k_badge = RectF::new(x, strip.y + 115.0, w_bdg, 30.0);
            let rails = vec![RectF::new(strip.x + 24.0, strip.y + 112.0, strip.w - 48.0, 34.0)];
            (k_btn, k_act, k_tabs, k_slider, k_sw, k_badge, rails)
        } else {
            let pad_x = 24.0;
            let avail = strip.w - pad_x * 2.0;
            // Band 1: Crystal XL + Deploy + Prism/Dome/Caustic
            let g1 = 18.0;
            let w_btn = (avail * 0.28).clamp(140.0, 200.0).floor();
            let w_act = (avail * 0.22).clamp(116.0, 160.0).floor();
            let w_tabs = (avail - w_btn - w_act - g1 * 2.0).max(200.0);
            let k_btn = RectF::new(strip.x + pad_x, strip.y + 76.0, w_btn, 58.0);
            let k_act = RectF::new(k_btn.x + w_btn + g1, strip.y + 82.0, w_act, 46.0);
            let k_tabs = RectF::new(k_act.x + w_act + g1, strip.y + 80.0, w_tabs, 48.0);

            // Band 2: Slider + Switch + Badge
            let g2 = 20.0;
            let w_sw = 82.0;
            let w_bdg = (avail * 0.25).clamp(112.0, 180.0).floor();
            let w_sl = (avail - w_sw - w_bdg - g2 * 2.0).max(160.0);
            let k_slider = RectF::new(strip.x + pad_x, strip.y + 196.0, w_sl, 36.0);
            let k_sw = RectF::new(k_slider.x + w_sl + g2, strip.y + 194.0, w_sw, 40.0);
            let k_badge = RectF::new(k_sw.x + w_sw + g2, strip.y + 199.0, w_bdg, 30.0);

            let rails = vec![
                RectF::new(strip.x + 20.0, strip.y + 88.0, strip.w - 40.0, 32.0),
                RectF::new(strip.x + 20.0, strip.y + 198.0, strip.w - 40.0, 32.0),
            ];
            (k_btn, k_act, k_tabs, k_slider, k_sw, k_badge, rails)
        };

        Page1Layout {
            c1,
            c2,
            ca,
            cb,
            cc,
            strip,
            strip_two_rows,
            tint_btns,
            row2_btns,
            coh_l,
            coh_r,
            pulled,
            act_idle,
            act_melt,
            act_done,
            act_err,
            bg_h,
            bg_v,
            tabs_icons,
            tabs_move,
            tabs_v,
            badges,
            slide_fill,
            slide_bare,
            slide_pend,
            slide_done,
            checkbox_origins,
            sl_labeled,
            sl_held,
            sl_range,
            sw_off,
            sw_mid,
            sw_labeled,
            k_btn,
            k_act,
            k_tabs,
            k_slider,
            k_sw,
            k_badge,
            strip_rails,
            content_bottom: cur_y + scroll_y,
        }
    }

    fn compute_page2(stage_x: f32, stage_w: f32, top_y: f32, gap: f32, scroll_y: f32) -> Page2Layout {
        let mut cur_y = top_y - scroll_y;
        let top_h = 388.0;

        // Top group: 4 cards (#11 Select, #12 Dropdown, #13 Popover, #14 Menu)
        let (c1, c2, c3, c4) = if stage_w >= 1220.0 {
            // 4 columns (c4 略宽 20px 以留足右翼子菜单空间)
            let base_w = ((stage_w - gap * 3.0 - 20.0) / 4.0).floor();
            let c1 = RectF::new(stage_x, cur_y, base_w, top_h);
            let c2 = RectF::new(c1.x + base_w + gap, cur_y, base_w, top_h);
            let c3 = RectF::new(c2.x + base_w + gap, cur_y, base_w, top_h);
            let c4_x = c3.x + base_w + gap;
            let c4 = RectF::new(c4_x, cur_y, stage_x + stage_w - c4_x, top_h);
            cur_y += top_h + gap;
            (c1, c2, c3, c4)
        } else if stage_w >= 700.0 {
            let cw = ((stage_w - gap) * 0.5).floor();
            let c1 = RectF::new(stage_x, cur_y, cw, top_h);
            let c2 = RectF::new(stage_x + cw + gap, cur_y, stage_w - cw - gap, top_h);
            cur_y += top_h + gap;
            let c3 = RectF::new(stage_x, cur_y, cw, top_h);
            let c4 = RectF::new(stage_x + cw + gap, cur_y, stage_w - cw - gap, top_h);
            cur_y += top_h + gap;
            (c1, c2, c3, c4)
        } else {
            let c1 = RectF::new(stage_x, cur_y, stage_w, top_h);
            cur_y += top_h + gap;
            let c2 = RectF::new(stage_x, cur_y, stage_w, top_h);
            cur_y += top_h + gap;
            let c3 = RectF::new(stage_x, cur_y, stage_w, top_h);
            cur_y += top_h + gap;
            let c4 = RectF::new(stage_x, cur_y, stage_w, top_h);
            cur_y += top_h + gap;
            (c1, c2, c3, c4)
        };

        // Bottom group: 3 cards (#15 Search, #16 Input, #18 Accordion)
        let bot_h = 392.0;
        let (b1, b2, b3) = if stage_w >= 1140.0 {
            let cw = ((stage_w - gap * 2.0) / 3.0).floor();
            let b1 = RectF::new(stage_x, cur_y, cw, bot_h);
            let b2 = RectF::new(b1.x + cw + gap, cur_y, cw, bot_h);
            let b3_x = b2.x + cw + gap;
            let b3 = RectF::new(b3_x, cur_y, stage_x + stage_w - b3_x, bot_h);
            cur_y += bot_h;
            (b1, b2, b3)
        } else if stage_w >= 760.0 {
            let cw = ((stage_w - gap) * 0.5).floor();
            let b1 = RectF::new(stage_x, cur_y, cw, bot_h);
            let b2 = RectF::new(stage_x + cw + gap, cur_y, stage_w - cw - gap, bot_h);
            cur_y += bot_h + gap;
            let b3 = RectF::new(stage_x, cur_y, stage_w, bot_h);
            cur_y += bot_h;
            (b1, b2, b3)
        } else {
            let b1 = RectF::new(stage_x, cur_y, stage_w, bot_h);
            cur_y += bot_h + gap;
            let b2 = RectF::new(stage_x, cur_y, stage_w, bot_h);
            cur_y += bot_h + gap;
            let b3 = RectF::new(stage_x, cur_y, stage_w, bot_h);
            cur_y += bot_h;
            (b1, b2, b3)
        };

        // Internal widgets
        let sw = (c1.w - 48.0).clamp(220.0, 340.0).floor();
        let sx = c1.x + ((c1.w - sw) * 0.5).floor();
        let sel_open = RectF::new(sx, c1.y + 78.0, sw, 38.0);
        let sel_closed = RectF::new(sx, c1.y + 328.0, sw, 38.0);

        let dw = (c2.w - 48.0).clamp(220.0, 340.0).floor();
        let dx = c2.x + ((c2.w - dw) * 0.5).floor();
        let dropdown = RectF::new(dx, c2.y + 184.0, dw, 38.0);

        let pw = (c3.w - 48.0).clamp(220.0, 340.0).floor();
        let pop_closed_rect = RectF::new(c3.x + 24.0, c3.y + 62.0, 148.0, 38.0);
        let pop_closed_exp = (pw, 176.0);
        let pop_open_rect = RectF::new(c3.x + ((c3.w - 148.0) * 0.5).floor(), c3.y + 210.0, 148.0, 38.0);
        let pop_open_exp = (pw, 212.0);

        let menu_panel_w = (c4.w - 156.0).clamp(168.0, 224.0).floor();
        let menu_trigger = RectF::new(c4.x + 14.0, c4.y + 58.0, 96.0, 34.0);
        let menu_panel = RectF::new(c4.x + 14.0, c4.y + 98.0, menu_panel_w, 274.0);

        let srch_w = (b1.w - 40.0).max(240.0);
        let srch_idle = RectF::new(b1.x + 20.0, b1.y + 58.0, srch_w, 40.0);
        let srch_active = RectF::new(b1.x + 20.0, b1.y + 132.0, srch_w, 40.0);

        let inp_w = (b2.w - 48.0).max(240.0);
        let inp_adorn = RectF::new(b2.x + 24.0, b2.y + 78.0, inp_w, 40.0);
        let inp_typed = RectF::new(b2.x + 24.0, b2.y + 158.0, inp_w, 40.0);
        let inp_err = RectF::new(b2.x + 24.0, b2.y + 240.0, inp_w, 40.0);

        let acc_gap = 12.0;
        let acc_col_w = ((b3.w - 36.0 - acc_gap) * 0.5).floor().max(150.0);
        let acc_pills_origin = (b3.x + 18.0, b3.y + 88.0);
        let acc_tiles_origin = (b3.x + 18.0 + acc_col_w + acc_gap, b3.y + 88.0);

        Page2Layout {
            c1,
            c2,
            c3,
            c4,
            b1,
            b2,
            b3,
            sel_open,
            sel_closed,
            dropdown,
            pop_closed_rect,
            pop_closed_exp,
            pop_open_rect,
            pop_open_exp,
            menu_trigger,
            menu_panel,
            srch_idle,
            srch_active,
            inp_adorn,
            inp_typed,
            inp_err,
            acc_pills_origin,
            acc_pills_w: acc_col_w,
            acc_tiles_origin,
            acc_tiles_w: b3.w - 36.0 - acc_gap - acc_col_w,
            content_bottom: cur_y + scroll_y,
        }
    }

    fn compute_page3(stage_x: f32, stage_w: f32, top_y: f32, gap: f32, scroll_y: f32) -> Page3Layout {
        let base_y = top_y - scroll_y;
        let two_cols = stage_w >= 1080.0;
        let left_w = if two_cols {
            ((stage_w - gap) * 0.495).floor()
        } else {
            stage_w
        };
        let right_w = if two_cols {
            stage_w - gap - left_w
        } else {
            stage_w
        };

        let c_cards = RectF::new(stage_x, base_y, left_w, 270.0);
        let reel_stacked = left_w < 580.0;
        let reel_h = if reel_stacked { 490.0 } else { 286.0 };
        let c_reel = RectF::new(stage_x, c_cards.y + c_cards.h + 14.0, left_w, reel_h);

        let toast_stacked = left_w < 600.0;
        let toast_h = if toast_stacked { 324.0 } else { 214.0 };
        let c_toast = RectF::new(stage_x, c_reel.y + c_reel.h + 14.0, left_w, toast_h);

        let dlg_h = if two_cols {
            (c_toast.y + c_toast.h - base_y).max(798.0)
        } else {
            798.0
        };
        let c_dlg = if two_cols {
            RectF::new(stage_x + left_w + gap, base_y, right_w, dlg_h)
        } else {
            RectF::new(stage_x, c_toast.y + c_toast.h + gap, right_w, dlg_h)
        };

        // #7 GlassCards (3 evenly divided cards)
        let cg = 13.0;
        let cw = ((c_cards.w - 36.0 - cg * 2.0) / 3.0).floor();
        let card_weather = RectF::new(c_cards.x + 18.0, c_cards.y + 62.0, cw, 186.0);
        let card_activity = RectF::new(card_weather.x + cw + cg, c_cards.y + 62.0, cw, 186.0);
        let card_batteries = RectF::new(
            card_activity.x + cw + cg,
            c_cards.y + 62.0,
            c_cards.x + c_cards.w - 18.0 - (card_activity.x + cw + cg),
            186.0,
        );

        // #20 GlassDateReel
        let (dt_reel, time_reel) = if !reel_stacked {
            let avail = c_reel.w - 40.0;
            let rg = 18.0;
            let dt_w = ((avail - rg) * 0.645).floor();
            let tm_w = avail - rg - dt_w;
            (
                RectF::new(c_reel.x + 20.0, c_reel.y + 60.0, dt_w, 204.0),
                RectF::new(c_reel.x + 20.0 + dt_w + rg, c_reel.y + 60.0, tm_w, 204.0),
            )
        } else {
            let avail = c_reel.w - 40.0;
            (
                RectF::new(c_reel.x + 20.0, c_reel.y + 60.0, avail, 204.0),
                RectF::new(c_reel.x + 20.0, c_reel.y + 276.0, avail, 196.0),
            )
        };

        // #19 GlassToaster
        let (toaster_pile, toaster_expanded) = if !toast_stacked {
            let avail = c_toast.w - 40.0;
            let tg = 22.0;
            let pile_w = ((avail - tg) * 0.49).floor();
            let exp_w = avail - tg - pile_w;
            (
                RectF::new(c_toast.x + 20.0, c_toast.y + 78.0, pile_w, 52.0),
                RectF::new(c_toast.x + 20.0 + pile_w + tg, c_toast.y + 56.0, exp_w, 44.0),
            )
        } else {
            let avail = c_toast.w - 40.0;
            (
                RectF::new(c_toast.x + 20.0, c_toast.y + 72.0, avail, 52.0),
                RectF::new(c_toast.x + 20.0, c_toast.y + 168.0, avail, 44.0),
            )
        };

        // #17 GlassDialog stages
        let stage_h = ((c_dlg.h - 106.0) * 0.5).floor().max(336.0);
        let stage1 = RectF::new(c_dlg.x + 22.0, c_dlg.y + 62.0, c_dlg.w - 44.0, stage_h);
        let m1_w = (stage1.w - 48.0).clamp(320.0, 480.0).floor();
        let dlg1_modal = RectF::new(
            stage1.x + ((stage1.w - m1_w) * 0.5).floor(),
            stage1.y + ((stage1.h - 298.0) * 0.5).floor(),
            m1_w,
            298.0,
        );

        let stage2 = RectF::new(
            c_dlg.x + 22.0,
            stage1.y + stage1.h + 22.0,
            c_dlg.w - 44.0,
            stage_h,
        );
        let m2_w = (stage2.w - 48.0).clamp(320.0, 440.0).floor();
        let dlg2_modal = RectF::new(
            stage2.x + ((stage2.w - m2_w) * 0.5).floor(),
            stage2.y + ((stage2.h - 294.0) * 0.5).floor(),
            m2_w,
            294.0,
        );

        let prev_bottom = (c_toast.y + c_toast.h).max(c_dlg.y + c_dlg.h);
        let carousel_stacked = stage_w < 960.0;
        let c_carousel_h = if carousel_stacked { 516.0 } else { 290.0 };
        let c_carousel = RectF::new(stage_x, prev_bottom + gap, stage_w, c_carousel_h);

        let (carousel_h, carousel_v) = if !carousel_stacked {
            let avail = c_carousel.w - 40.0;
            let cg_gap = 18.0;
            let hw = ((avail - cg_gap) * 0.64).floor();
            let vw_c = avail - cg_gap - hw;
            (
                RectF::new(c_carousel.x + 20.0, c_carousel.y + 56.0, hw, 214.0),
                RectF::new(
                    c_carousel.x + 20.0 + hw + cg_gap,
                    c_carousel.y + 56.0,
                    vw_c,
                    214.0,
                ),
            )
        } else {
            let avail = c_carousel.w - 40.0;
            (
                RectF::new(c_carousel.x + 20.0, c_carousel.y + 56.0, avail, 214.0),
                RectF::new(c_carousel.x + 20.0, c_carousel.y + 286.0, avail, 210.0),
            )
        };

        let bottom = c_carousel.y + c_carousel.h;
        Page3Layout {
            c_cards,
            c_reel,
            c_toast,
            c_dlg,
            card_weather,
            card_activity,
            card_batteries,
            dt_reel,
            time_reel,
            toaster_pile,
            toaster_expanded,
            toast_stacked,
            stage1,
            dlg1_modal,
            stage2,
            dlg2_modal,
            c_carousel,
            carousel_h,
            carousel_v,
            content_bottom: bottom + scroll_y,
        }
    }

    fn compute_page4(
        stage_x: f32,
        stage_w: f32,
        top_y: f32,
        vh: f32,
        pad: f32,
        gap: f32,
        scroll_y: f32,
    ) -> Page4Layout {
        let hero_x = stage_x + 12.0;
        let hero_w = (stage_w - 24.0).max(560.0);
        let min_hero_h = if hero_w >= 1120.0 {
            700.0
        } else if hero_w >= 720.0 {
            820.0
        } else {
            1060.0
        };
        let hero_y = top_y + 12.0 - scroll_y;
        let hero_h = (vh - top_y - pad - 24.0).max(min_hero_h).floor();
        let hero = RectF::new(hero_x, hero_y, hero_w, hero_h);

        let r_scale = (hero.w.min(hero.h) / 756.0).clamp(0.75, 1.35);
        let circles = [
            (hero.x + hero.w * 0.16, hero.y + hero.h * 0.25, 92.0 * r_scale),
            (hero.x + hero.w * 0.50, hero.y + hero.h * 0.44, 124.0 * r_scale),
            (hero.x + hero.w * 0.84, hero.y + hero.h * 0.30, 96.0 * r_scale),
            (hero.x + hero.w * 0.31, hero.y + hero.h * 0.77, 88.0 * r_scale),
            (hero.x + hero.w * 0.76, hero.y + hero.h * 0.78, 92.0 * r_scale),
        ];

        let inner_pad = (hero.w * 0.036).clamp(20.0, 56.0).floor();
        let inner_w = hero.w - inner_pad * 2.0;
        let row_y = hero.y + 50.0;

        let (now_playing, reel, schedule) = if hero.w >= 1120.0 {
            let g = (gap * 2.0).clamp(24.0, 56.0);
            let card_w = ((inner_w - g * 2.0) * 0.30).clamp(280.0, 420.0).floor();
            let reel_w = (inner_w - g * 2.0 - card_w * 2.0).clamp(340.0, 520.0).floor();
            let total = card_w * 2.0 + reel_w + g * 2.0;
            let sx = hero.x + ((hero.w - total) * 0.5).floor();
            (
                RectF::new(sx, row_y, card_w, 186.0),
                RectF::new(sx + card_w + g, row_y, reel_w, 186.0),
                RectF::new(sx + card_w + reel_w + g * 2.0, row_y, card_w, 186.0),
            )
        } else if hero.w >= 720.0 {
            let cw = ((inner_w - gap) * 0.5).floor();
            let np = RectF::new(hero.x + inner_pad, row_y, cw, 186.0);
            let sc = RectF::new(np.x + cw + gap, row_y, inner_w - cw - gap, 186.0);
            let rw = inner_w.min(480.0);
            let rl = RectF::new(hero.x + ((hero.w - rw) * 0.5).floor(), row_y + 206.0, rw, 186.0);
            (np, rl, sc)
        } else {
            let np = RectF::new(hero.x + inner_pad, row_y, inner_w, 180.0);
            let rl = RectF::new(hero.x + inner_pad, np.y + 196.0, inner_w, 180.0);
            let sc = RectF::new(hero.x + inner_pad, rl.y + 196.0, inner_w, 180.0);
            (np, rl, sc)
        };

        let status_y = hero.y + hero.h - 38.0;
        let (tabs, trigger_btn, toast) = if hero.w >= 1100.0 {
            let ctrl_y = status_y - 76.0;
            let g = 24.0;
            let tabs_w = ((inner_w - g * 2.0) * 0.45).clamp(420.0, 620.0).floor();
            let trig_w = ((inner_w - g * 2.0) * 0.25).clamp(240.0, 340.0).floor();
            let toast_w = (inner_w - g * 2.0 - tabs_w - trig_w).clamp(260.0, 420.0).floor();
            let total = tabs_w + trig_w + toast_w + g * 2.0;
            let sx = hero.x + ((hero.w - total) * 0.5).floor();
            (
                RectF::new(sx, ctrl_y, tabs_w, 48.0),
                RectF::new(sx + tabs_w + g, ctrl_y, trig_w, 48.0),
                RectF::new(sx + tabs_w + trig_w + g * 2.0, ctrl_y, toast_w, 48.0),
            )
        } else if hero.w >= 640.0 {
            let row2_y = status_y - 74.0;
            let row1_y = row2_y - 62.0;
            let tabs = RectF::new(hero.x + inner_pad, row1_y, inner_w, 48.0);
            let half = ((inner_w - gap) * 0.5).floor();
            let trigger_btn = RectF::new(hero.x + inner_pad, row2_y, half, 48.0);
            let toast = RectF::new(hero.x + inner_pad + half + gap, row2_y, inner_w - half - gap, 48.0);
            (tabs, trigger_btn, toast)
        } else {
            let y3 = status_y - 68.0;
            let y2 = y3 - 58.0;
            let y1 = y2 - 58.0;
            (
                RectF::new(hero.x + inner_pad, y1, inner_w, 46.0),
                RectF::new(hero.x + inner_pad, y2, inner_w, 46.0),
                RectF::new(hero.x + inner_pad, y3, inner_w, 46.0),
            )
        };

        Page4Layout {
            hero,
            circles,
            now_playing,
            schedule,
            reel,
            tabs,
            trigger_btn,
            toast,
            status_y,
            content_bottom: hero.y + hero.h + scroll_y,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rects_overlap(a: RectF, b: RectF) -> bool {
        let eps = 0.5;
        a.x + eps < b.x + b.w && b.x + eps < a.x + a.w && a.y + eps < b.y + b.h && b.y + eps < a.y + a.h
    }

    fn rect_inside(inner: RectF, outer: RectF) -> bool {
        let tol = 2.0;
        inner.x >= outer.x - tol
            && inner.y >= outer.y - tol
            && inner.x + inner.w <= outer.x + outer.w + tol
            && inner.y + inner.h <= outer.y + outer.h + tol
    }

    #[test]
    fn responsive_layout_has_zero_card_overlap_and_strict_containment_across_all_resolutions() {
        let viewports = [
            (640.0f32, 480.0f32),
            (800.0, 600.0),
            (860.0, 900.0),
            (1024.0, 768.0),
            (1280.0, 720.0),
            (1440.0, 900.0),
            (1920.0, 1080.0),
            (2560.0, 1440.0),
            (3840.0, 2160.0),
        ];

        for &(vw, vh) in &viewports {
            for page in [
                GalleryPage::Controls,
                GalleryPage::Overlays,
                GalleryPage::Surfaces,
                GalleryPage::Sweep,
            ] {
                let lay = GalleryLayout::compute(vw, vh, page, 0.0);

                // 1. 导航栏 4 枚页签 + 主题/波浪切换胶囊共 6 枚互不重叠且严格在视口与页眉内
                let header_pills = [
                    lay.nav_rects[0].1,
                    lay.nav_rects[1].1,
                    lay.nav_rects[2].1,
                    lay.nav_rects[3].1,
                    lay.theme_toggle_rect,
                    lay.wave_toggle_rect,
                ];
                for i in 0..header_pills.len() {
                    let r = header_pills[i];
                    assert!(r.w > 70.0 && r.h > 24.0, "{vw}x{vh} header[{i}] invalid size: {r:?}");
                    assert!(
                        r.x >= 0.0 && r.x + r.w <= vw + 1.0 && r.y >= 0.0 && r.y + r.h <= lay.header_h + 1.0,
                        "{vw}x{vh} header[{i}] out of header bounds: {r:?}"
                    );
                    for (j, &other_r) in header_pills.iter().enumerate().skip(i + 1) {
                        assert!(
                            !rects_overlap(r, other_r),
                            "{vw}x{vh} header[{i}] {r:?} overlaps header[{j}] {other_r:?}"
                        );
                    }
                }

                // 2. 各页兄弟卡片互不重叠，且所有子控件均严格落于父卡片范围内
                match page {
                    GalleryPage::Controls => {
                        let cards = [lay.p1.c1, lay.p1.c2, lay.p1.ca, lay.p1.cb, lay.p1.cc, lay.p1.strip];
                        for i in 0..cards.len() {
                            assert!(cards[i].w > 200.0 && cards[i].h > 150.0);
                            assert!(cards[i].y >= lay.header_h - 1.0);
                            for j in (i + 1)..cards.len() {
                                assert!(
                                    !rects_overlap(cards[i], cards[j]),
                                    "Page1 {vw}x{vh}: card {i} {:?} overlaps card {j} {:?}",
                                    cards[i],
                                    cards[j]
                                );
                            }
                        }
                        for b in lay.p1.tint_btns.iter().chain(lay.p1.row2_btns.iter()) {
                            assert!(rect_inside(*b, lay.p1.c1), "Page1 {vw}x{vh}: button {b:?} outside c1");
                        }
                        for b in [lay.p1.coh_l, lay.p1.coh_r, lay.p1.pulled] {
                            assert!(rect_inside(b, lay.p1.c1), "Page1 {vw}x{vh}: row3 btn {b:?} outside c1");
                        }
                        for w in [lay.p1.act_idle, lay.p1.act_melt, lay.p1.act_done, lay.p1.act_err, lay.p1.bg_h, lay.p1.bg_v] {
                            assert!(rect_inside(w, lay.p1.c2), "Page1 {vw}x{vh}: {w:?} outside c2");
                        }
                        assert!(
                            lay.p1.act_err.x + lay.p1.act_err.w + 40.0 <= lay.p1.c2.x + lay.p1.c2.w,
                            "Page1 {vw}x{vh}: act_err split retry droplet overflows c2 right edge"
                        );
                        for w in [lay.p1.tabs_icons, lay.p1.tabs_move, lay.p1.tabs_v, lay.p1.badges[0], lay.p1.badges[1], lay.p1.badges[2]] {
                            assert!(rect_inside(w, lay.p1.ca), "Page1 {vw}x{vh}: {w:?} outside ca");
                        }
                        for w in [lay.p1.slide_fill, lay.p1.slide_bare, lay.p1.slide_pend, lay.p1.slide_done] {
                            assert!(rect_inside(w, lay.p1.cb), "Page1 {vw}x{vh}: {w:?} outside cb");
                        }
                        for w in [lay.p1.sl_labeled, lay.p1.sl_held, lay.p1.sl_range, lay.p1.sw_off, lay.p1.sw_mid, lay.p1.sw_labeled] {
                            assert!(rect_inside(w, lay.p1.cc), "Page1 {vw}x{vh}: {w:?} outside cc");
                        }
                        for w in [lay.p1.k_btn, lay.p1.k_act, lay.p1.k_tabs, lay.p1.k_slider, lay.p1.k_sw, lay.p1.k_badge] {
                            assert!(rect_inside(w, lay.p1.strip), "Page1 {vw}x{vh}: bench {w:?} outside strip");
                        }
                    }
                    GalleryPage::Overlays => {
                        let cards = [lay.p2.c1, lay.p2.c2, lay.p2.c3, lay.p2.c4, lay.p2.b1, lay.p2.b2, lay.p2.b3];
                        for i in 0..cards.len() {
                            assert!(cards[i].w > 240.0 && cards[i].h > 200.0);
                            for j in (i + 1)..cards.len() {
                                assert!(
                                    !rects_overlap(cards[i], cards[j]),
                                    "Page2 {vw}x{vh}: card {i} overlaps card {j}"
                                );
                            }
                        }
                        assert!(rect_inside(lay.p2.sel_open, lay.p2.c1));
                        assert!(rect_inside(lay.p2.sel_closed, lay.p2.c1));
                        assert!(rect_inside(lay.p2.dropdown, lay.p2.c2));
                        assert!(rect_inside(lay.p2.pop_closed_rect, lay.p2.c3));
                        assert!(rect_inside(lay.p2.pop_open_rect, lay.p2.c3));
                        assert!(rect_inside(lay.p2.menu_panel, lay.p2.c4));
                        assert!(rect_inside(lay.p2.srch_idle, lay.p2.b1));
                        assert!(rect_inside(lay.p2.srch_active, lay.p2.b1));
                        assert!(rect_inside(lay.p2.inp_adorn, lay.p2.b2));
                        assert!(rect_inside(lay.p2.inp_typed, lay.p2.b2));
                        assert!(rect_inside(lay.p2.inp_err, lay.p2.b2));
                    }
                    GalleryPage::Surfaces => {
                        let cards = [
                            lay.p3.c_cards,
                            lay.p3.c_reel,
                            lay.p3.c_toast,
                            lay.p3.c_dlg,
                            lay.p3.c_carousel,
                        ];
                        for i in 0..cards.len() {
                            assert!(cards[i].w > 260.0 && cards[i].h > 180.0);
                            for j in (i + 1)..cards.len() {
                                assert!(
                                    !rects_overlap(cards[i], cards[j]),
                                    "Page3 {vw}x{vh}: card {i} overlaps card {j}"
                                );
                            }
                        }
                        for c in [lay.p3.card_weather, lay.p3.card_activity, lay.p3.card_batteries] {
                            assert!(rect_inside(c, lay.p3.c_cards));
                        }
                        assert!(rect_inside(lay.p3.dt_reel, lay.p3.c_reel));
                        assert!(rect_inside(lay.p3.time_reel, lay.p3.c_reel));
                        assert!(!rects_overlap(lay.p3.dt_reel, lay.p3.time_reel));
                        assert!(rect_inside(lay.p3.dlg1_modal, lay.p3.stage1));
                        assert!(rect_inside(lay.p3.dlg2_modal, lay.p3.stage2));
                        assert!(rect_inside(lay.p3.carousel_h, lay.p3.c_carousel));
                        assert!(rect_inside(lay.p3.carousel_v, lay.p3.c_carousel));
                        assert!(!rects_overlap(lay.p3.carousel_h, lay.p3.carousel_v));
                    }
                    GalleryPage::Sweep => {
                        let hero = lay.p4.hero;
                        for w in [
                            lay.p4.now_playing,
                            lay.p4.reel,
                            lay.p4.schedule,
                            lay.p4.tabs,
                            lay.p4.trigger_btn,
                            lay.p4.toast,
                        ] {
                            assert!(rect_inside(w, hero), "Page4 {vw}x{vh}: {w:?} outside hero {hero:?}");
                        }
                        let widgets = [
                            lay.p4.now_playing,
                            lay.p4.reel,
                            lay.p4.schedule,
                            lay.p4.tabs,
                            lay.p4.trigger_btn,
                            lay.p4.toast,
                        ];
                        for i in 0..widgets.len() {
                            for j in (i + 1)..widgets.len() {
                                assert!(
                                    !rects_overlap(widgets[i], widgets[j]),
                                    "Page4 {vw}x{vh}: widget {i} {:?} overlaps widget {j} {:?}",
                                    widgets[i],
                                    widgets[j]
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

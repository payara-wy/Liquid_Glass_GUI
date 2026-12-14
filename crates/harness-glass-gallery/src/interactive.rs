//! 演示舞台全量真实鼠标互动状态机（覆盖 4 页全部 21 个可交互液态玻璃组件）
//!
//! - 点击、按压、拖拽、悬停与滚轮均直接驱动真实 `harness-glass-kit` 组件结构体与物理弹簧；
//! - 未被用户接管的动效基准项在静态截帧与回归单测中仍保持 100% 确定性渲染；
//! - 一旦用户点击或拖拽任意组件，该组件立即平滑切换为真实鼠标手势接管，松手后沿解析弹簧/惯性曲线自然落定。

use harness_glass_kit::{
    AccordionVariant, ActionPhase, ButtonGroupEntry, ButtonVariant, CardPreset, CarouselHit,
    CarouselSlide, CheckboxShape, ControlSize, DateReelMode, DropdownItem, DropdownOpening,
    GlassAccordion, GlassActionButton, GlassBadge, GlassButton, GlassButtonGroup, GlassCard,
    GlassCarousel, GlassCheckbox, GlassCounter, GlassDateReel, GlassDialog, GlassDropdownMenu,
    GlassGather, GlassInput, GlassMenu, GlassPalette, GlassPopover, GlassSearch, GlassSelect,
    GlassSlideToConfirm, GlassSlider, GlassSweep, GlassSwitch, GlassTabs, GlassTempo,
    GlassThemeMode, GlassToast, GlassToaster, IconKind, IconPosition, InputAdornment, LabelSide,
    MenuEntry, Orientation, PopoverAction, PopupFrom, PopupSide, RectF, SearchLayer, SelectOption,
    SlidePhase, SweepOrigin, SweepPalettePreset, TabOption, ToastKind,
};

use crate::layout::GalleryLayout;
use crate::pages::GalleryPage;

/// 传递给 `GalleryStage` 的 Pass 5 色波控制状态引用
pub struct SweepControlRef<'a> {
    pub origin: &'a mut SweepOrigin,
    pub palette: &'a mut SweepPalettePreset,
    pub progress: &'a mut f32,
    pub gather_mode: &'a mut bool,
}

/// 单次指针/滚轮/帧步进对画廊各渲染域的影响反馈
#[derive(Debug, Default)]
pub struct StageUpdate {
    pub static_dirty: bool,
    pub dynamic_dirty: bool,
    pub needs_anim: bool,
    pub toggle_theme: Option<GlassThemeMode>,
    pub feedback: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ActiveDrag {
    None,
    PullButton { start_x: f32, start_y: f32 },
    Tabs {
        id: u8,
        start_x: f32,
        start_y: f32,
        dragged: bool,
    },
    Slide { id: u8 },
    Slider { id: u8 },
    RangeSlider { handle: u8 }, // 0 = start, 1 = end
    DateReel {
        which: u8, // 0 = p3 dt_reel, 1 = p3 time_reel, 2 = p4 date_picker
        col: usize,
        start_y: f32,
        last_y: f32,
        start_offset: f32,
        velocity_rows_s: f32,
        moved: bool,
    },
    Carousel {
        which: u8, // 0 = horizontal, 1 = vertical
        start_x: f32,
        start_y: f32,
        start_pos: f32,
        moved: bool,
        hit_slide: Option<usize>,
    },
    ButtonPress {
        id: u8,
        start_x: f32,
        start_y: f32,
    },
}

/// 贯穿 4 个演示页面的完整真实组件状态容器
pub struct GalleryStage {
    // --- Page 1: Controls (#1..#6, #8..#10, #22) ---
    pub tint_btns: Vec<GlassButton>,
    pub row2_btns: Vec<GlassButton>, // Play, Next, Save, Auto Ink, Pressed
    pub coh_l: GlassButton,
    pub coh_r: GlassButton,
    pub pulled: GlassButton,
    pub pulled_user_active: bool,

    pub act_idle: GlassActionButton,
    pub act_melt: GlassActionButton,
    pub act_melt_user: bool,
    pub act_done: GlassActionButton,
    pub act_err: GlassActionButton,
    pub bg_h: GlassButtonGroup,
    pub bg_v: GlassButtonGroup,

    pub tabs_icons: GlassTabs,
    pub tabs_move: GlassTabs,
    pub tabs_move_user: bool,
    pub tabs_v: GlassTabs,
    pub p1_tabs_counter: GlassCounter,

    pub badges: [GlassBadge; 3],
    pub badge_paused: [bool; 4], // 0..3 = b1..b3, 3 = k_badge

    pub slide_fill: GlassSlideToConfirm,
    pub slide_bare: GlassSlideToConfirm,
    pub slide_bare_user: bool,
    pub slide_pend: GlassSlideToConfirm,
    pub slide_pend_user: bool,
    pub slide_done: GlassSlideToConfirm,

    pub checkboxes: [GlassCheckbox; 4],

    pub sl_labeled: GlassSlider,
    pub sl_held: GlassSlider,
    pub sl_held_user: bool,
    pub sl_range: GlassSlider,

    pub sw_off: GlassSwitch,
    pub sw_mid: GlassSwitch,
    pub sw_mid_user: bool,
    pub sw_labeled: GlassSwitch,

    // Page 1 Bottom Bench
    pub k_btn: GlassButton,
    pub k_btn_user: bool,
    pub k_act: GlassActionButton,
    pub k_act_user: bool,
    pub k_tabs: GlassTabs,
    pub k_tabs_user: bool,
    pub k_slider: GlassSlider,
    pub k_slider_user: bool,
    pub k_sw: GlassSwitch,
    pub k_sw_user: bool,
    pub k_badge: GlassBadge,

    // --- Page 2: Overlays (#11..#16, #18) ---
    pub sel_open: GlassSelect,
    pub sel_open_user: bool,
    pub sel_closed: GlassSelect,
    pub dropdown: GlassDropdownMenu,
    pub pop_closed: GlassPopover,
    pub pop_open: GlassPopover,
    pub menu: GlassMenu,
    pub srch_idle: GlassSearch,
    pub srch_active: GlassSearch,
    pub inp_adorn: GlassInput,
    pub inp_typed: GlassInput,
    pub inp_err: GlassInput,
    pub inp_err_user: bool,
    pub acc_pills: GlassAccordion,
    pub acc_tiles: GlassAccordion,

    // --- Page 3: Surfaces (#7, #17, #19, #20, #23) ---
    pub card_weather: GlassCard,
    pub card_activity: GlassCard,
    pub card_batteries: GlassCard,
    pub card_boost: f32,
    pub dt_reel: GlassDateReel,
    pub time_reel: GlassDateReel,
    pub toaster_pile: GlassToaster,
    pub toaster_expanded: GlassToaster,
    pub dlg1: GlassDialog,
    pub dlg2: GlassDialog,
    pub carousel_h: GlassCarousel,
    pub carousel_v: GlassCarousel,

    // --- Page 4: Sweep & Gather (#21 + Stage widgets) ---
    pub p4_now_playing: GlassCard,
    pub p4_schedule: GlassCard,
    pub p4_reel: GlassDateReel,
    pub p4_tabs: GlassTabs,
    pub p4_trigger_btn: GlassButton,
    pub p4_toast: GlassToast,
    pub p4_live_sweep: GlassSweep,
    pub p4_live_gather: GlassGather,
    pub p4_live_playing: bool,

    active_drag: ActiveDrag,
    palette_is_light: bool,
    viewport_w: f32,
    viewport_h: f32,
    p4_hero: RectF,
}

impl Default for GalleryStage {
    fn default() -> Self {
        Self::new(GlassPalette::light())
    }
}

impl GalleryStage {
    pub fn new(palette: GlassPalette) -> Self {
        let c1 = RectF::new(36.0, 76.0, 670.0, 260.0);
        let c2 = RectF::new(734.0, 76.0, 670.0, 260.0);
        let ca = RectF::new(36.0, 354.0, 442.0, 262.0);
        let cb = RectF::new(498.0, 354.0, 444.0, 262.0);
        let cc = RectF::new(962.0, 354.0, 442.0, 262.0);
        let strip = RectF::new(36.0, 634.0, 1368.0, 238.0);

        let tints = [0.0f32, 0.25, 0.50, 0.75, 1.0];
        let tint_btns = tints
            .iter()
            .enumerate()
            .map(|(i, &alpha)| {
                let rect = RectF::new(c1.x + 22.0 + i as f32 * 126.0, c1.y + 62.0, 112.0, 40.0);
                GlassButton::clear(format!("Tint {alpha:.2}"), rect, ControlSize::Md, alpha)
            })
            .collect();

        let play = GlassButton::clear(
            "Play",
            RectF::new(c1.x + 22.0, c1.y + 122.0, 102.0, 42.0),
            ControlSize::Md,
            0.08,
        )
        .with_icon(IconKind::Play);
        let square = GlassButton::clear(
            "Next",
            RectF::new(c1.x + 136.0, c1.y + 122.0, 112.0, 42.0),
            ControlSize::Md,
            0.12,
        )
        .with_icon(IconKind::ArrowRight)
        .with_icon_position(IconPosition::End)
        .with_corner_radius(10.0);
        let blue = GlassButton::tinted(
            "Save",
            RectF::new(c1.x + 260.0, c1.y + 122.0, 104.0, 42.0),
            ControlSize::Md,
            palette.accent_blue,
        );
        let light_mint = GlassButton::tinted(
            "Auto Ink",
            RectF::new(c1.x + 376.0, c1.y + 122.0, 116.0, 42.0),
            ControlSize::Md,
            [0.70, 0.96, 0.78],
        );
        let mut pressed = GlassButton::clear(
            "Pressed",
            RectF::new(c1.x + 504.0, c1.y + 122.0, 144.0, 42.0),
            ControlSize::Md,
            0.10,
        )
        .with_icon(IconKind::Sparkles);
        pressed.press_spring.snap(0.95);
        pressed.press_local = (-18.0, -4.0);

        let mut coh_l = GlassButton::clear(
            "Copy",
            RectF::new(c1.x + 28.0, c1.y + 188.0, 112.0, 42.0),
            ControlSize::Md,
            0.08,
        )
        .with_icon(IconKind::Copy);
        coh_l.press_spring.snap(0.85);
        let coh_r = GlassButton::clear(
            "Paste",
            RectF::new(c1.x + 146.0, c1.y + 188.0, 112.0, 42.0),
            ControlSize::Md,
            0.08,
        )
        .with_icon(IconKind::Folder);

        let pulled = GlassButton::clear(
            "Pull",
            RectF::new(c1.x + 292.0, c1.y + 188.0, 92.0, 42.0),
            ControlSize::Md,
            0.08,
        )
        .with_pull(true);

        let act_idle = GlassActionButton::new(
            "Deploy",
            "Deploying…",
            "Deployed",
            RectF::new(c2.x + 20.0, c2.y + 62.0, 96.0, 38.0),
        )
        .with_reset_after(1.6);

        let mut act_melt = GlassActionButton::new(
            "Deploy",
            "Deploying…",
            "Deployed",
            RectF::new(c2.x + 178.0, c2.y + 62.0, 96.0, 38.0),
        )
        .with_reset_after(1.6);
        act_melt.phase = ActionPhase::Melting(0.42);
        act_melt.press_spring.snap(0.80);

        let mut act_done = GlassActionButton::new(
            "Deploy",
            "Deploying…",
            "Deployed",
            RectF::new(c2.x + 332.0, c2.y + 62.0, 114.0, 38.0),
        )
        .with_reset_after(1.6);
        act_done.phase = ActionPhase::Done { elapsed: 0.22 };

        let mut act_err = GlassActionButton::new(
            "Deploy",
            "Deploying…",
            "Deployed",
            RectF::new(c2.x + 464.0, c2.y + 62.0, 108.0, 38.0),
        )
        .with_error_label("Retry")
        .with_reset_after(1.6);
        act_err.phase = ActionPhase::Error { split: 1.0 };

        let mut bg_h = GlassButtonGroup::from_entries(
            vec![
                ButtonGroupEntry::Item {
                    icon: Some(IconKind::Copy),
                    label: "Copy".into(),
                    reveal_label: Some("Copied!".into()),
                    reveal_open: true,
                    reveal_progress: 1.0,
                    disabled: false,
                },
                ButtonGroupEntry::Separator,
                ButtonGroupEntry::Text {
                    icon: None,
                    text: "v3.2".into(),
                },
                ButtonGroupEntry::Item {
                    icon: Some(IconKind::Share),
                    label: "Share".into(),
                    reveal_label: None,
                    reveal_open: false,
                    reveal_progress: 0.0,
                    disabled: false,
                },
                ButtonGroupEntry::Item {
                    icon: Some(IconKind::Archive),
                    label: "Save".into(),
                    reveal_label: None,
                    reveal_open: false,
                    reveal_progress: 0.0,
                    disabled: false,
                },
            ],
            RectF::new(c2.x + 20.0, c2.y + 150.0, 488.0, 44.0),
            Orientation::Horizontal,
            ButtonVariant::Clear { tint: 0.14 },
        );
        bg_h.pressed_index = Some(3);
        bg_h.press_spring.snap(0.92);

        let bg_v = GlassButtonGroup::from_entries(
            vec![
                ButtonGroupEntry::Item {
                    icon: Some(IconKind::Plus),
                    label: "Zoom +".into(),
                    reveal_label: None,
                    reveal_open: false,
                    reveal_progress: 0.0,
                    disabled: false,
                },
                ButtonGroupEntry::Separator,
                ButtonGroupEntry::Item {
                    icon: Some(IconKind::Minus),
                    label: "Zoom -".into(),
                    reveal_label: None,
                    reveal_open: false,
                    reveal_progress: 0.0,
                    disabled: false,
                },
                ButtonGroupEntry::Item {
                    icon: Some(IconKind::Locate),
                    label: "Center".into(),
                    reveal_label: None,
                    reveal_open: false,
                    reveal_progress: 0.0,
                    disabled: false,
                },
            ],
            RectF::new(c2.x + 530.0, c2.y + 126.0, 118.0, 118.0),
            Orientation::Vertical,
            ButtonVariant::Clear { tint: 0.16 },
        );

        let tabs_icons = GlassTabs::from_options(
            vec![
                TabOption::with_icon("Grid", IconKind::Grid),
                TabOption::with_icon("List", IconKind::List),
                TabOption::with_icon("Rows", IconKind::Rows),
            ],
            RectF::new(ca.x + 20.0, ca.y + 62.0, 294.0, 42.0),
            Orientation::Horizontal,
            0,
        );

        let mut tabs_move = GlassTabs::new(
            vec!["Overview".into(), "Optics".into(), "Motion".into()],
            RectF::new(ca.x + 20.0, ca.y + 120.0, 294.0, 42.0),
            1,
        );
        tabs_move.press_spring.snap(0.95);

        let mut tabs_v = GlassTabs::from_options(
            vec![
                TabOption::text("Day"),
                TabOption::text("Week"),
                TabOption::text("Year"),
            ],
            RectF::new(ca.x + 328.0, ca.y + 62.0, 94.0, 120.0),
            Orientation::Vertical,
            1,
        );
        tabs_v.press_spring.snap(0.85);

        let b1 = GlassBadge::new("LIQUID GLASS", RectF::new(ca.x + 20.0, ca.y + 206.0, 122.0, 28.0));
        let b2 = GlassBadge::colored(
            "VULKAN 1.3",
            RectF::new(ca.x + 156.0, ca.y + 206.0, 122.0, 28.0),
            [0.95, 0.42, 0.14],
            [1.0, 1.0, 1.0],
        )
        .with_dot_rgb([0.99, 0.90, 0.30]);
        let b3 = GlassBadge::colored(
            "WAYLAND V3",
            RectF::new(ca.x + 292.0, ca.y + 206.0, 126.0, 28.0),
            [0.36, 0.38, 0.94],
            [1.0, 1.0, 1.0],
        )
        .with_dot_rgb([0.35, 0.92, 0.98]);

        let slide_fill = GlassSlideToConfirm::new(
            "Slide to confirm",
            RectF::new(cb.x + 20.0, cb.y + 56.0, 404.0, 40.0),
        );
        let mut slide_bare = GlassSlideToConfirm::new(
            "Bare + mirror drag",
            RectF::new(cb.x + 20.0, cb.y + 106.0, 404.0, 40.0),
        )
        .with_bare_track(true);
        slide_bare.set_progress(0.45, true);
        slide_bare.press_spring.snap(0.95);
        let mut slide_pend = GlassSlideToConfirm::new(
            "Working…",
            RectF::new(cb.x + 20.0, cb.y + 156.0, 194.0, 38.0),
        );
        slide_pend.set_pending(0.0);
        let mut slide_done = GlassSlideToConfirm::new(
            "Confirmed",
            RectF::new(cb.x + 230.0, cb.y + 156.0, 194.0, 38.0),
        );
        slide_done.set_progress(1.0, false);

        let chk1 = GlassCheckbox::new((cb.x + 22.0, cb.y + 216.0), ControlSize::Sm, "Sm", true);
        let chk2 = GlassCheckbox::new((cb.x + 98.0, cb.y + 214.0), ControlSize::Md, "Rounded", true);
        let chk3 = GlassCheckbox::new((cb.x + 212.0, cb.y + 212.0), ControlSize::Lg, "Circle", true)
            .with_shape(CheckboxShape::Circle)
            .with_color(palette.accent_indigo);
        let mut chk4 =
            GlassCheckbox::new((cb.x + 324.0, cb.y + 212.0), ControlSize::Lg, "Held", true)
                .with_shape(CheckboxShape::Circle)
                .with_color(palette.accent_orange);
        chk4.press_spring.snap(0.88);

        let sl_labeled = GlassSlider::single(
            RectF::new(cc.x + 24.0, cc.y + 78.0, 394.0, 26.0),
            0.64,
            palette.accent_blue,
        )
        .with_label("Brightness", true)
        .with_end_icons(IconKind::Moon, IconKind::Sun);
        let mut sl_held = GlassSlider::single(
            RectF::new(cc.x + 24.0, cc.y + 114.0, 394.0, 34.0),
            0.56,
            palette.accent_orange,
        )
        .with_lens_scale(0.84);
        sl_held.press_spring.snap(1.0);
        let mut sl_range = GlassSlider::range(
            RectF::new(cc.x + 24.0, cc.y + 156.0, 394.0, 32.0),
            0.22,
            0.78,
            palette.accent_indigo,
        );
        sl_range.press_spring.snap(0.92);

        let sw_off = GlassSwitch::new(RectF::new(cc.x + 24.0, cc.y + 202.0, 62.0, 32.0), false);
        let mut sw_mid = GlassSwitch::new(RectF::new(cc.x + 106.0, cc.y + 202.0, 62.0, 32.0), true);
        sw_mid.travel.value = 0.50;
        sw_mid.press_spring.snap(1.0);
        let sw_labeled = GlassSwitch::new(RectF::new(cc.x + 190.0, cc.y + 202.0, 62.0, 32.0), true)
            .with_color(palette.accent_indigo)
            .with_label("RGB Dispersion", "Crystal edge", LabelSide::Right);

        // Page 1 bottom bench
        let k_btn = GlassButton::clear(
            "Crystal XL",
            RectF::new(strip.x + 48.0, strip.y + 98.0, 196.0, 64.0),
            ControlSize::Xl,
            0.04,
        )
        .with_icon(IconKind::Play)
        .with_tempo(GlassTempo::Quick);
        let mut k_act = GlassActionButton::new(
            "Deploy",
            "Deploying…",
            "Deployed",
            RectF::new(strip.x + 286.0, strip.y + 106.0, 148.0, 48.0),
        )
        .with_reset_after(1.6);
        k_act.phase = ActionPhase::Pending(0.0);
        let mut k_tabs = GlassTabs::new(
            vec!["Prism".into(), "Dome".into(), "Caustic".into()],
            RectF::new(strip.x + 484.0, strip.y + 104.0, 310.0, 50.0),
            1,
        );
        k_tabs.press_spring.snap(0.95);
        let mut k_slider = GlassSlider::single(
            RectF::new(strip.x + 834.0, strip.y + 112.0, 260.0, 36.0),
            0.5,
            palette.accent_blue,
        );
        k_slider.press_spring.snap(1.0);
        let mut k_sw = GlassSwitch::new(RectF::new(strip.x + 1134.0, strip.y + 110.0, 82.0, 40.0), true);
        k_sw.press_spring.snap(0.95);
        let mut k_badge = GlassBadge::new(
            "1:1 PARITY 23/23",
            RectF::new(strip.x + 1236.0, strip.y + 115.0, 108.0, 30.0),
        );
        k_badge.text_rgb = Some([1.0, 1.0, 1.0]);
        k_badge.dot_rgb = Some([0.76, 0.94, 1.0]);
        k_badge.tint = 0.06;

        // --- Page 2: Overlays ---
        let p2_c1 = RectF::new(36.0, 76.0, 322.0, 388.0);
        let p2_c2 = RectF::new(378.0, 76.0, 322.0, 388.0);
        let p2_c3 = RectF::new(720.0, 76.0, 322.0, 388.0);
        let p2_c4 = RectF::new(1062.0, 76.0, 342.0, 388.0);
        let p2_b1 = RectF::new(36.0, 482.0, 442.0, 392.0);
        let p2_b2 = RectF::new(498.0, 482.0, 444.0, 392.0);
        let p2_b3 = RectF::new(962.0, 482.0, 442.0, 392.0);

        let mut sel_open = GlassSelect::with_options(
            RectF::new(p2_c1.x + 28.0, p2_c1.y + 78.0, 266.0, 38.0),
            vec![
                SelectOption::new("Vulkan 1.3 Dynamic"),
                SelectOption::new("Wayland Direct DRM"),
                SelectOption::disabled("Legacy OpenGL (Off)"),
                SelectOption::new("13-Tap Compute Mip"),
            ],
            Some(0),
            true,
        )
        .with_label("Render Backend", "Choose backend");
        sel_open.hovered_option = Some(1);

        let sel_closed = GlassSelect::with_options(
            RectF::new(p2_c1.x + 28.0, p2_c1.y + 328.0, 266.0, 38.0),
            vec![SelectOption::new("Default"), SelectOption::new("Quick")],
            None,
            false,
        )
        .with_label("Motion Tempo", "Select a tempo…");

        let mut dropdown = GlassDropdownMenu::new(
            "Layer Actions",
            RectF::new(p2_c2.x + 28.0, p2_c2.y + 184.0, 266.0, 38.0),
            vec![
                DropdownItem::new(IconKind::Copy, "Duplicate Layer"),
                DropdownItem::new(IconKind::Share, "Export Spec JSON"),
                DropdownItem::new(IconKind::Archive, "Save Glass Preset"),
                DropdownItem {
                    icon: IconKind::Pencil,
                    label: "Edit Shader (Locked)".into(),
                    destructive: false,
                    disabled: true,
                    separator_before: false,
                },
                DropdownItem::destructive(IconKind::Trash, "Delete Layer", true),
            ],
            true,
        )
        .with_opening(DropdownOpening::OverCenter {
            from: PopupFrom::Bottom,
        });
        dropdown.hovered = Some(1);

        let pop_closed = GlassPopover::new(
            "Open Popover",
            "Optics",
            vec![
                ("Bevel".into(), "0.32".into()),
                ("Dispersion".into(), "0.12".into()),
                ("Backend".into(), "Vulkan 1.3".into()),
            ],
            RectF::new(p2_c3.x + 28.0, p2_c3.y + 62.0, 148.0, 38.0),
            (266.0, 176.0),
            false,
        );

        let pop_open = GlassPopover::with_actions(
            "Inspect",
            Some(IconKind::Sliders),
            "Refraction Preset",
            "Tune bevel, frost blur, and RGB dispersion live on Vulkan 1.3.",
            vec![
                PopoverAction {
                    label: "Cancel".into(),
                    icon: None,
                    solid: false,
                },
                PopoverAction {
                    label: "Apply".into(),
                    icon: Some(IconKind::Check),
                    solid: true,
                },
            ],
            RectF::new(p2_c3.x + 86.0, p2_c3.y + 210.0, 148.0, 38.0),
            (266.0, 212.0),
            true,
        );

        let mut menu = GlassMenu::with_trigger(
            RectF::new(p2_c4.x + 14.0, p2_c4.y + 58.0, 96.0, 34.0),
            IconKind::Ellipsis,
            "Menu",
            RectF::new(p2_c4.x + 14.0, p2_c4.y + 98.0, 178.0, 274.0),
            PopupSide::Bottom,
            vec![
                MenuEntry::Section("DISPLAY".into()),
                MenuEntry::Checkbox {
                    label: "Dispersion".into(),
                    checked: true,
                },
                MenuEntry::Checkbox {
                    label: "Live Mip".into(),
                    checked: true,
                },
                MenuEntry::Divider,
                MenuEntry::Section("THEME".into()),
                MenuEntry::Radio {
                    label: "Light".into(),
                    selected: palette.is_light(),
                },
                MenuEntry::Radio {
                    label: "Dark".into(),
                    selected: !palette.is_light(),
                },
                MenuEntry::Submenu {
                    icon: IconKind::Layers,
                    label: "Presets".into(),
                    items: vec!["Clear".into(), "Tinted".into(), "Crystal".into()],
                    open: true,
                },
                MenuEntry::Divider,
                MenuEntry::Destructive {
                    icon: IconKind::Trash,
                    label: "Reset All".into(),
                },
            ],
            true,
        );
        menu.hovered_index = Some(1);

        let make_layers = || {
            vec![
                SearchLayer::new("Mail", IconKind::Mail),
                SearchLayer::new("People", IconKind::Users),
                SearchLayer::new("Files", IconKind::Folder),
                SearchLayer::new("Actions", IconKind::Zap),
            ]
        };
        let srch_idle = GlassSearch::new(
            RectF::new(p2_b1.x + 20.0, p2_b1.y + 58.0, 400.0, 40.0),
            "Search components…",
            "",
            vec![
                (IconKind::Layers, "GlassTabs Optical Lens".into(), "Control".into()),
                (IconKind::Sparkles, "GlassSweep Wave".into(), "Pass 5".into()),
            ],
        )
        .with_layers(make_layers());

        let mut srch_active = GlassSearch::new(
            RectF::new(p2_b1.x + 20.0, p2_b1.y + 132.0, 400.0, 40.0),
            "Search…",
            "liq",
            vec![
                (IconKind::Sparkles, "LiquidGlassRenderer".into(), "Vulkan 1.3".into()),
                (IconKind::Layers, "BackdropMipPyramid".into(), "13-Tap".into()),
                (IconKind::Zap, "GlassSweep Pass 5".into(), "Shader".into()),
            ],
        )
        .with_layers(make_layers())
        .with_completion("liquid glass");
        srch_active.active_layer = Some(2);

        let inp_adorn = GlassInput::new(
            RectF::new(p2_b2.x + 24.0, p2_b2.y + 78.0, 396.0, 40.0),
            "username",
            "design",
            false,
        )
        .with_label("Handle (Start Icon + End Suffix)")
        .with_start(InputAdornment::Icon(IconKind::Users))
        .with_end(InputAdornment::Text("@glass.dev".into()))
        .with_clearable(false);

        let mut inp_typed = GlassInput::new(
            RectF::new(p2_b2.x + 24.0, p2_b2.y + 158.0, 396.0, 40.0),
            "Email",
            "hello@liquidglass.dev",
            false,
        )
        .with_label("Email (Focused + Pinched × Clear Droplet)")
        .with_start(InputAdornment::Icon(IconKind::Mail));
        inp_typed.focused = true;
        inp_typed.clear_drop_spring.snap(1.0);

        let mut inp_err = GlassInput::new(
            RectF::new(p2_b2.x + 24.0, p2_b2.y + 240.0, 396.0, 40.0),
            "API Token",
            "bad_token_99",
            true,
        )
        .with_label("API Token (Invalid Shake + Floating Error Pill)")
        .with_error_message("Token must begin with lg_live_");
        inp_err.clear_drop_spring.snap(0.62);

        let acc_pills = GlassAccordion::new(
            AccordionVariant::Pills,
            (p2_b3.x + 18.0, p2_b3.y + 88.0),
            196.0,
            vec![
                ("Refraction", "Real Snell displacement bends underlay shapes.", true),
                ("Dispersion", "RGB edge offset along bevel normals.", false),
                ("Cohesion", "Smooth-min SDF bridges merge nearby glass.", false),
            ],
        )
        .with_pill_nav(true);

        let acc_tiles = GlassAccordion::new(
            AccordionVariant::Tiles,
            (p2_b3.x + 226.0, p2_b3.y + 88.0),
            198.0,
            vec![
                ("Wayland v3", "Atomic zero-lag glass protocol.", false),
                ("Vulkan 1.3", "Single instanced SDF shader.", true),
                ("13-Tap Mip", "Half-res dual Kawase pyramid.", false),
                ("60-120 Hz", "Analytical spring kinematics.", false),
            ],
        )
        .with_bounce(true);

        // --- Page 3: Surfaces ---
        let c_cards = RectF::new(36.0, 76.0, 668.0, 270.0);
        let c_reel = RectF::new(36.0, 360.0, 668.0, 286.0);
        let c_toast = RectF::new(36.0, 660.0, 668.0, 214.0);
        let c_dlg = RectF::new(726.0, 76.0, 678.0, 798.0);

        let card_weather = GlassCard::new(
            CardPreset::Weather,
            RectF::new(c_cards.x + 18.0, c_cards.y + 62.0, 202.0, 186.0),
        );
        let card_activity = GlassCard::new(
            CardPreset::ActivityRing,
            RectF::new(c_cards.x + 233.0, c_cards.y + 62.0, 202.0, 186.0),
        );
        let card_batteries = GlassCard::new(
            CardPreset::Batteries,
            RectF::new(c_cards.x + 448.0, c_cards.y + 62.0, 202.0, 186.0),
        );

        let dt_reel = GlassDateReel::with_mode(
            RectF::new(c_reel.x + 20.0, c_reel.y + 60.0, 396.0, 204.0),
            DateReelMode::DateTime,
            5,
            24,
        );
        let time_reel = GlassDateReel::with_mode(
            RectF::new(c_reel.x + 434.0, c_reel.y + 60.0, 214.0, 204.0),
            DateReelMode::Time,
            15,
            12,
        );

        let mut toaster_pile = GlassToaster::new(
            RectF::new(c_toast.x + 20.0, c_toast.y + 78.0, 298.0, 52.0),
            "Notifications",
            false,
        );
        toaster_pile.gather_enabled = false;
        Self::populate_pile_toasts(&mut toaster_pile, palette);

        let mut toaster_expanded = GlassToaster::new(
            RectF::new(c_toast.x + 340.0, c_toast.y + 56.0, 308.0, 44.0),
            "Notifications",
            true,
        );
        toaster_expanded.gather_enabled = false;
        Self::populate_expanded_toasts(&mut toaster_expanded);

        let stage1 = RectF::new(c_dlg.x + 22.0, c_dlg.y + 62.0, c_dlg.w - 44.0, 346.0);
        let dlg1 = GlassDialog::new(
            stage1,
            RectF::new(stage1.x + 92.0, stage1.y + 24.0, 450.0, 298.0),
            "Save Glass Preset",
            "Store current bevel, frost, and dispersion curves as a reusable kit preset.",
            "Cancel",
            "Save Preset",
            true,
        )
        .with_icon(IconKind::Sparkles)
        .with_form_input("Preset name", "Crystal Alabaster")
        .with_dont_ask_again(true);

        let stage2 = RectF::new(c_dlg.x + 22.0, c_dlg.y + 430.0, c_dlg.w - 44.0, 346.0);
        let dlg2 = GlassDialog::new(
            stage2,
            RectF::new(stage2.x + 122.0, stage2.y + 26.0, 390.0, 294.0),
            "Unsaved Optics Changes",
            "Your modified refraction parameters have not been exported yet.",
            "Cancel",
            "Save & Close",
            true,
        )
        .with_icon(IconKind::Warning)
        .with_three_stacked_actions("Discard Changes");

        let p1_tabs_counter = GlassCounter::new(120, true).with_affixes("", " Hz");

        let carousel_h = GlassCarousel::new(
            RectF::new(56.0, 948.0, 840.0, 214.0),
            vec![
                CarouselSlide {
                    title: "Glisse Bezel Edge".into(),
                    subtitle: "Edge glass pulls & bends passing slides".into(),
                    tag: "BEZEL OPTICS".into(),
                    accent_rgb: [0.06, 0.65, 0.91],
                    accent_secondary: [0.39, 0.40, 0.95],
                },
                CarouselSlide {
                    title: "7-Tap Dispersion".into(),
                    subtitle: "Continuous spectral prism across curved rims".into(),
                    tag: "SPECTRAL PRISM".into(),
                    accent_rgb: [0.98, 0.45, 0.09],
                    accent_secondary: [0.93, 0.28, 0.60],
                },
                CarouselSlide {
                    title: "MIRROR Rim Light".into(),
                    subtitle: "Real-time backdrop mip bounce along edges".into(),
                    tag: "VULKAN 1.3".into(),
                    accent_rgb: [0.06, 0.73, 0.51],
                    accent_secondary: [0.05, 0.58, 0.53],
                },
                CarouselSlide {
                    title: "Budding Controls".into(),
                    subtitle: "SDF droplet buds off dot pill on arrival".into(),
                    tag: "5 RAD/S GLIDE".into(),
                    accent_rgb: [0.55, 0.36, 0.96],
                    accent_secondary: [0.23, 0.51, 0.96],
                },
            ],
        )
        .with_orientation(Orientation::Horizontal)
        .with_bend(true);

        let carousel_v = GlassCarousel::new(
            RectF::new(914.0, 948.0, 470.0, 214.0),
            vec![
                CarouselSlide {
                    title: "Vertical Rail".into(),
                    subtitle: "Top & bottom Bezel lenses".into(),
                    tag: "VERTICAL".into(),
                    accent_rgb: [0.23, 0.51, 0.96],
                    accent_secondary: [0.06, 0.73, 0.51],
                },
                CarouselSlide {
                    title: "Critical Glide".into(),
                    subtitle: "w = 5 rad/s, zeta = 1.0".into(),
                    tag: "KINEMATICS".into(),
                    accent_rgb: [0.93, 0.28, 0.60],
                    accent_secondary: [0.55, 0.36, 0.96],
                },
                CarouselSlide {
                    title: "Rubber Overdrag".into(),
                    subtitle: "iOS hyperbolic resistance 0.55".into(),
                    tag: "DRAG".into(),
                    accent_rgb: [0.96, 0.62, 0.04],
                    accent_secondary: [0.94, 0.27, 0.27],
                },
            ],
        )
        .with_orientation(Orientation::Vertical)
        .with_bend(true);

        // --- Page 4: Sweep & Gather ---
        let p4_now_playing =
            GlassCard::new(CardPreset::NowPlaying, RectF::new(96.0, 150.0, 360.0, 186.0));
        let p4_schedule =
            GlassCard::new(CardPreset::Schedule, RectF::new(984.0, 150.0, 360.0, 186.0));
        let p4_reel = GlassDateReel::date_picker(RectF::new(516.0, 150.0, 408.0, 186.0));
        let p4_tabs = GlassTabs::new(
            vec![
                "Top Sweep".into(),
                "Center Ring".into(),
                "Page Gather".into(),
                "Candy".into(),
            ],
            RectF::new(96.0, 684.0, 560.0, 48.0),
            0,
        );
        let p4_trigger_btn = GlassButton::tinted(
            "Trigger Sweep / Gather (Space)",
            RectF::new(686.0, 684.0, 294.0, 48.0),
            ControlSize::Lg,
            palette.accent_blue,
        )
        .with_icon(IconKind::Sparkles);
        let p4_toast = GlassToast::new(
            RectF::new(1004.0, 684.0, 340.0, 48.0),
            "Pass 5 Wave Sweep Active",
            "Replay",
            true,
        )
        .with_kind(ToastKind::Info);

        let mut stage = Self {
            tint_btns,
            row2_btns: vec![play, square, blue, light_mint, pressed],
            coh_l,
            coh_r,
            pulled,
            pulled_user_active: false,
            act_idle,
            act_melt,
            act_melt_user: false,
            act_done,
            act_err,
            bg_h,
            bg_v,
            tabs_icons,
            tabs_move,
            tabs_move_user: false,
            tabs_v,
            p1_tabs_counter,
            badges: [b1, b2, b3],
            badge_paused: [false; 4],
            slide_fill,
            slide_bare,
            slide_bare_user: false,
            slide_pend,
            slide_pend_user: false,
            slide_done,
            checkboxes: [chk1, chk2, chk3, chk4],
            sl_labeled,
            sl_held,
            sl_held_user: false,
            sl_range,
            sw_off,
            sw_mid,
            sw_mid_user: false,
            sw_labeled,
            k_btn,
            k_btn_user: false,
            k_act,
            k_act_user: false,
            k_tabs,
            k_tabs_user: false,
            k_slider,
            k_slider_user: false,
            k_sw,
            k_sw_user: false,
            k_badge,
            sel_open,
            sel_open_user: false,
            sel_closed,
            dropdown,
            pop_closed,
            pop_open,
            menu,
            srch_idle,
            srch_active,
            inp_adorn,
            inp_typed,
            inp_err,
            inp_err_user: false,
            acc_pills,
            acc_tiles,
            card_weather,
            card_activity,
            card_batteries,
            card_boost: 1.0,
            dt_reel,
            time_reel,
            toaster_pile,
            toaster_expanded,
            dlg1,
            dlg2,
            carousel_h,
            carousel_v,
            p4_now_playing,
            p4_schedule,
            p4_reel,
            p4_tabs,
            p4_trigger_btn,
            p4_toast,
            p4_live_sweep: GlassSweep::new(
                SweepOrigin::Top,
                [720.0, 0.0],
                SweepPalettePreset::GlacierCyan,
            ),
            p4_live_gather: GlassGather::new([1174.0, 708.0]),
            p4_live_playing: false,
            active_drag: ActiveDrag::None,
            palette_is_light: palette.is_light(),
            viewport_w: 1440.0,
            viewport_h: 900.0,
            p4_hero: RectF::new(48.0, 96.0, 1344.0, 756.0),
        };
        let default_layout = GalleryLayout::default();
        stage.apply_layout(&default_layout);
        stage
    }

    fn populate_pile_toasts(pile: &mut GlassToaster, palette: GlassPalette) {
        let w = pile.anchor_rect.w.max(200.0);
        pile.toasts.clear();
        pile.push(
            GlassToast::new(RectF::new(0.0, 0.0, w, 52.0), "Low frame budget", "", true)
                .with_kind(ToastKind::Warning),
        );
        pile.push(
            GlassToast::new(RectF::new(0.0, 0.0, w, 52.0), "Mip pyramid rebuilt", "", true)
                .with_kind(ToastKind::Info),
        );
        pile.push(
            GlassToast::new(RectF::new(0.0, 0.0, w, 52.0), "Preset exported", "Undo", true)
                .with_kind(ToastKind::Success)
                .with_description("21 glass optics saved")
                .with_avatar("LG", palette.accent_blue),
        );
    }

    fn populate_expanded_toasts(expanded: &mut GlassToaster) {
        let w = expanded.anchor_rect.w.max(200.0);
        expanded.toasts.clear();
        expanded.push(
            GlassToast::new(RectF::new(0.0, 0.0, w, 44.0), "Compiling SPIR-V…", "", true)
                .with_kind(ToastKind::Loading),
        );
        expanded.push(
            GlassToast::new(
                RectF::new(0.0, 0.0, w, 44.0),
                "Shader validation failed",
                "Retry",
                true,
            )
            .with_kind(ToastKind::Error),
        );
    }

    /// 响应式流式重排：按 [`GalleryLayout`] 原地更新 4 页全部 21 个组件的位置与尺寸，100% 保留用户交互状态！
    pub fn apply_layout(&mut self, layout: &GalleryLayout) {
        self.viewport_w = layout.viewport_w;
        self.viewport_h = layout.viewport_h;
        self.p4_hero = layout.p4.hero;

        // --- Page 1: Controls ---
        let p1 = &layout.p1;
        for (btn, &r) in self.tint_btns.iter_mut().zip(p1.tint_btns.iter()) {
            btn.rect = r;
        }
        for (btn, &r) in self.row2_btns.iter_mut().zip(p1.row2_btns.iter()) {
            btn.rect = r;
        }
        self.coh_l.rect = p1.coh_l;
        self.coh_r.rect = p1.coh_r;
        self.pulled.rect = p1.pulled;

        self.act_idle.rect = p1.act_idle;
        self.act_melt.rect = p1.act_melt;
        self.act_done.rect = p1.act_done;
        self.act_err.rect = p1.act_err;
        self.bg_h.rect = p1.bg_h;
        self.bg_v.rect = p1.bg_v;

        self.tabs_icons.rect = p1.tabs_icons;
        self.tabs_move.rect = p1.tabs_move;
        self.tabs_v.rect = p1.tabs_v;
        for (b, &r) in self.badges.iter_mut().zip(p1.badges.iter()) {
            b.rect = r;
        }

        self.slide_fill.rect = p1.slide_fill;
        self.slide_bare.rect = p1.slide_bare;
        self.slide_pend.rect = p1.slide_pend;
        self.slide_done.rect = p1.slide_done;
        for (cb, &orig) in self.checkboxes.iter_mut().zip(p1.checkbox_origins.iter()) {
            cb.origin = orig;
        }

        self.sl_labeled.rect = p1.sl_labeled;
        self.sl_held.rect = p1.sl_held;
        self.sl_range.rect = p1.sl_range;
        self.sw_off.rect = p1.sw_off;
        self.sw_mid.rect = p1.sw_mid;
        self.sw_labeled.rect = p1.sw_labeled;

        self.k_btn.rect = p1.k_btn;
        self.k_act.rect = p1.k_act;
        self.k_tabs.rect = p1.k_tabs;
        self.k_slider.rect = p1.k_slider;
        self.k_sw.rect = p1.k_sw;
        self.k_badge.rect = p1.k_badge;

        // --- Page 2: Overlays ---
        let p2 = &layout.p2;
        self.sel_open.trigger_rect = p2.sel_open;
        self.sel_closed.trigger_rect = p2.sel_closed;
        self.dropdown.trigger_rect = p2.dropdown;
        self.pop_closed.collapsed_rect = p2.pop_closed_rect;
        self.pop_closed.expanded_size = p2.pop_closed_exp;
        self.pop_open.collapsed_rect = p2.pop_open_rect;
        self.pop_open.expanded_size = p2.pop_open_exp;
        self.menu.trigger_rect = Some(p2.menu_trigger);
        self.menu.rect = p2.menu_panel;

        self.srch_idle.rect = p2.srch_idle;
        self.srch_active.rect = p2.srch_active;
        self.inp_adorn.rect = p2.inp_adorn;
        self.inp_typed.rect = p2.inp_typed;
        self.inp_err.rect = p2.inp_err;
        self.acc_pills.origin = p2.acc_pills_origin;
        self.acc_pills.width = p2.acc_pills_w;
        self.acc_tiles.origin = p2.acc_tiles_origin;
        self.acc_tiles.width = p2.acc_tiles_w;

        // --- Page 3: Surfaces ---
        let p3 = &layout.p3;
        self.card_weather.rect = p3.card_weather;
        self.card_activity.rect = p3.card_activity;
        self.card_batteries.rect = p3.card_batteries;
        self.dt_reel.rect = p3.dt_reel;
        self.time_reel.rect = p3.time_reel;

        self.toaster_pile.anchor_rect = p3.toaster_pile;
        for t in &mut self.toaster_pile.toasts {
            t.rect.w = p3.toaster_pile.w;
        }
        self.toaster_expanded.anchor_rect = p3.toaster_expanded;
        for t in &mut self.toaster_expanded.toasts {
            t.rect.w = p3.toaster_expanded.w;
        }
        self.dlg1.scrim_rect = p3.stage1;
        self.dlg1.modal_rect = p3.dlg1_modal;
        self.dlg2.scrim_rect = p3.stage2;
        self.dlg2.modal_rect = p3.dlg2_modal;
        self.carousel_h.rect = p3.carousel_h;
        self.carousel_v.rect = p3.carousel_v;

        // --- Page 4: Sweep & Gather ---
        let p4 = &layout.p4;
        self.p4_now_playing.rect = p4.now_playing;
        self.p4_schedule.rect = p4.schedule;
        self.p4_reel.rect = p4.reel;
        self.p4_tabs.rect = p4.tabs;
        self.p4_trigger_btn.rect = p4.trigger_btn;
        self.p4_toast.rect = p4.toast;
    }

    /// 是否正在进行按钮拉拽/标签拖拽/滑块或滚轮拖拽手势
    pub fn is_dragging(&self) -> bool {
        !matches!(self.active_drag, ActiveDrag::None)
    }

    /// 主题切换后同步各控件强调色与菜单单选态
    pub fn sync_palette(&mut self, palette: GlassPalette) {
        self.palette_is_light = palette.is_light();
        if let Some(save) = self.row2_btns.get_mut(2) {
            save.variant = ButtonVariant::Tinted {
                rgb: palette.accent_blue,
            };
        }
        self.checkboxes[2].color = Some(palette.accent_indigo);
        self.checkboxes[3].color = Some(palette.accent_orange);
        self.sl_labeled.accent_rgb = palette.accent_blue;
        self.sl_held.accent_rgb = palette.accent_orange;
        self.sl_range.accent_rgb = palette.accent_indigo;
        self.sw_labeled.color = Some(palette.accent_indigo);
        self.k_slider.accent_rgb = palette.accent_blue;
        self.p4_trigger_btn.variant = ButtonVariant::Tinted {
            rgb: palette.accent_blue,
        };
        for entry in &mut self.menu.entries {
            if let MenuEntry::Radio { label, selected } = entry {
                if label == "Light" {
                    *selected = palette.is_light();
                } else if label == "Dark" {
                    *selected = !palette.is_light();
                }
            }
        }
    }

    /// 根据启动参数（主题、`--anim-t`、`--sweep-origin`、`--gather`）初始化舞台状态，确保首帧与确定性截帧一致
    pub fn sync_initial_state(
        &mut self,
        palette: GlassPalette,
        anim_t: f32,
        sweep_origin: SweepOrigin,
        gather_mode: bool,
    ) {
        self.sync_palette(palette);
        let speeds = [(44.0f32, 0.0f32), (52.0, 18.0), (38.0, 36.0)];
        for (i, b) in self.badges.iter_mut().enumerate() {
            b.marquee_offset = anim_t * speeds[i].0 + speeds[i].1;
        }
        self.k_badge.marquee_offset = anim_t * 56.0;
        self.slide_fill.shimmer_phase = (anim_t * 0.8) % 1.0;

        let p4_sel = if gather_mode {
            2
        } else {
            match sweep_origin {
                SweepOrigin::Top => 0,
                SweepOrigin::Center => 1,
                _ => 3,
            }
        };
        self.p4_tabs.selected = p4_sel;
        self.p4_tabs.thumb_pos.snap(p4_sel as f32);
    }

    /// 触发 Page 4 实时 Pass 5 色波或 Page Gather 动画（含 v3.4.9–3.4.10 发波前 0.50s 整边 / 0.25s 中心环聚拢）
    pub fn trigger_page4_wave(&mut self, origin_px: Option<[f32; 2]>, sweep: &mut SweepControlRef<'_>) {
        self.p4_live_playing = true;
        if *sweep.gather_mode {
            let (tx, ty) = self.p4_toast.rect.center();
            let pt = origin_px.unwrap_or([tx, ty]);
            self.p4_live_gather.trigger(pt);
            *sweep.progress = 0.0;
        } else {
            let pt = origin_px.unwrap_or(match *sweep.origin {
                SweepOrigin::Top => [self.viewport_w * 0.5, 0.0],
                SweepOrigin::Bottom => [self.viewport_w * 0.5, self.viewport_h],
                SweepOrigin::Left => [0.0, self.viewport_h * 0.5],
                SweepOrigin::Right => [self.viewport_w, self.viewport_h * 0.5],
                SweepOrigin::Center => [self.viewport_w * 0.5, self.viewport_h * 0.5],
            });
            self.p4_live_sweep = GlassSweep::new(*sweep.origin, pt, *sweep.palette);
            self.p4_live_sweep.trigger_with_gather(*sweep.origin, pt);
            *sweep.progress = 0.0;
        }
    }

    /// 计算 `GlassDateReel` 命中的列号（0..col_count）
    fn hit_date_reel_col(reel: &GlassDateReel, x: f32, y: f32) -> Option<usize> {
        if !reel.rect.contains(x, y) || reel.columns.is_empty() {
            return None;
        }
        let col_count = reel.columns.len();
        let pad_x = if col_count >= 5 { 26.0 } else { 20.0 };
        let col_w = (reel.rect.w - pad_x * 2.0) / col_count as f32;
        let rel = ((x - (reel.rect.x + pad_x)) / col_w).floor() as isize;
        Some(rel.clamp(0, col_count as isize - 1) as usize)
    }

    fn tabs_hit_index(tabs: &GlassTabs, x: f32, y: f32) -> Option<usize> {
        if !tabs.rect.contains(x, y) || tabs.options.is_empty() {
            return None;
        }
        let n = tabs.options.len();
        let pad = 4.0;
        let idx = match tabs.orientation {
            Orientation::Horizontal => {
                let inner_w = (tabs.rect.w - pad * 2.0).max(16.0);
                let seg_w = inner_w / n as f32;
                ((x - (tabs.rect.x + pad)) / seg_w).floor() as isize
            }
            Orientation::Vertical => {
                let inner_h = (tabs.rect.h - pad * 2.0).max(16.0);
                let seg_h = inner_h / n as f32;
                ((y - (tabs.rect.y + pad)) / seg_h).floor() as isize
            }
        };
        Some(idx.clamp(0, n as isize - 1) as usize)
    }

    fn tabs_drag_value(tabs: &GlassTabs, x: f32, y: f32) -> f32 {
        let n = tabs.options.len().max(1);
        let pad = 4.0;
        match tabs.orientation {
            Orientation::Horizontal => {
                let inner_w = (tabs.rect.w - pad * 2.0).max(16.0);
                let seg_w = inner_w / n as f32;
                ((x - (tabs.rect.x + pad)) / seg_w - 0.5).clamp(0.0, (n - 1) as f32)
            }
            Orientation::Vertical => {
                let inner_h = (tabs.rect.h - pad * 2.0).max(16.0);
                let seg_h = inner_h / n as f32;
                ((y - (tabs.rect.y + pad)) / seg_h - 0.5).clamp(0.0, (n - 1) as f32)
            }
        }
    }

    fn slider_norm_from_x(sl: &GlassSlider, x: f32) -> f32 {
        let pad_l = if sl.start_icon.is_some() { 26.0 } else { 0.0 };
        let pad_r = if sl.end_icon.is_some() { 26.0 } else { 0.0 };
        let tx = sl.rect.x + pad_l;
        let tw = (sl.rect.w - pad_l - pad_r).max(40.0);
        ((x - tx) / tw).clamp(0.0, 1.0)
    }

    fn slide_progress_from_x(s: &GlassSlideToConfirm, x: f32) -> f32 {
        let pad = 4.0;
        let thumb_w = (s.rect.h * 1.48).min(s.rect.w * 0.34);
        let travel = (s.rect.w - thumb_w - pad * 2.0).max(1.0);
        ((x - (s.rect.x + pad + thumb_w * 0.5)) / travel).clamp(0.0, 1.0)
    }

    fn checkbox_hit_rect(cb: &GlassCheckbox) -> RectF {
        let b = cb.box_rect();
        let label_w = (cb.label.len() as f32 * 8.5 + 18.0).max(40.0);
        RectF::new(b.x - 4.0, b.y - 4.0, b.w + label_w + 8.0, b.h + 8.0)
    }

    fn button_group_hit_item(bg: &GlassButtonGroup, x: f32, y: f32) -> Option<usize> {
        if !bg.rect.contains(x, y) || bg.entries.is_empty() {
            return None;
        }
        let weights: Vec<f32> = bg
            .entries
            .iter()
            .map(|e| match e {
                ButtonGroupEntry::Separator => 0.14,
                ButtonGroupEntry::Text { .. } => 0.65,
                ButtonGroupEntry::Item { reveal_progress, .. } => 1.0 + 0.45 * reveal_progress,
            })
            .collect();
        let total_w: f32 = weights.iter().sum::<f32>().max(1.0);
        let mut cur = match bg.orientation {
            Orientation::Horizontal => bg.rect.x,
            Orientation::Vertical => bg.rect.y,
        };
        let span = match bg.orientation {
            Orientation::Horizontal => bg.rect.w,
            Orientation::Vertical => bg.rect.h,
        };
        for (i, (entry, &w)) in bg.entries.iter().zip(weights.iter()).enumerate() {
            let sz = span * (w / total_w);
            let hit = match bg.orientation {
                Orientation::Horizontal => x >= cur && x <= cur + sz,
                Orientation::Vertical => y >= cur && y <= cur + sz,
            };
            cur += sz;
            if hit && matches!(entry, ButtonGroupEntry::Item { disabled: false, .. }) {
                return Some(i);
            }
        }
        None
    }

    fn select_list_rect(sel: &GlassSelect) -> (RectF, f32) {
        let row_h = 34.0;
        let list_h = sel.options.len() as f32 * row_h + 12.0;
        let list_w = sel.trigger_rect.w.max(180.0);
        let rect = RectF::new(
            sel.trigger_rect.x,
            sel.trigger_rect.y + sel.trigger_rect.h + 11.0,
            list_w,
            list_h,
        );
        (rect, row_h)
    }

    fn dropdown_menu_rect(dd: &GlassDropdownMenu) -> (RectF, f32) {
        let row_h = 34.0;
        let menu_h = dd.items.len() as f32 * row_h + 14.0;
        let menu_w = dd.trigger_rect.w.max(210.0);
        let rect = match dd.opening {
            DropdownOpening::Stretch => RectF::new(
                dd.trigger_rect.x,
                dd.trigger_rect.y + dd.trigger_rect.h + 8.0,
                menu_w,
                menu_h,
            ),
            DropdownOpening::OverCenter { .. } => {
                let (tcx, tcy) = dd.trigger_rect.center();
                RectF::new(tcx - menu_w * 0.5, tcy - menu_h * 0.5, menu_w, menu_h)
            }
            DropdownOpening::OverEdge { .. } => {
                RectF::new(dd.trigger_rect.x, dd.trigger_rect.y, menu_w, menu_h)
            }
        };
        (rect, row_h)
    }

    fn popover_expanded_rect(pop: &GlassPopover) -> RectF {
        let (tcx, tcy) = pop.collapsed_rect.center();
        let (ew, eh) = pop.expanded_size;
        RectF::new(tcx - ew * 0.5, tcy - eh * 0.5, ew, eh)
    }

    fn menu_entry_rects(menu: &GlassMenu) -> Vec<(usize, RectF)> {
        let mut out = Vec::new();
        let mut cursor_y = menu.rect.y + 10.0;
        for (i, entry) in menu.entries.iter().enumerate() {
            let h = match entry {
                MenuEntry::Section(_) => 21.0,
                MenuEntry::Divider => 9.0,
                _ => 30.0,
            };
            out.push((
                i,
                RectF::new(menu.rect.x + 8.0, cursor_y + 1.0, menu.rect.w - 16.0, h - 2.0),
            ));
            cursor_y += h;
        }
        out
    }

    fn accordion_row_rects(acc: &GlassAccordion) -> (Vec<RectF>, Option<(RectF, RectF, RectF)>) {
        let has_open = acc.items.iter().any(|i| i.open || i.progress > 0.05);
        let nav_offset_x = if acc.variant == AccordionVariant::Pills && acc.show_pill_nav && has_open
        {
            42.0
        } else {
            0.0
        };
        let list_x = acc.origin.0 + nav_offset_x;
        let card_w = (acc.width - nav_offset_x).max(120.0);
        let collapsed_h = 38.0;
        let expanded_extra = 48.0;
        let mut cursor_y = acc.origin.1;
        let mut rects = Vec::with_capacity(acc.items.len());
        for (i, item) in acc.items.iter().enumerate() {
            let e = item.progress.clamp(0.0, 1.0);
            let prev_e = if i > 0 {
                acc.items[i - 1].progress.clamp(0.0, 1.0)
            } else {
                0.0
            };
            if i > 0 {
                cursor_y += match acc.variant {
                    AccordionVariant::Pills => 8.0,
                    AccordionVariant::Tiles => 2.0 + 8.0 * e.max(prev_e),
                };
            }
            let h = (collapsed_h + expanded_extra * e).max(collapsed_h * 0.90);
            rects.push(RectF::new(list_x, cursor_y, card_w, h));
            cursor_y += h;
        }
        let nav = if acc.variant == AccordionVariant::Pills && acc.show_pill_nav && has_open {
            let mid_y = (acc.origin.1 + cursor_y) * 0.5;
            let up = RectF::new(acc.origin.0, mid_y - 35.0, 30.0, 30.0);
            let down = RectF::new(acc.origin.0, mid_y + 5.0, 30.0, 30.0);
            let close = RectF::new(list_x + card_w - 28.0, acc.origin.1 - 32.0, 26.0, 26.0);
            Some((up, down, close))
        } else {
            None
        };
        (rects, nav)
    }

    pub fn on_pointer_move(&mut self, page: GalleryPage, x: f32, y: f32) -> StageUpdate {
        let mut upd = StageUpdate::default();

        // 1. 优先处理正在进行的真实拖拽手势
        match self.active_drag {
            ActiveDrag::PullButton { start_x, start_y } => {
                self.pulled_user_active = true;
                self.pulled.set_drag_delta(x - start_x, y - start_y);
                upd.dynamic_dirty = true;
                upd.needs_anim = true;
                return upd;
            }
            ActiveDrag::Tabs {
                id,
                start_x,
                start_y,
                dragged,
            } => {
                let moved_far = dragged || (x - start_x).hypot(y - start_y) > 4.0;
                if !moved_far {
                    return upd;
                }
                self.active_drag = ActiveDrag::Tabs {
                    id,
                    start_x,
                    start_y,
                    dragged: true,
                };
                let (tabs, is_dyn) = match id {
                    0 => (&mut self.tabs_icons, false),
                    1 => {
                        self.tabs_move_user = true;
                        (&mut self.tabs_move, true)
                    }
                    2 => (&mut self.tabs_v, false),
                    3 => {
                        self.k_tabs_user = true;
                        (&mut self.k_tabs, true)
                    }
                    _ => (&mut self.p4_tabs, false),
                };
                let val = Self::tabs_drag_value(tabs, x, y);
                tabs.thumb_pos.velocity = (val - tabs.thumb_pos.value) * 28.0;
                tabs.thumb_pos.value = val;
                tabs.thumb_pos.target = val;
                tabs.selected = (val.round() as usize).min(tabs.options.len().saturating_sub(1));
                tabs.press_spring.set_target(1.0);
                if is_dyn {
                    upd.dynamic_dirty = true;
                } else {
                    upd.static_dirty = true;
                }
                upd.needs_anim = true;
                return upd;
            }
            ActiveDrag::Slide { id } => {
                let (sl, is_dyn) = match id {
                    0 => (&mut self.slide_fill, true),
                    1 => {
                        self.slide_bare_user = true;
                        (&mut self.slide_bare, true)
                    }
                    2 => {
                        self.slide_pend_user = true;
                        (&mut self.slide_pend, true)
                    }
                    _ => (&mut self.slide_done, false),
                };
                let p = Self::slide_progress_from_x(sl, x);
                sl.set_progress(p, true);
                if is_dyn {
                    upd.dynamic_dirty = true;
                } else {
                    upd.static_dirty = true;
                }
                upd.needs_anim = true;
                return upd;
            }
            ActiveDrag::Slider { id } => {
                let (sl, is_dyn) = match id {
                    0 => (&mut self.sl_labeled, false),
                    1 => {
                        self.sl_held_user = true;
                        (&mut self.sl_held, true)
                    }
                    _ => {
                        self.k_slider_user = true;
                        (&mut self.k_slider, true)
                    }
                };
                let v = Self::slider_norm_from_x(sl, x);
                sl.set_value(v, 1.0 / 60.0);
                sl.set_pressed(true);
                if is_dyn {
                    upd.dynamic_dirty = true;
                } else {
                    upd.static_dirty = true;
                }
                upd.needs_anim = true;
                return upd;
            }
            ActiveDrag::RangeSlider { handle } => {
                let v = Self::slider_norm_from_x(&self.sl_range, x);
                if handle == 0 {
                    let hi = (self.sl_range.value - 0.06).max(0.0);
                    self.sl_range.range_start = Some(v.clamp(0.0, hi));
                    self.sl_range.pressed_start = true;
                } else {
                    let lo = (self.sl_range.range_start.unwrap_or(0.0) + 0.06).min(1.0);
                    self.sl_range.value = v.clamp(lo, 1.0);
                    self.sl_range.pressed_primary = true;
                }
                self.sl_range.press_spring.set_target(1.0);
                upd.static_dirty = true;
                upd.needs_anim = true;
                return upd;
            }
            ActiveDrag::DateReel {
                which,
                col,
                start_y,
                last_y,
                start_offset,
                ..
            } => {
                let dy_total = start_y - y;
                let dy_step = last_y - y;
                let row_px = 32.0;
                let new_off = start_offset + dy_total / row_px;
                let vel = (dy_step / row_px * 60.0).clamp(-26.0, 26.0);
                let moved = dy_total.abs() > 4.0;
                let reel = match which {
                    0 => &mut self.dt_reel,
                    1 => &mut self.time_reel,
                    _ => &mut self.p4_reel,
                };
                reel.set_column_offset(col, new_off);
                if let Some(v) = reel.velocities.get_mut(col) {
                    *v = 0.0;
                }
                self.active_drag = ActiveDrag::DateReel {
                    which,
                    col,
                    start_y,
                    last_y: y,
                    start_offset,
                    velocity_rows_s: vel,
                    moved,
                };
                if which == 2 {
                    upd.static_dirty = true;
                } else {
                    upd.dynamic_dirty = true;
                }
                upd.needs_anim = true;
                return upd;
            }
            ActiveDrag::Carousel {
                which,
                start_x,
                start_y,
                start_pos,
                moved,
                hit_slide,
            } => {
                let delta = if which == 0 { x - start_x } else { y - start_y };
                let now_moved = moved || delta.abs() > 4.0;
                if now_moved {
                    let car = if which == 0 {
                        &mut self.carousel_h
                    } else {
                        &mut self.carousel_v
                    };
                    car.drag_by_pixels(start_pos, delta);
                    self.active_drag = ActiveDrag::Carousel {
                        which,
                        start_x,
                        start_y,
                        start_pos,
                        moved: true,
                        hit_slide,
                    };
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                }
                return upd;
            }
            ActiveDrag::ButtonPress {
                id,
                start_x,
                start_y,
            } => {
                let dx = x - start_x;
                let dy = y - start_y;
                match id {
                    0..=4 => {
                        if let Some(b) = self.tint_btns.get_mut(id as usize) {
                            b.set_drag_delta(dx, dy);
                            upd.static_dirty = true;
                            upd.needs_anim = true;
                        }
                    }
                    5..=9 => {
                        if let Some(b) = self.row2_btns.get_mut((id - 5) as usize) {
                            b.set_drag_delta(dx, dy);
                            upd.static_dirty = true;
                            upd.needs_anim = true;
                        }
                    }
                    10 => {
                        self.coh_l.set_drag_delta(dx, dy);
                        upd.static_dirty = true;
                        upd.needs_anim = true;
                    }
                    11 => {
                        self.coh_r.set_drag_delta(dx, dy);
                        upd.static_dirty = true;
                        upd.needs_anim = true;
                    }
                    12 => {
                        self.k_btn_user = true;
                        self.k_btn.set_drag_delta(dx, dy);
                        upd.dynamic_dirty = true;
                        upd.needs_anim = true;
                    }
                    15 => {
                        self.p4_trigger_btn.set_drag_delta(dx, dy);
                        upd.static_dirty = true;
                        upd.needs_anim = true;
                    }
                    _ => {}
                }
                return upd;
            }
            ActiveDrag::None => {}
        }

        // 2. 悬停反馈（仅在悬停状态实际变化时标记脏区，避免多余静态重绘）
        match page {
            GalleryPage::Controls => {
                for b in &mut self.badges {
                    let h = b.rect.contains(x, y);
                    if b.hovered != h {
                        b.hovered = h;
                        upd.dynamic_dirty = true;
                    }
                }
                let kh = self.k_badge.rect.contains(x, y);
                if self.k_badge.hovered != kh {
                    self.k_badge.hovered = kh;
                    upd.dynamic_dirty = true;
                }
                for btn in self.tint_btns.iter_mut().chain(self.row2_btns.iter_mut()) {
                    let h = btn.rect.contains(x, y);
                    if btn.hovered != h {
                        btn.set_hovered(h);
                        upd.static_dirty = true;
                        upd.needs_anim = true;
                    }
                }
                for btn in [&mut self.coh_l, &mut self.coh_r] {
                    let h = btn.rect.contains(x, y);
                    if btn.hovered != h {
                        btn.set_hovered(h);
                        upd.static_dirty = true;
                        upd.needs_anim = true;
                    }
                }
            }
            GalleryPage::Overlays => {
                if self.sel_open.open {
                    let (lr, row_h) = Self::select_list_rect(&self.sel_open);
                    let next_h = if lr.contains(x, y) {
                        let idx = ((y - (lr.y + 6.0)) / row_h).floor() as isize;
                        if idx >= 0 && (idx as usize) < self.sel_open.options.len() {
                            Some(idx as usize)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if self.sel_open.hovered_option != next_h {
                        self.sel_open.hovered_option = next_h;
                        upd.dynamic_dirty = true;
                    }
                }
                if self.sel_closed.open {
                    let (lr, row_h) = Self::select_list_rect(&self.sel_closed);
                    let next_h = if lr.contains(x, y) {
                        let idx = ((y - (lr.y + 6.0)) / row_h).floor() as isize;
                        if idx >= 0 && (idx as usize) < self.sel_closed.options.len() {
                            Some(idx as usize)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if self.sel_closed.hovered_option != next_h {
                        self.sel_closed.hovered_option = next_h;
                        upd.static_dirty = true;
                    }
                }
                if self.dropdown.open {
                    let (mr, row_h) = Self::dropdown_menu_rect(&self.dropdown);
                    let next_h = if mr.contains(x, y) {
                        let idx = ((y - (mr.y + 7.0)) / row_h).floor() as isize;
                        if idx >= 0 && (idx as usize) < self.dropdown.items.len() {
                            Some(idx as usize)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if self.dropdown.hovered != next_h {
                        self.dropdown.hovered = next_h;
                        upd.static_dirty = true;
                    }
                }
                if self.menu.open {
                    let next_h = Self::menu_entry_rects(&self.menu)
                        .into_iter()
                        .find(|(_, r)| r.contains(x, y))
                        .map(|(i, _)| i)
                        .filter(|&i| {
                            !matches!(
                                self.menu.entries[i],
                                MenuEntry::Section(_) | MenuEntry::Divider
                            )
                        });
                    if self.menu.hovered_index != next_h {
                        self.menu.hovered_index = next_h;
                        upd.static_dirty = true;
                    }
                }
            }
            GalleryPage::Surfaces => {
                let over_cards = self.card_weather.rect.contains(x, y)
                    || self.card_activity.rect.contains(x, y)
                    || self.card_batteries.rect.contains(x, y);
                let target_boost = if over_cards { 2.0 } else { 1.0 };
                if (self.card_boost - target_boost).abs() > 0.05 {
                    self.card_boost = target_boost;
                    upd.dynamic_dirty = true;
                }
            }
            GalleryPage::Sweep => {
                let h = self.p4_trigger_btn.rect.contains(x, y);
                if self.p4_trigger_btn.hovered != h {
                    self.p4_trigger_btn.set_hovered(h);
                    upd.static_dirty = true;
                    upd.needs_anim = true;
                }
            }
        }
        upd
    }

    pub fn on_pointer_button(
        &mut self,
        page: GalleryPage,
        x: f32,
        y: f32,
        pressed: bool,
        palette: GlassPalette,
        sweep: &mut SweepControlRef<'_>,
    ) -> StageUpdate {
        let mut upd = StageUpdate::default();

        if !pressed {
            // 释放拖拽/按压态，令物理弹簧自然落定
            let drag = self.active_drag;
            self.active_drag = ActiveDrag::None;
            match drag {
                ActiveDrag::PullButton { .. } => {
                    self.pulled.set_pressed(false, None);
                    self.pulled.set_drag_delta(0.0, 0.0);
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                }
                ActiveDrag::Tabs { id, dragged, .. } => {
                    let (tabs, is_dyn) = match id {
                        0 => (&mut self.tabs_icons, false),
                        1 => (&mut self.tabs_move, true),
                        2 => (&mut self.tabs_v, false),
                        3 => (&mut self.k_tabs, true),
                        _ => (&mut self.p4_tabs, false),
                    };
                    let idx = if dragged {
                        let snapped = (tabs.thumb_pos.value.round() as usize)
                            .min(tabs.options.len().saturating_sub(1));
                        tabs.select(snapped);
                        snapped
                    } else {
                        tabs.selected
                    };
                    tabs.set_pressed(false);
                    if id == 4 {
                        self.apply_page4_tab(idx, sweep);
                        upd.dynamic_dirty = true;
                    }
                    if is_dyn {
                        upd.dynamic_dirty = true;
                    } else {
                        upd.static_dirty = true;
                    }
                    upd.needs_anim = true;
                }
                ActiveDrag::Slide { id } => {
                    let (sl, is_dyn) = match id {
                        0 => (&mut self.slide_fill, true),
                        1 => (&mut self.slide_bare, true),
                        2 => (&mut self.slide_pend, true),
                        _ => (&mut self.slide_done, false),
                    };
                    let p = sl.progress;
                    sl.set_progress(p, false);
                    if is_dyn {
                        upd.dynamic_dirty = true;
                    } else {
                        upd.static_dirty = true;
                    }
                    upd.needs_anim = true;
                }
                ActiveDrag::Slider { id } => {
                    let (sl, is_dyn) = match id {
                        0 => (&mut self.sl_labeled, false),
                        1 => (&mut self.sl_held, true),
                        _ => (&mut self.k_slider, true),
                    };
                    sl.set_pressed(false);
                    if is_dyn {
                        upd.dynamic_dirty = true;
                    } else {
                        upd.static_dirty = true;
                    }
                    upd.needs_anim = true;
                }
                ActiveDrag::RangeSlider { .. } => {
                    self.sl_range.pressed_primary = false;
                    self.sl_range.pressed_start = false;
                    self.sl_range.set_pressed(false);
                    upd.static_dirty = true;
                    upd.needs_anim = true;
                }
                ActiveDrag::DateReel {
                    which,
                    col,
                    start_y,
                    velocity_rows_s,
                    moved,
                    ..
                } => {
                    let reel = match which {
                        0 => &mut self.dt_reel,
                        1 => &mut self.time_reel,
                        _ => &mut self.p4_reel,
                    };
                    if moved {
                        if velocity_rows_s.abs() > 1.2 {
                            reel.flick_column(col, velocity_rows_s);
                        }
                    } else {
                        // 单击滚轮上半区 -1，下半区 +1
                        let cy = reel.rect.y + reel.rect.h * 0.5;
                        let step = if start_y < cy - 12.0 { -1 } else { 1 };
                        reel.step_column_by(col, step);
                    }
                    if which == 2 {
                        upd.static_dirty = true;
                    } else {
                        upd.dynamic_dirty = true;
                    }
                    upd.needs_anim = true;
                }
                ActiveDrag::Carousel {
                    which,
                    moved,
                    hit_slide,
                    ..
                } => {
                    let car = if which == 0 {
                        &mut self.carousel_h
                    } else {
                        &mut self.carousel_v
                    };
                    if moved {
                        car.end_drag();
                    } else if let Some(idx) = hit_slide {
                        car.select(idx);
                    }
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                }
                ActiveDrag::ButtonPress { id, .. } => {
                    self.release_pressed_button(id, &mut upd);
                }
                ActiveDrag::None => {}
            }
            return upd;
        }

        // --- 按下命中检测（按当前页面分派全部 21 组件） ---
        match page {
            GalleryPage::Controls => self.handle_p1_press(x, y, &mut upd),
            GalleryPage::Overlays => self.handle_p2_press(x, y, &mut upd),
            GalleryPage::Surfaces => self.handle_p3_press(x, y, palette, &mut upd),
            GalleryPage::Sweep => self.handle_p4_press(x, y, sweep, &mut upd),
        }
        upd
    }

    fn release_pressed_button(&mut self, id: u8, upd: &mut StageUpdate) {
        match id {
            0..=4 => {
                if let Some(b) = self.tint_btns.get_mut(id as usize) {
                    b.set_pressed(false, None);
                    b.set_drag_delta(0.0, 0.0);
                }
                upd.static_dirty = true;
            }
            5..=9 => {
                if let Some(b) = self.row2_btns.get_mut((id - 5) as usize) {
                    b.set_pressed(false, None);
                    b.set_drag_delta(0.0, 0.0);
                }
                upd.static_dirty = true;
            }
            10 => {
                self.coh_l.set_pressed(false, None);
                self.coh_l.set_drag_delta(0.0, 0.0);
                upd.static_dirty = true;
            }
            11 => {
                self.coh_r.set_pressed(false, None);
                self.coh_r.set_drag_delta(0.0, 0.0);
                upd.static_dirty = true;
            }
            12 => {
                self.k_btn.set_pressed(false, None);
                self.k_btn.set_drag_delta(0.0, 0.0);
                upd.dynamic_dirty = true;
            }
            13 => {
                self.bg_h.set_pressed_index(None);
                upd.static_dirty = true;
            }
            14 => {
                self.bg_v.set_pressed_index(None);
                upd.static_dirty = true;
            }
            15 => {
                self.p4_trigger_btn.set_pressed(false, None);
                self.p4_trigger_btn.set_drag_delta(0.0, 0.0);
                upd.static_dirty = true;
            }
            _ => {}
        }
        upd.needs_anim = true;
    }

    fn handle_p1_press(&mut self, x: f32, y: f32, upd: &mut StageUpdate) {
        // #1 GlassButton Tint 0..1（全部支持实时橡皮筋拖拽与弹簧回弹）
        for (i, btn) in self.tint_btns.iter_mut().enumerate() {
            if btn.rect.contains(x, y) {
                btn.set_pressed(true, Some((x, y)));
                self.active_drag = ActiveDrag::ButtonPress {
                    id: i as u8,
                    start_x: x,
                    start_y: y,
                };
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some(format!("Pressed {} (drag to pull)", btn.label));
                return;
            }
        }
        // #1 Row 2 Buttons（全部支持实时橡皮筋拖拽与弹簧回弹）
        for (i, btn) in self.row2_btns.iter_mut().enumerate() {
            if btn.rect.contains(x, y) {
                btn.set_pressed(true, Some((x, y)));
                self.active_drag = ActiveDrag::ButtonPress {
                    id: 5 + i as u8,
                    start_x: x,
                    start_y: y,
                };
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some(format!("Pressed {} (drag to pull)", btn.label));
                return;
            }
        }
        // #1 Cohesion pair（拖拽实时拉扯/拉断液桥并按 0.07 传导按压光晕）
        if self.coh_l.rect.contains(x, y) {
            self.coh_l.set_pressed(true, Some((x, y)));
            self.coh_r.set_pressed(false, None);
            self.active_drag = ActiveDrag::ButtonPress {
                id: 10,
                start_x: x,
                start_y: y,
            };
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Cohesion Copy → Drag to stretch bridge".into());
            return;
        }
        if self.coh_r.rect.contains(x, y) {
            self.coh_r.set_pressed(true, Some((x, y)));
            self.coh_l.set_pressed(false, None);
            self.active_drag = ActiveDrag::ButtonPress {
                id: 11,
                start_x: x,
                start_y: y,
            };
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Cohesion Paste → Drag to stretch bridge".into());
            return;
        }
        // #1 Pull rubber-band button
        if self.pulled.rect.inset(-16.0, -12.0).contains(x, y) {
            self.pulled_user_active = true;
            self.pulled.set_pressed(true, Some((x, y)));
            self.active_drag = ActiveDrag::PullButton {
                start_x: x,
                start_y: y,
            };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Dragging Pull (rubber-band)".into());
            return;
        }

        // #2 GlassActionButton × 4
        if self.act_idle.rect.contains(x, y) {
            if matches!(self.act_idle.phase, ActionPhase::Idle | ActionPhase::Error { .. }) {
                self.act_idle.trigger();
            } else {
                self.act_idle.reset();
            }
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("ActionButton: Triggered".into());
            return;
        }
        if self.act_melt.rect.inset(-10.0, -4.0).contains(x, y) {
            self.act_melt_user = true;
            self.act_melt.trigger();
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("ActionButton: Melting → Pending".into());
            return;
        }
        if self.act_done.rect.contains(x, y) {
            self.act_done.reset();
            self.act_done.trigger();
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("ActionButton: Re-running".into());
            return;
        }
        if self.act_err.rect.inset(-16.0, -4.0).contains(x, y) {
            if matches!(self.act_err.phase, ActionPhase::Error { .. }) {
                self.act_err.trigger();
                upd.feedback = Some("ActionButton: Retrying…".into());
            } else {
                self.act_err.fail();
                upd.feedback = Some("ActionButton: Error split".into());
            }
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }

        // #3 GlassButtonGroup Horizontal & Vertical
        if let Some(idx) = Self::button_group_hit_item(&self.bg_h, x, y) {
            self.bg_h.set_pressed_index(Some(idx));
            if let Some(ButtonGroupEntry::Item {
                label,
                reveal_label,
                reveal_open,
                ..
            }) = self.bg_h.entries.get_mut(idx)
            {
                if reveal_label.is_some() {
                    *reveal_open = !*reveal_open;
                }
                upd.feedback = Some(format!("ButtonGroup: {label}"));
            }
            self.active_drag = ActiveDrag::ButtonPress {
                id: 13,
                start_x: x,
                start_y: y,
            };
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }
        if let Some(idx) = Self::button_group_hit_item(&self.bg_v, x, y) {
            self.bg_v.set_pressed_index(Some(idx));
            if let Some(ButtonGroupEntry::Item { label, .. }) = self.bg_v.entries.get(idx) {
                upd.feedback = Some(format!("Vertical Group: {label}"));
            }
            self.active_drag = ActiveDrag::ButtonPress {
                id: 14,
                start_x: x,
                start_y: y,
            };
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }

        // #4 GlassTabs (Icons, Mid-travel, Vertical) + #22 GlassCounter live readout
        if let Some(idx) = Self::tabs_hit_index(&self.tabs_icons, x, y) {
            self.tabs_icons.select(idx);
            self.tabs_icons.set_pressed(true);
            let hz = [60, 120, 240][idx.min(2)];
            self.p1_tabs_counter.set_value(hz);
            self.active_drag = ActiveDrag::Tabs {
                id: 0,
                start_x: x,
                start_y: y,
                dragged: false,
            };
            upd.static_dirty = true;
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Tabs: {} ({hz} Hz)", self.tabs_icons.options[idx].label));
            return;
        }
        if let Some(idx) = Self::tabs_hit_index(&self.tabs_move, x, y) {
            self.tabs_move_user = true;
            self.tabs_move.select(idx);
            self.tabs_move.set_pressed(true);
            let hz = [90, 144, 240][idx.min(2)];
            self.p1_tabs_counter.set_value(hz);
            self.active_drag = ActiveDrag::Tabs {
                id: 1,
                start_x: x,
                start_y: y,
                dragged: false,
            };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Tabs: {} ({hz} Hz)", self.tabs_move.options[idx].label));
            return;
        }
        if let Some(idx) = Self::tabs_hit_index(&self.tabs_v, x, y) {
            self.tabs_v.select(idx);
            self.tabs_v.set_pressed(true);
            let hz = [24, 168, 365][idx.min(2)];
            self.p1_tabs_counter.set_value(hz);
            self.active_drag = ActiveDrag::Tabs {
                id: 2,
                start_x: x,
                start_y: y,
                dragged: false,
            };
            upd.static_dirty = true;
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Vertical Tabs: {} ({hz} Hz)", self.tabs_v.options[idx].label));
            return;
        }

        // #5 GlassBadge (click toggles pause/resume marquee)
        for (i, b) in self.badges.iter_mut().enumerate() {
            if b.rect.contains(x, y) {
                self.badge_paused[i] = !self.badge_paused[i];
                upd.dynamic_dirty = true;
                upd.feedback = Some(format!(
                    "Badge {}: {}",
                    b.text,
                    if self.badge_paused[i] { "Paused" } else { "Scrolling" }
                ));
                return;
            }
        }

        // #6 GlassSlideToConfirm × 4
        if self.slide_fill.rect.contains(x, y) {
            if self.slide_fill.confirmed || matches!(self.slide_fill.phase, SlidePhase::Pending(_)) {
                self.slide_fill.confirmed = false;
                self.slide_fill.phase = SlidePhase::Idle;
                self.slide_fill.set_progress(0.0, false);
            } else {
                let p = Self::slide_progress_from_x(&self.slide_fill, x);
                self.slide_fill.set_progress(p, true);
                self.active_drag = ActiveDrag::Slide { id: 0 };
            }
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Drag SlideToConfirm".into());
            return;
        }
        if self.slide_bare.rect.contains(x, y) {
            self.slide_bare_user = true;
            if self.slide_bare.confirmed || matches!(self.slide_bare.phase, SlidePhase::Pending(_)) {
                self.slide_bare.confirmed = false;
                self.slide_bare.phase = SlidePhase::Idle;
                self.slide_bare.set_progress(0.0, false);
            } else {
                let p = Self::slide_progress_from_x(&self.slide_bare, x);
                self.slide_bare.set_progress(p, true);
                self.active_drag = ActiveDrag::Slide { id: 1 };
            }
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Drag Bare+Mirror Slider".into());
            return;
        }
        if self.slide_pend.rect.contains(x, y) {
            self.slide_pend_user = true;
            if matches!(self.slide_pend.phase, SlidePhase::Pending(_)) {
                self.slide_pend.confirmed = true;
                self.slide_pend.phase = SlidePhase::Success(0.0);
                self.slide_pend.progress = 1.0;
                upd.feedback = Some("SlideToConfirm: Completed!".into());
            } else {
                self.slide_pend.set_pending(0.0);
                upd.feedback = Some("SlideToConfirm: Pending…".into());
            }
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            return;
        }
        if self.slide_done.rect.contains(x, y) {
            if self.slide_done.confirmed {
                self.slide_done.confirmed = false;
                self.slide_done.phase = SlidePhase::Idle;
                self.slide_done.set_progress(0.0, false);
                self.active_drag = ActiveDrag::Slide { id: 3 };
                upd.feedback = Some("SlideToConfirm: Reset".into());
            } else {
                let p = Self::slide_progress_from_x(&self.slide_done, x);
                self.slide_done.set_progress(p, true);
                self.active_drag = ActiveDrag::Slide { id: 3 };
            }
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }

        // #10 GlassCheckbox × 4
        for cb in &mut self.checkboxes {
            if Self::checkbox_hit_rect(cb).contains(x, y) {
                cb.toggle();
                cb.press_spring.snap(0.85);
                cb.set_pressed(false);
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some(format!(
                    "Checkbox {}: {}",
                    cb.label,
                    if cb.checked { "Checked" } else { "Unchecked" }
                ));
                return;
            }
        }

        // #8 GlassSlider & RangeSlider
        if self.sl_labeled.rect.inset(-4.0, -8.0).contains(x, y) {
            let v = Self::slider_norm_from_x(&self.sl_labeled, x);
            self.sl_labeled.set_value(v, 1.0 / 60.0);
            self.sl_labeled.set_pressed(true);
            self.active_drag = ActiveDrag::Slider { id: 0 };
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Brightness: {:.0}%", v * 100.0));
            return;
        }
        if self.sl_held.rect.inset(-4.0, -6.0).contains(x, y) {
            self.sl_held_user = true;
            let v = Self::slider_norm_from_x(&self.sl_held, x);
            self.sl_held.set_value(v, 1.0 / 60.0);
            self.sl_held.set_pressed(true);
            self.active_drag = ActiveDrag::Slider { id: 1 };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Slider: {:.0}%", v * 100.0));
            return;
        }
        if self.sl_range.rect.inset(-4.0, -6.0).contains(x, y) {
            let v = Self::slider_norm_from_x(&self.sl_range, x);
            let start = self.sl_range.range_start.unwrap_or(0.2);
            let end = self.sl_range.value;
            let handle = if (v - start).abs() <= (v - end).abs() { 0 } else { 1 };
            if handle == 0 {
                self.sl_range.range_start = Some(v.clamp(0.0, (end - 0.06).max(0.0)));
                self.sl_range.pressed_start = true;
            } else {
                self.sl_range.value = v.clamp((start + 0.06).min(1.0), 1.0);
                self.sl_range.pressed_primary = true;
            }
            self.sl_range.press_spring.set_target(1.0);
            self.active_drag = ActiveDrag::RangeSlider { handle };
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!(
                "Range: {:.0}%–{:.0}%",
                self.sl_range.range_start.unwrap_or(0.0) * 100.0,
                self.sl_range.value * 100.0
            ));
            return;
        }

        // #9 GlassSwitch × 3
        if self.sw_off.rect.inset(-4.0, -4.0).contains(x, y) {
            self.sw_off.toggle();
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Switch: {}", if self.sw_off.on { "ON" } else { "OFF" }));
            return;
        }
        if self.sw_mid.rect.inset(-4.0, -4.0).contains(x, y) {
            self.sw_mid_user = true;
            self.sw_mid.toggle();
            self.sw_mid.set_pressed(false);
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Lens Switch: {}", if self.sw_mid.on { "ON" } else { "OFF" }));
            return;
        }
        if RectF::new(self.sw_labeled.rect.x, self.sw_labeled.rect.y, 210.0, 36.0).contains(x, y) {
            self.sw_labeled.toggle();
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!(
                "RGB Dispersion: {}",
                if self.sw_labeled.on { "ON" } else { "OFF" }
            ));
            return;
        }

        // Bottom Calibration Bench widgets
        if self.k_btn.rect.contains(x, y) {
            self.k_btn_user = true;
            self.k_btn.set_pressed(true, Some((x, y)));
            self.active_drag = ActiveDrag::ButtonPress {
                id: 12,
                start_x: x,
                start_y: y,
            };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Pressed Crystal XL (drag to pull)".into());
            return;
        }
        if self.k_act.rect.contains(x, y) {
            self.k_act_user = true;
            self.k_act.trigger();
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Bench Deploy triggered".into());
            return;
        }
        if let Some(idx) = Self::tabs_hit_index(&self.k_tabs, x, y) {
            self.k_tabs_user = true;
            self.k_tabs.select(idx);
            self.k_tabs.set_pressed(true);
            self.active_drag = ActiveDrag::Tabs {
                id: 3,
                start_x: x,
                start_y: y,
                dragged: false,
            };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Optical Tabs: {}", self.k_tabs.options[idx].label));
            return;
        }
        if self.k_slider.rect.inset(-4.0, -6.0).contains(x, y) {
            self.k_slider_user = true;
            let v = Self::slider_norm_from_x(&self.k_slider, x);
            self.k_slider.set_value(v, 1.0 / 60.0);
            self.k_slider.set_pressed(true);
            self.active_drag = ActiveDrag::Slider { id: 2 };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Bench Slider: {:.0}%", v * 100.0));
            return;
        }
        if self.k_sw.rect.inset(-4.0, -4.0).contains(x, y) {
            self.k_sw_user = true;
            self.k_sw.toggle();
            self.k_sw.set_pressed(false);
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Bench Switch: {}", if self.k_sw.on { "ON" } else { "OFF" }));
            return;
        }
        if self.k_badge.rect.contains(x, y) {
            self.badge_paused[3] = !self.badge_paused[3];
            upd.dynamic_dirty = true;
            upd.feedback = Some(if self.badge_paused[3] {
                "Badge Paused".into()
            } else {
                "Badge Scrolling".into()
            });
        }
    }

    fn handle_p2_press(&mut self, x: f32, y: f32, upd: &mut StageUpdate) {
        // #11 GlassSelect (open)
        if self.sel_open.trigger_rect.contains(x, y) {
            self.sel_open_user = true;
            self.sel_open.set_open(!self.sel_open.open);
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!(
                "Select: {}",
                if self.sel_open.open { "Open" } else { "Closed" }
            ));
            return;
        }
        if self.sel_open.open {
            let (lr, row_h) = Self::select_list_rect(&self.sel_open);
            if lr.contains(x, y) {
                let idx = ((y - (lr.y + 6.0)) / row_h).floor() as isize;
                if idx >= 0 && (idx as usize) < self.sel_open.options.len() {
                    let i = idx as usize;
                    if !self.sel_open.options[i].disabled {
                        self.sel_open_user = true;
                        self.sel_open.selected = Some(i);
                        self.sel_open.set_open(false);
                        upd.dynamic_dirty = true;
                        upd.needs_anim = true;
                        upd.feedback = Some(format!("Selected: {}", self.sel_open.options[i].label));
                        return;
                    }
                }
            }
        }
        // #11 GlassSelect (closed)
        if self.sel_closed.trigger_rect.contains(x, y) {
            self.sel_closed.set_open(!self.sel_closed.open);
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }
        if self.sel_closed.open {
            let (lr, row_h) = Self::select_list_rect(&self.sel_closed);
            if lr.contains(x, y) {
                let idx = ((y - (lr.y + 6.0)) / row_h).floor() as isize;
                if idx >= 0 && (idx as usize) < self.sel_closed.options.len() {
                    let i = idx as usize;
                    if !self.sel_closed.options[i].disabled {
                        self.sel_closed.selected = Some(i);
                        self.sel_closed.set_open(false);
                        upd.static_dirty = true;
                        upd.needs_anim = true;
                        upd.feedback = Some(format!("Tempo: {}", self.sel_closed.options[i].label));
                        return;
                    }
                }
            }
        }

        // #12 GlassDropdownMenu
        if self.dropdown.open {
            let (mr, row_h) = Self::dropdown_menu_rect(&self.dropdown);
            if mr.contains(x, y) {
                let idx = ((y - (mr.y + 7.0)) / row_h).floor() as isize;
                if idx >= 0 && (idx as usize) < self.dropdown.items.len() {
                    let i = idx as usize;
                    if !self.dropdown.items[i].disabled {
                        let lbl = self.dropdown.items[i].label.clone();
                        self.dropdown.set_open(false);
                        upd.static_dirty = true;
                        upd.needs_anim = true;
                        upd.feedback = Some(format!("Action: {lbl}"));
                        return;
                    }
                }
            }
        } else if self.dropdown.trigger_rect.contains(x, y) {
            self.dropdown.set_open(true);
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Dropdown opened".into());
            return;
        }

        // #13 GlassPopover (closed & open)
        if self.pop_closed.open {
            let er = Self::popover_expanded_rect(&self.pop_closed);
            if er.contains(x, y) {
                self.pop_closed.set_open(false);
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some("Popover closed".into());
                return;
            }
        } else if self.pop_closed.collapsed_rect.contains(x, y) {
            self.pop_closed.set_open(true);
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Popover morphed open".into());
            return;
        }

        if self.pop_open.open {
            let er = Self::popover_expanded_rect(&self.pop_open);
            if er.contains(x, y) {
                let close_r = RectF::new(er.x + er.w - 40.0, er.y + 8.0, 32.0, 32.0);
                let action_top = er.y + 76.0;
                if close_r.contains(x, y) || y >= action_top {
                    let msg = if y >= action_top + 36.0 {
                        "Popover: Applied preset"
                    } else {
                        "Popover: Cancelled"
                    };
                    self.pop_open.set_open(false);
                    upd.static_dirty = true;
                    upd.needs_anim = true;
                    upd.feedback = Some(msg.into());
                    return;
                }
            }
        } else if self.pop_open.collapsed_rect.contains(x, y) {
            self.pop_open.set_open(true);
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Inspect popover opened".into());
            return;
        }

        // #14 GlassMenu (trigger, entries, floating submenu)
        if let Some(tr) = self.menu.trigger_rect {
            if tr.contains(x, y) {
                self.menu.set_open(!self.menu.open);
                upd.static_dirty = true;
                upd.needs_anim = true;
                return;
            }
        }
        if self.menu.open {
            // Check open floating submenu to the right of menu
            let sub_x = self.menu.rect.x + self.menu.rect.w + 8.0;
            for (idx, r) in Self::menu_entry_rects(&self.menu) {
                if let MenuEntry::Submenu {
                    items, open: true, ..
                } = &self.menu.entries[idx]
                {
                    let sub_h = items.len() as f32 * 28.0 + 12.0;
                    let sub_rect = RectF::new(sub_x, r.y - 6.0, 128.0, sub_h);
                    if sub_rect.contains(x, y) {
                        let si = ((y - (sub_rect.y + 6.0)) / 28.0).floor() as isize;
                        if si >= 0 && (si as usize) < items.len() {
                            upd.feedback = Some(format!("Preset: {}", items[si as usize]));
                            upd.static_dirty = true;
                            return;
                        }
                    }
                }
            }
            for (idx, r) in Self::menu_entry_rects(&self.menu) {
                if r.contains(x, y) {
                    match &mut self.menu.entries[idx] {
                        MenuEntry::Checkbox { label, checked } => {
                            *checked = !*checked;
                            upd.feedback = Some(format!(
                                "{label}: {}",
                                if *checked { "ON" } else { "OFF" }
                            ));
                            upd.static_dirty = true;
                            return;
                        }
                        MenuEntry::Radio { label, .. } => {
                            let is_light = label == "Light";
                            for e in &mut self.menu.entries {
                                if let MenuEntry::Radio { label: rl, selected } = e {
                                    *selected = (rl == "Light") == is_light;
                                }
                            }
                            upd.toggle_theme = Some(if is_light {
                                GlassThemeMode::Light
                            } else {
                                GlassThemeMode::Dark
                            });
                            upd.static_dirty = true;
                            upd.feedback = Some(format!(
                                "Theme: {}",
                                if is_light { "Light" } else { "Dark" }
                            ));
                            return;
                        }
                        MenuEntry::Submenu { open, .. } => {
                            *open = !*open;
                            upd.static_dirty = true;
                            return;
                        }
                        MenuEntry::Destructive { .. } => {
                            self.menu.set_open(false);
                            upd.static_dirty = true;
                            upd.needs_anim = true;
                            upd.feedback = Some("Menu: Reset All".into());
                            return;
                        }
                        _ => {}
                    }
                }
            }
        }

        // #15 GlassSearch (idle droplets + active search)
        if self.srch_idle.rect.contains(x, y) {
            if self.srch_idle.query.is_empty() {
                // Click on trailing 4 droplet layer icons on the right half
                let drop_zone_x = self.srch_idle.rect.x + self.srch_idle.rect.w - 154.0;
                if x >= drop_zone_x && !self.srch_idle.layers.is_empty() {
                    let idx = (((x - drop_zone_x) / 38.0).floor() as usize)
                        .min(self.srch_idle.layers.len() - 1);
                    self.srch_idle.active_layer = if self.srch_idle.active_layer == Some(idx) {
                        None
                    } else {
                        Some(idx)
                    };
                    upd.feedback = Some(format!(
                        "Search Layer: {}",
                        self.srch_idle.layers[idx].label
                    ));
                } else {
                    self.srch_idle.set_query("glass");
                    upd.feedback = Some("Search: typed \"glass\"".into());
                }
            } else {
                self.srch_idle.set_query("");
                upd.feedback = Some("Search: cleared (droplets bud)".into());
            }
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            return;
        }
        if self.srch_active.rect.contains(x, y) {
            if x > self.srch_active.rect.x + self.srch_active.rect.w - 42.0 {
                if self.srch_active.query.is_empty() {
                    self.srch_active.set_query("liq");
                } else {
                    self.srch_active.set_query("");
                }
            } else {
                let next = match self.srch_active.active_layer {
                    None => Some(0),
                    Some(i) if i + 1 < self.srch_active.layers.len() => Some(i + 1),
                    _ => None,
                };
                self.srch_active.active_layer = next;
            }
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }

        // #16 GlassInput × 3
        if self.inp_adorn.rect.contains(x, y) {
            self.inp_adorn.focused = !self.inp_adorn.focused;
            self.inp_typed.focused = false;
            self.inp_err.focused = false;
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }
        let clear_drop_r = RectF::new(
            self.inp_typed.rect.x + self.inp_typed.rect.w - 38.0,
            self.inp_typed.rect.y,
            56.0,
            self.inp_typed.rect.h,
        );
        if clear_drop_r.contains(x, y) && !self.inp_typed.value.is_empty() {
            self.inp_typed.set_value("");
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Email cleared".into());
            return;
        }
        if self.inp_typed.rect.contains(x, y) {
            if self.inp_typed.value.is_empty() {
                self.inp_typed.set_value("hello@liquidglass.dev");
            }
            self.inp_typed.focused = true;
            self.inp_adorn.focused = false;
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }
        if self.inp_err.rect.inset(-6.0, -4.0).contains(x, y) {
            self.inp_err_user = true;
            if self.inp_err.invalid {
                self.inp_err
                    .trigger_invalid_shake(Some("Token must begin with lg_live_".into()));
                upd.feedback = Some("Input error shake triggered!".into());
            } else {
                self.inp_err.invalid = true;
                self.inp_err
                    .trigger_invalid_shake(Some("Token must begin with lg_live_".into()));
            }
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            return;
        }

        // #18 GlassAccordion (Pills + Nav Discs & Bouncing Tiles)
        let (pill_rects, pill_nav) = Self::accordion_row_rects(&self.acc_pills);
        if let Some((up_r, down_r, close_r)) = pill_nav {
            let cur = self.acc_pills.items.iter().position(|i| i.open).unwrap_or(0);
            let n = self.acc_pills.items.len();
            if up_r.contains(x, y) && n > 0 {
                self.acc_pills.toggle((cur + n - 1) % n);
                upd.static_dirty = true;
                upd.needs_anim = true;
                return;
            }
            if down_r.contains(x, y) && n > 0 {
                self.acc_pills.toggle((cur + 1) % n);
                upd.static_dirty = true;
                upd.needs_anim = true;
                return;
            }
            if close_r.contains(x, y) {
                for it in &mut self.acc_pills.items {
                    it.open = false;
                    it.spring.set_target(0.0);
                }
                upd.static_dirty = true;
                upd.needs_anim = true;
                return;
            }
        }
        for (i, r) in pill_rects.iter().enumerate() {
            if r.contains(x, y) {
                self.acc_pills.toggle(i);
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some(format!("Accordion Pill: {}", self.acc_pills.items[i].title));
                return;
            }
        }

        let (tile_rects, _) = Self::accordion_row_rects(&self.acc_tiles);
        for (i, r) in tile_rects.iter().enumerate() {
            if r.contains(x, y) {
                self.acc_tiles.toggle(i);
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some(format!("Accordion Tile: {}", self.acc_tiles.items[i].title));
                return;
            }
        }
    }

    fn handle_p3_press(&mut self, x: f32, y: f32, palette: GlassPalette, upd: &mut StageUpdate) {
        // #20 GlassDateReel (5-wheel DateTime & 3-wheel Time)
        if let Some(col) = Self::hit_date_reel_col(&self.dt_reel, x, y) {
            let start_offset = self.dt_reel.offsets.get(col).copied().unwrap_or(0.0);
            self.active_drag = ActiveDrag::DateReel {
                which: 0,
                col,
                start_y: y,
                last_y: y,
                start_offset,
                velocity_rows_s: 0.0,
                moved: false,
            };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            return;
        }
        if let Some(col) = Self::hit_date_reel_col(&self.time_reel, x, y) {
            let start_offset = self.time_reel.offsets.get(col).copied().unwrap_or(0.0);
            self.active_drag = ActiveDrag::DateReel {
                which: 1,
                col,
                start_y: y,
                last_y: y,
                start_offset,
                velocity_rows_s: 0.0,
                moved: false,
            };
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            return;
        }

        // #19 GlassToaster (Collapsed pile & Expanded center)
        let pile_hit = RectF::new(
            self.toaster_pile.anchor_rect.x,
            self.toaster_pile.anchor_rect.y,
            self.toaster_pile.anchor_rect.w,
            104.0,
        );
        if pile_hit.contains(x, y) {
            // Rotate top toast or toggle expand
            if self.toaster_pile.toasts.len() > 1 {
                let top = self.toaster_pile.toasts.remove(0);
                self.toaster_pile.toasts.push(top);
            }
            upd.static_dirty = true;
            upd.feedback = Some("Toaster Pile: Cycled front notification".into());
            return;
        }

        let exp_ar = self.toaster_expanded.anchor_rect;
        let clear_r = RectF::new(exp_ar.x + exp_ar.w - 56.0, exp_ar.y, 56.0, 24.0);
        let less_r = RectF::new(clear_r.x - 82.0, exp_ar.y, 76.0, 24.0);
        let exp_hit = RectF::new(exp_ar.x, exp_ar.y, exp_ar.w, 140.0);
        if clear_r.contains(x, y) {
            if self.toaster_expanded.toasts.is_empty() {
                Self::populate_expanded_toasts(&mut self.toaster_expanded);
                upd.feedback = Some("Notifications restored".into());
            } else {
                self.toaster_expanded.toasts.clear();
                upd.feedback = Some("Notifications cleared (click again to restore)".into());
            }
            upd.static_dirty = true;
            return;
        }
        if less_r.contains(x, y) {
            let next = !self.toaster_expanded.expanded;
            self.toaster_expanded.set_expanded(next);
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }
        if exp_hit.contains(x, y) {
            if self.toaster_expanded.toasts.is_empty() {
                Self::populate_expanded_toasts(&mut self.toaster_expanded);
                self.toaster_expanded.set_expanded(true);
            } else if !self.toaster_expanded.expanded {
                self.toaster_expanded.set_expanded(true);
            } else {
                // Click on Retry/Toast toggles Loading <-> Success
                let first = &mut self.toaster_expanded.toasts[0];
                first.kind = match first.kind {
                    ToastKind::Error => ToastKind::Success,
                    _ => ToastKind::Error,
                };
                first.message = if first.kind == ToastKind::Success {
                    "Shader validation passed".into()
                } else {
                    "Shader validation failed".into()
                };
            }
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }

        // #17 GlassDialog 1 (Form + Don't ask again + Cancel/Save)
        if self.dlg1.open {
            let r = self.dlg1.modal_rect;
            let cb_rect = RectF::new(r.x + 18.0, r.y + 196.0, 170.0, 28.0);
            let btn_y = r.y + r.h - 52.0;
            if cb_rect.contains(x, y) {
                if let Some(checked) = self.dlg1.dont_ask_again.as_mut() {
                    *checked = !*checked;
                    upd.static_dirty = true;
                    upd.feedback = Some(format!(
                        "Don't ask again: {}",
                        if *checked { "Checked" } else { "Unchecked" }
                    ));
                    return;
                }
            }
            if y >= btn_y && y <= r.y + r.h && x >= r.x && x <= r.x + r.w {
                let is_confirm = x >= r.x + r.w * 0.5;
                self.dlg1.set_open(false);
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some(if is_confirm {
                    "Dialog: Preset Saved (click stage to reopen)".into()
                } else {
                    "Dialog: Cancelled (click stage to reopen)".into()
                });
                return;
            }
        } else if self.dlg1.scrim_rect.contains(x, y) {
            self.dlg1.set_open(true);
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Dialog 1 reopened (center-scale spring)".into());
            return;
        }

        // #17 GlassDialog 2 (3-Button Vertical Stack)
        if self.dlg2.open {
            let r = self.dlg2.modal_rect;
            let btn_top = r.y + r.h - 130.0;
            if y >= btn_top && y <= r.y + r.h && x >= r.x && x <= r.x + r.w {
                self.dlg2.set_open(false);
                upd.static_dirty = true;
                upd.needs_anim = true;
                upd.feedback = Some("Alert dismissed (click stage to reopen)".into());
                return;
            }
        } else if self.dlg2.scrim_rect.contains(x, y) {
            self.dlg2.set_open(true);
            upd.static_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Dialog 2 reopened (center-scale spring)".into());
            return;
        }

        // #23 GlassCarousel (Horizontal & Vertical)
        for (which, name) in [(0u8, "Horizontal Carousel"), (1u8, "Vertical Carousel")] {
            let hit = if which == 0 {
                self.carousel_h.hit_test(x, y)
            } else {
                self.carousel_v.hit_test(x, y)
            };
            if let Some(hit) = hit {
                let car = if which == 0 {
                    &mut self.carousel_h
                } else {
                    &mut self.carousel_v
                };
                match hit {
                    CarouselHit::Prev => {
                        car.prev();
                        car.prev_press.snap(1.0);
                        car.prev_press.set_target(0.0);
                        upd.feedback = Some(format!("{name}: Slide {}", car.selected + 1));
                    }
                    CarouselHit::Next => {
                        car.next();
                        car.next_press.snap(1.0);
                        car.next_press.set_target(0.0);
                        upd.feedback = Some(format!("{name}: Slide {}", car.selected + 1));
                    }
                    CarouselHit::PlayToggle => {
                        car.toggle_playing();
                        car.play_press.snap(1.0);
                        car.play_press.set_target(0.0);
                        upd.feedback = Some(format!(
                            "{name}: {}",
                            if car.playing { "Autoplay ON" } else { "Paused" }
                        ));
                    }
                    CarouselHit::Dot(idx) => {
                        car.select(idx);
                        upd.feedback = Some(format!("{name}: Slide {}", idx + 1));
                    }
                    CarouselHit::Slide(idx) => {
                        let start_pos = car.current_visual_pos();
                        self.active_drag = ActiveDrag::Carousel {
                            which,
                            start_x: x,
                            start_y: y,
                            start_pos,
                            moved: false,
                            hit_slide: Some(idx),
                        };
                        upd.feedback = Some(format!("{name}: Drag or select Slide {}", idx + 1));
                    }
                    CarouselHit::Track => {
                        let start_pos = car.current_visual_pos();
                        self.active_drag = ActiveDrag::Carousel {
                            which,
                            start_x: x,
                            start_y: y,
                            start_pos,
                            moved: false,
                            hit_slide: None,
                        };
                    }
                }
                upd.dynamic_dirty = true;
                upd.needs_anim = true;
                return;
            }
        }

        let _ = palette;
    }

    fn apply_page4_tab(&mut self, idx: usize, sweep: &mut SweepControlRef<'_>) {
        match idx {
            0 => {
                *sweep.gather_mode = false;
                *sweep.origin = SweepOrigin::Top;
                *sweep.palette = SweepPalettePreset::GlacierCyan;
            }
            1 => {
                *sweep.gather_mode = false;
                *sweep.origin = SweepOrigin::Center;
                *sweep.palette = SweepPalettePreset::Ocean;
            }
            2 => {
                *sweep.gather_mode = true;
            }
            _ => {
                *sweep.gather_mode = false;
                *sweep.origin = SweepOrigin::Left;
                *sweep.palette = SweepPalettePreset::Candy;
            }
        }
        self.trigger_page4_wave(None, sweep);
    }

    fn handle_p4_press(
        &mut self,
        x: f32,
        y: f32,
        sweep: &mut SweepControlRef<'_>,
        upd: &mut StageUpdate,
    ) {
        // Page 4 DateReel
        if let Some(col) = Self::hit_date_reel_col(&self.p4_reel, x, y) {
            let start_offset = self.p4_reel.offsets.get(col).copied().unwrap_or(0.0);
            self.active_drag = ActiveDrag::DateReel {
                which: 2,
                col,
                start_y: y,
                last_y: y,
                start_offset,
                velocity_rows_s: 0.0,
                moved: false,
            };
            upd.static_dirty = true;
            upd.needs_anim = true;
            return;
        }
        // Page 4 Mode Tabs
        if let Some(idx) = Self::tabs_hit_index(&self.p4_tabs, x, y) {
            self.p4_tabs.select(idx);
            self.p4_tabs.set_pressed(true);
            self.active_drag = ActiveDrag::Tabs {
                id: 4,
                start_x: x,
                start_y: y,
                dragged: false,
            };
            self.apply_page4_tab(idx, sweep);
            upd.static_dirty = true;
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Wave Mode: {}", self.p4_tabs.options[idx].label));
            return;
        }
        // Page 4 Trigger Button
        if self.p4_trigger_btn.rect.contains(x, y) {
            self.p4_trigger_btn.set_pressed(true, Some((x, y)));
            self.active_drag = ActiveDrag::ButtonPress {
                id: 15,
                start_x: x,
                start_y: y,
            };
            self.trigger_page4_wave(None, sweep);
            upd.static_dirty = true;
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Pass 5 Wave triggered!".into());
            return;
        }
        // Page 4 Toast Replay
        if self.p4_toast.rect.contains(x, y) {
            self.trigger_page4_wave(Some([x, y]), sweep);
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some("Replaying Pass 5 Wave".into());
            return;
        }
        // Clicking anywhere on Hero stage fires Center Ring / Gather from click point
        if self.p4_hero.contains(x, y) {
            if !*sweep.gather_mode {
                *sweep.origin = SweepOrigin::Center;
                self.p4_tabs.select(1);
            }
            self.trigger_page4_wave(Some([x, y]), sweep);
            upd.static_dirty = true;
            upd.dynamic_dirty = true;
            upd.needs_anim = true;
            upd.feedback = Some(format!("Wave origin: ({x:.0}, {y:.0})"));
        }
    }

    pub fn on_pointer_wheel(&mut self, page: GalleryPage, x: f32, y: f32, dy: f32) -> StageUpdate {
        let mut upd = StageUpdate::default();
        let dir = if dy > 0.0 { 1.0f32 } else { -1.0f32 };
        match page {
            GalleryPage::Surfaces => {
                if let Some(col) = Self::hit_date_reel_col(&self.dt_reel, x, y) {
                    self.dt_reel.flick_column(col, dir * 5.2);
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                } else if let Some(col) = Self::hit_date_reel_col(&self.time_reel, x, y) {
                    self.time_reel.flick_column(col, dir * 5.2);
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                } else if self.carousel_h.rect.contains(x, y) {
                    if dir > 0.0 {
                        self.carousel_h.next();
                    } else {
                        self.carousel_h.prev();
                    }
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                } else if self.carousel_v.rect.contains(x, y) {
                    if dir > 0.0 {
                        self.carousel_v.next();
                    } else {
                        self.carousel_v.prev();
                    }
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                }
            }
            GalleryPage::Sweep => {
                if let Some(col) = Self::hit_date_reel_col(&self.p4_reel, x, y) {
                    self.p4_reel.flick_column(col, dir * 5.2);
                    upd.static_dirty = true;
                    upd.needs_anim = true;
                }
            }
            GalleryPage::Controls => {
                let delta = -dir * 0.05;
                if self.sl_labeled.rect.inset(-4.0, -8.0).contains(x, y) {
                    let v = (self.sl_labeled.value + delta).clamp(0.0, 1.0);
                    self.sl_labeled.set_value(v, 1.0 / 60.0);
                    upd.static_dirty = true;
                    upd.needs_anim = true;
                } else if self.sl_held.rect.inset(-4.0, -6.0).contains(x, y) {
                    self.sl_held_user = true;
                    let v = (self.sl_held.value + delta).clamp(0.0, 1.0);
                    self.sl_held.set_value(v, 1.0 / 60.0);
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                } else if self.k_slider.rect.inset(-4.0, -6.0).contains(x, y) {
                    self.k_slider_user = true;
                    let v = (self.k_slider.value + delta).clamp(0.0, 1.0);
                    self.k_slider.set_value(v, 1.0 / 60.0);
                    upd.dynamic_dirty = true;
                    upd.needs_anim = true;
                }
            }
            GalleryPage::Overlays => {}
        }
        upd
    }

    /// 推进所有活跃弹簧、惯性滚轮、跑马灯与状态机（按当前页面精确回传 static/dynamic 脏标记）
    pub fn step(
        &mut self,
        page: GalleryPage,
        dt: f32,
        animate_live: bool,
        sweep: &mut SweepControlRef<'_>,
    ) -> StageUpdate {
        let mut upd = StageUpdate::default();
        let dt = dt.clamp(0.001, 0.05);

        match page {
            GalleryPage::Controls => {
                let mut st = false;
                let mut dy = false;

                for b in &mut self.tint_btns {
                    st |= b.step(dt);
                }
                for b in &mut self.row2_btns {
                    st |= b.step(dt);
                }
                st |= self.coh_l.step(dt);
                st |= self.coh_r.step(dt);
                if self.pulled_user_active {
                    dy |= self.pulled.step(dt);
                }
                st |= self.act_idle.step(dt);
                if self.act_melt_user {
                    dy |= self.act_melt.step(dt);
                }
                st |= self.act_done.step(dt);
                st |= self.act_err.step(dt);
                st |= self.bg_h.step(dt);
                st |= self.bg_v.step(dt);
                st |= self.tabs_icons.step(dt);
                if self.tabs_move_user {
                    dy |= self.tabs_move.step(dt);
                }
                st |= self.tabs_v.step(dt);
                dy |= self.p1_tabs_counter.step(dt);

                if animate_live {
                    for (i, b) in self.badges.iter_mut().enumerate() {
                        if !self.badge_paused[i] {
                            b.step(dt);
                            dy = true;
                        }
                    }
                    if !self.badge_paused[3] {
                        self.k_badge.step(dt);
                        dy = true;
                    }
                }
                dy |= self.slide_fill.step(dt);
                if self.slide_bare_user {
                    dy |= self.slide_bare.step(dt);
                }
                if self.slide_pend_user {
                    dy |= self.slide_pend.step(dt);
                }
                st |= self.slide_done.step(dt);

                for cb in &mut self.checkboxes {
                    st |= cb.step(dt);
                }
                st |= self.sl_labeled.step(dt);
                if self.sl_held_user {
                    dy |= self.sl_held.step(dt);
                }
                st |= self.sl_range.step(dt);
                st |= self.sw_off.step(dt);
                if self.sw_mid_user {
                    st |= self.sw_mid.step(dt);
                }
                st |= self.sw_labeled.step(dt);

                if self.k_btn_user {
                    dy |= self.k_btn.step(dt);
                }
                if self.k_act_user {
                    dy |= self.k_act.step(dt);
                }
                if self.k_tabs_user {
                    dy |= self.k_tabs.step(dt);
                }
                if self.k_slider_user {
                    dy |= self.k_slider.step(dt);
                }
                if self.k_sw_user {
                    dy |= self.k_sw.step(dt);
                }

                upd.static_dirty = st;
                upd.dynamic_dirty = dy;
                upd.needs_anim = st || dy;
            }
            GalleryPage::Overlays => {
                let mut st = false;
                let mut dy = false;
                if self.sel_open_user {
                    dy |= self.sel_open.step(dt);
                }
                st |= self.sel_closed.step(dt);
                st |= self.dropdown.step(dt);
                st |= self.pop_closed.step(dt);
                st |= self.pop_open.step(dt);
                st |= self.menu.step(dt);
                dy |= self.srch_idle.step(dt);
                st |= self.srch_active.step(dt);
                st |= self.inp_adorn.step(dt);
                st |= self.inp_typed.step(dt);
                if self.inp_err_user {
                    dy |= self.inp_err.step(dt);
                }
                st |= self.acc_pills.step(dt);
                st |= self.acc_tiles.step(dt);

                upd.static_dirty = st;
                upd.dynamic_dirty = dy;
                upd.needs_anim = st || dy;
            }
            GalleryPage::Surfaces => {
                let mut st = false;
                let mut dy = false;
                dy |= self.dt_reel.step(dt);
                dy |= self.time_reel.step(dt);
                dy |= self.carousel_h.step(dt);
                dy |= self.carousel_v.step(dt);
                st |= self.toaster_pile.step(dt);
                st |= self.toaster_expanded.step(dt);
                st |= self.dlg1.step(dt);
                st |= self.dlg2.step(dt);
                upd.static_dirty = st;
                upd.dynamic_dirty = dy;
                upd.needs_anim = st || dy;
            }
            GalleryPage::Sweep => {
                let mut st = false;
                let mut dy = false;
                st |= self.p4_reel.step(dt);
                st |= self.p4_tabs.step(dt);
                st |= self.p4_trigger_btn.step(dt);
                if self.p4_live_playing {
                    if *sweep.gather_mode {
                        let active = self.p4_live_gather.step(dt);
                        *sweep.progress = self.p4_live_gather.ripple_progress;
                        dy = true;
                        if !active {
                            self.p4_live_playing = false;
                        }
                    } else {
                        let active = self.p4_live_sweep.step(dt);
                        *sweep.progress = self.p4_live_sweep.progress;
                        dy = true;
                        if !active {
                            self.p4_live_playing = false;
                        }
                    }
                }
                upd.static_dirty = st;
                upd.dynamic_dirty = dy;
                upd.needs_anim = st || dy || self.p4_live_playing;
            }
        }
        upd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_stage_handles_clicks_drags_and_wheel_across_all_4_pages() {
        let palette = GlassPalette::light();
        let mut stage = GalleryStage::new(palette);
        let mut origin = SweepOrigin::Top;
        let mut swp_pal = SweepPalettePreset::GlacierCyan;
        let mut prog = 0.46f32;
        let mut gather = false;
        let mut swp = SweepControlRef {
            origin: &mut origin,
            palette: &mut swp_pal,
            progress: &mut prog,
            gather_mode: &mut gather,
        };

        // Page 1: Click checkbox, switch, tabs, slider, action button
        let chk_orig = stage.checkboxes[0].checked;
        let cb_pt = stage.checkboxes[0].box_rect().center();
        stage.on_pointer_button(GalleryPage::Controls, cb_pt.0, cb_pt.1, true, palette, &mut swp);
        assert_ne!(stage.checkboxes[0].checked, chk_orig, "Checkbox must toggle on click");

        let sw_orig = stage.sw_off.on;
        let sw_pt = stage.sw_off.rect.center();
        stage.on_pointer_button(GalleryPage::Controls, sw_pt.0, sw_pt.1, true, palette, &mut swp);
        assert_ne!(stage.sw_off.on, sw_orig, "Switch must toggle on click");

        // Drag k_tabs ("Prism / Dome / Caustic") to index 2 ("Caustic")
        let tab_r = stage.k_tabs.rect;
        stage.on_pointer_button(
            GalleryPage::Controls,
            tab_r.x + tab_r.w * 0.85,
            tab_r.y + tab_r.h * 0.5,
            true,
            palette,
            &mut swp,
        );
        stage.on_pointer_button(
            GalleryPage::Controls,
            tab_r.x + tab_r.w * 0.85,
            tab_r.y + tab_r.h * 0.5,
            false,
            palette,
            &mut swp,
        );
        assert_eq!(stage.k_tabs.selected, 2, "Bench GlassTabs must select Caustic on click");
        assert!(stage.k_tabs_user);

        // Page 1: Click tabs_icons index 2 -> spins #22 GlassCounter to 240 Hz
        let ti_r = stage.tabs_icons.rect;
        stage.on_pointer_button(
            GalleryPage::Controls,
            ti_r.x + ti_r.w * 0.85,
            ti_r.y + ti_r.h * 0.5,
            true,
            palette,
            &mut swp,
        );
        stage.on_pointer_button(
            GalleryPage::Controls,
            ti_r.x + ti_r.w * 0.85,
            ti_r.y + ti_r.h * 0.5,
            false,
            palette,
            &mut swp,
        );
        assert_eq!(stage.p1_tabs_counter.value, 240, "Tabs click must drive #22 GlassCounter");

        // Page 2: Toggle Accordion Tile & GlassMenu Dark Theme radio
        let acc_orig = stage.acc_tiles.items[0].open;
        stage.on_pointer_button(
            GalleryPage::Overlays,
            stage.acc_tiles.origin.0 + 40.0,
            stage.acc_tiles.origin.1 + 16.0,
            true,
            palette,
            &mut swp,
        );
        assert_ne!(stage.acc_tiles.items[0].open, acc_orig, "Accordion must toggle on click");

        // Page 3: Click & wheel GlassDateReel, click GlassCarousel Next button
        let before_tgt = stage.dt_reel.targets[0];
        let reel_r = stage.dt_reel.rect;
        stage.on_pointer_button(
            GalleryPage::Surfaces,
            reel_r.x + 42.0,
            reel_r.y + reel_r.h - 24.0,
            true,
            palette,
            &mut swp,
        );
        stage.on_pointer_button(
            GalleryPage::Surfaces,
            reel_r.x + 42.0,
            reel_r.y + reel_r.h - 24.0,
            false,
            palette,
            &mut swp,
        );
        assert_ne!(stage.dt_reel.targets[0], before_tgt, "DateReel column must step on click");

        let car_before = stage.carousel_h.selected;
        let (_, _, _, next_r) = stage.carousel_h.control_rects();
        let next_pt = next_r.center();
        stage.on_pointer_button(
            GalleryPage::Surfaces,
            next_pt.0,
            next_pt.1,
            true,
            palette,
            &mut swp,
        );
        assert_ne!(
            stage.carousel_h.selected, car_before,
            "Carousel Next button must advance slide"
        );

        // Page 4: Click Trigger Sweep button -> enters v3.4.9–3.4.10 Gather-Before-Leave phase
        let trig_pt = stage.p4_trigger_btn.rect.center();
        stage.on_pointer_button(GalleryPage::Sweep, trig_pt.0, trig_pt.1, true, palette, &mut swp);
        assert!(stage.p4_live_playing, "Page 4 Trigger button must fire live Pass 5 sweep");
        assert!(
            matches!(stage.p4_live_sweep.phase, harness_glass_kit::SweepPhase::Gather { .. }),
            "Live Sweep trigger must start with Gather-Before-Leave phase"
        );
    }

    #[test]
    fn responsive_relayout_preserves_interaction_state_and_aligns_hit_targets() {
        let palette = GlassPalette::light();
        let mut stage = GalleryStage::new(palette);
        let mut origin = SweepOrigin::Top;
        let mut swp_pal = SweepPalettePreset::GlacierCyan;
        let mut prog = 0.46f32;
        let mut gather = false;
        let mut swp = SweepControlRef {
            origin: &mut origin,
            palette: &mut swp_pal,
            progress: &mut prog,
            gather_mode: &mut gather,
        };

        // 1. 在默认 1440×900 下切换 Checkbox[1] 并选中 k_tabs[2]
        let cb1_before = stage.checkboxes[1].checked;
        let cb1_pt = stage.checkboxes[1].box_rect().center();
        stage.on_pointer_button(GalleryPage::Controls, cb1_pt.0, cb1_pt.1, true, palette, &mut swp);
        assert_ne!(stage.checkboxes[1].checked, cb1_before);

        // 2. 剧烈缩窄至 860×900 并向下滚动 240px（触发双列→单列流式重排与两行 Bench）
        let lay_narrow = GalleryLayout::compute(860.0, 900.0, GalleryPage::Controls, 240.0);
        assert!(lay_narrow.max_scroll > 240.0);
        stage.apply_layout(&lay_narrow);

        // 状态必须 100% 保留
        assert_ne!(
            stage.checkboxes[1].checked, cb1_before,
            "Checkbox state must be preserved across responsive relayout"
        );
        // 新坐标必须与布局精确对齐并可正常点击切换
        let new_sw_pt = lay_narrow.p1.sw_off.center();
        let sw_before = stage.sw_off.on;
        stage.on_pointer_button(GalleryPage::Controls, new_sw_pt.0, new_sw_pt.1, true, palette, &mut swp);
        assert_ne!(
            stage.sw_off.on, sw_before,
            "Switch at reflowed & scrolled coordinates must respond to click"
        );

        // 3. 放大至 1920×1080，所有历史状态依旧保留
        let lay_1080p = GalleryLayout::compute(1920.0, 1080.0, GalleryPage::Controls, 0.0);
        stage.apply_layout(&lay_1080p);
        assert_ne!(stage.checkboxes[1].checked, cb1_before);
        assert_ne!(stage.sw_off.on, sw_before);
    }

    #[test]
    fn phase5_all_buttons_pull_rebound_and_cohesion_drag() {
        let palette = GlassPalette::light();
        let mut stage = GalleryStage::new(palette);
        let lay = GalleryLayout::compute(1440.0, 900.0, GalleryPage::Controls, 0.0);
        stage.apply_layout(&lay);
        let mut origin = SweepOrigin::Top;
        let mut swp_pal = SweepPalettePreset::Candy;
        let mut prog = 0.0f32;
        let mut gather = false;
        let mut swp = SweepControlRef {
            origin: &mut origin,
            palette: &mut swp_pal,
            progress: &mut prog,
            gather_mode: &mut gather,
        };

        // 1. 普通按钮 tint_btns[0] 按下并向右拖拽 -> 产生橡皮筋偏移与面积守恒拉伸 -> 松手后过冲回弹
        let b0 = stage.tint_btns[0].rect.center();
        stage.on_pointer_button(GalleryPage::Controls, b0.0, b0.1, true, palette, &mut swp);
        stage.on_pointer_move(GalleryPage::Controls, b0.0 + 48.0, b0.1 + 10.0);
        for _ in 0..18 {
            stage.step(GalleryPage::Controls, 1.0 / 60.0, true, &mut swp);
        }
        assert!(
            stage.tint_btns[0].pull_state.x.value > 3.5,
            "tint_btns[0] must follow pointer via PullState: dx={}",
            stage.tint_btns[0].pull_state.x.value
        );
        assert!(
            stage.tint_btns[0].pull_state.stretch_x > 1.005
                && stage.tint_btns[0].pull_state.stretch_y < 1.0,
            "PullState must apply area-preserving gel stretch"
        );
        stage.on_pointer_button(GalleryPage::Controls, b0.0 + 48.0, b0.1 + 10.0, false, palette, &mut swp);
        let mut min_x = stage.tint_btns[0].pull_state.x.value;
        for _ in 0..60 {
            stage.step(GalleryPage::Controls, 1.0 / 60.0, true, &mut swp);
            min_x = min_x.min(stage.tint_btns[0].pull_state.x.value);
        }
        assert!(
            min_x < -0.15 && stage.tint_btns[0].pull_state.x.value.abs() < 0.8,
            "Releasing pulled button must gel-rebound with overshoot then settle: min_x={min_x}, final={}",
            stage.tint_btns[0].pull_state.x.value
        );

        // 2. 液桥按钮 coh_r 向右拖拽 -> 拉开动态液桥并点亮非对称按压内光
        let cr = stage.coh_r.rect.center();
        stage.on_pointer_button(GalleryPage::Controls, cr.0, cr.1, true, palette, &mut swp);
        stage.on_pointer_move(GalleryPage::Controls, cr.0 + 55.0, cr.1);
        for _ in 0..16 {
            stage.step(GalleryPage::Controls, 1.0 / 60.0, true, &mut swp);
        }
        assert!(
            stage.coh_r.pull_state.x.value > 3.5,
            "coh_r must follow drag via PullState: dx={}",
            stage.coh_r.pull_state.x.value
        );
        assert!(stage.coh_r.press_light.value() > 0.7);
        stage.on_pointer_button(GalleryPage::Controls, cr.0 + 55.0, cr.1, false, palette, &mut swp);
        for _ in 0..90 {
            stage.step(GalleryPage::Controls, 1.0 / 60.0, true, &mut swp);
        }
        assert!(stage.coh_r.pull_state.x.value.abs() < 0.5);
    }
}

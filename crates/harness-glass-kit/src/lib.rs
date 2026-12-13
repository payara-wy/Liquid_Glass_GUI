//! # Liquid Glass Kit (`harness-glass-kit`)
//!
//! Pure **Wayland (`z_glass_shell_v1` v3) + Vulkan 1.3** 21-component physical Liquid Glass UI & Motion Kit,
//! matching `https://liquidglass.onemorethink.dev/docs` (`bilalgursen/liquid-glass` v3.2) 1:1:
//!
//! - **Buttons (3)**: `GlassButton` (Clear/Tinted/Square/Cohesion), `GlassActionButton` (Idle/Melt/Pending/Done/Error/Reset), `GlassButtonGroup` (Horizontal/Vertical/Reveal/Text)
//! - **Controls (6)**: `GlassTabs` (Horizontal/Vertical/Icons), `GlassBadge` (Clear/Colored/dotColor), `GlassSlideToConfirm` (Fill/Bare/Mirror/Pending/Success/Error), `GlassSlider` / `RangeSlider`, `GlassSwitch`, `GlassCheckbox` (Rounded/Circle)
//! - **Overlays (4)**: `GlassSelect` (Stretch/Parted/Disabled), `GlassDropdownMenu` (Stretch/OverCenter/OverEdge), `GlassPopover` (Morph/Over/From/Actions), `GlassMenu` (4-Side Grow/Submenu/Checkbox/Radio)
//! - **Inputs & Disclosure (3)**: `GlassSearch` (4-Layer Icon Droplets/Autocomplete/Chips), `GlassInput` (Adornments/Shake/Floating Error Pill), `GlassAccordion` (Compact Pills + Prev/Next/Close & Bouncing Tiles)
//! - **Surfaces & Transitions (5)**: `GlassCard` (6 Presets + Pill Marquee), `GlassDialog` (Icon/Form/Checkbox/3-Button Stack), `GlassToaster` / `GlassToast` (Stack/Expand/6 Kinds/Page Gather), `GlassDateReel` (5-Wheel DateTime/20° Drum/Flick/Overdrag), `GlassSweep` (Gather+Run/8 Palettes/Dusk)

pub mod canvas;
pub mod components;
pub mod physics;
pub mod protocol_emit;
pub mod retained_cache;
pub mod theme;

pub use canvas::{
    current_render_scale, push_render_scale, IconKind, KitPainter, KitPainterConfig,
    RenderScaleGuard, TextCacheStats,
};
pub use smithay_liquid_glass::FontLoadMode;
pub use components::*;
pub use physics::{
    accordion_ease, cubic_bezier_y, date_reel_overdrag, input_shake_x, lerp, pressed_lens_style,
    rubber_band_pull, smoothstep, step_spring, velocity_stretch, GlassGather, GlassTempo, Spring1D,
    SpringParams, WobbleSpring, HOVER_X, HOVER_Y, POP_SPRING, POP_SPRING_QUICK, PRESS_SPRING,
    TILES_SPRING_BOUNCE, TILES_SPRING_FLAT, TILES_SPRING_QUICK_BOUNCE, TILES_SPRING_QUICK_FLAT,
    TRAVEL_SPRING,
};
pub use protocol_emit::{
    emit_glass_frame, BufferTransport, DmaBufClientCapabilities, CLIENT_DRM_FORMAT_ARGB8888,
    CLIENT_DRM_MOD_LINEAR,
};
pub use retained_cache::{
    copy_pixmap_subrect, merge_or_dedup_rects, rectf_to_clamped_physical, InvalidationDomain,
    InvalidationMask, InvalidationTracker, RenderLayerKind, RetainedCacheStats,
    RetainedLayerCache, StaticVersionStamp, ThreeLayerFrameResult,
    DEFAULT_CLIENT_PARTIAL_THRESHOLD,
};
pub use theme::{
    contrast_ink_for_rgb, is_light_rgb, rgba_from_rgb, ControlSize, GlassFrameBuilder,
    GlassPalette, GlassThemeMode, IconPosition, LabelSide, Orientation, PopupFrom, PopupOver,
    PopupSide, RectF,
};

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_skia::Pixmap;

    fn make_test_pixmaps() -> (KitPainter, Pixmap, Pixmap) {
        (
            KitPainter::new(),
            Pixmap::new(640, 480).unwrap(),
            Pixmap::new(640, 480).unwrap(),
        )
    }

    #[test]
    fn analytical_spring_wobble_overshoots_and_converges() {
        let mut wobble = WobbleSpring::new();
        wobble.set_target(1.05, 1.04);
        wobble.impulse(0.6, -0.4);
        let mut max_x = 1.0f32;
        for _ in 0..240 {
            wobble.step(1.0 / 60.0);
            max_x = max_x.max(wobble.x.value);
        }
        assert!(max_x > 1.05, "underdamped HOVER_X must overshoot target");
        assert!((wobble.x.value - 1.05).abs() < 0.005);
        assert!((wobble.y.value - 1.04).abs() < 0.005);
    }

    #[test]
    fn pressed_lens_transitions_from_frosted_rest_to_clear_magnifier() {
        let rest = pressed_lens_style(32.0, 0.0, 0.96, 0.24, true, [1.0, 1.0]);
        let held = pressed_lens_style(32.0, 1.0, 0.96, 0.24, true, [1.14, 0.92]);
        assert!(rest.frost_amount > 0.9);
        assert!(held.frost_amount < 0.05);
        assert!(held.magnification > rest.magnification);
        assert!(held.refraction_px > rest.refraction_px);
        assert_eq!(held.stretch, [1.14, 0.92]);
    }

    #[test]
    fn accordion_bezier_and_input_shake_match_bounds() {
        assert!((accordion_ease(0.0) - 0.0).abs() < 1e-4);
        assert!((accordion_ease(1.0) - 1.0).abs() < 1e-4);
        assert!(accordion_ease(0.5) > 0.45 && accordion_ease(0.5) < 0.55);
        assert_eq!(input_shake_x(0.0), 0.0);
        assert_eq!(input_shake_x(1.0), 0.0);
        assert!(input_shake_x(0.2) < 0.0);
        assert!(input_shake_x(0.4) > 0.0);
    }

    #[test]
    fn all_21_components_render_and_animate_cleanly() {
        let (mut painter, mut underlay, mut overlay) = make_test_pixmaps();
        let mut panels = Vec::new();
        let mut sweep = None;
        let mut frame = GlassFrameBuilder {
            palette: GlassPalette::light(),
            painter: &mut painter,
            underlay: &mut underlay,
            overlay: &mut overlay,
            panels: &mut panels,
            sweep: &mut sweep,
            pointer_pos: (120.0, 80.0),
        };

        // 1. GlassButton + Square + Cohesion pair
        let mut btn = GlassButton::clear("Play", RectF::new(20.0, 20.0, 110.0, 40.0), ControlSize::Md, 0.08)
            .with_icon(IconKind::Play)
            .with_icon_position(IconPosition::End)
            .with_corner_radius(10.0)
            .with_tempo(GlassTempo::Quick);
        btn.set_hovered(true);
        btn.set_pressed(true, Some((60.0, 40.0)));
        btn.step(0.05);
        btn.render(&mut frame);

        let left_c = GlassButton::clear("Copy", RectF::new(150.0, 20.0, 74.0, 38.0), ControlSize::Md, 0.1);
        let right_c = GlassButton::clear("Paste", RectF::new(228.0, 20.0, 74.0, 38.0), ControlSize::Md, 0.1);
        GlassButton::render_cohesion_pair(&left_c, &right_c, 18.0, &mut frame);

        // 2. GlassActionButton
        let mut action = GlassActionButton::new("Deploy", "Deploying…", "Deployed", RectF::new(20.0, 72.0, 112.0, 40.0));
        action.trigger();
        action.step(0.15);
        action.render(&mut frame);

        // 3. GlassButtonGroup (Horizontal + Reveal + Text + Separator)
        let mut group = GlassButtonGroup::from_entries(
            vec![
                ButtonGroupEntry::Item {
                    icon: Some(IconKind::Copy),
                    label: "Copy".into(),
                    reveal_label: Some("Copied".into()),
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
            ],
            RectF::new(200.0, 72.0, 210.0, 40.0),
            Orientation::Horizontal,
            ButtonVariant::Clear { tint: 0.14 },
        );
        group.set_hovered(true);
        group.set_pressed_index(Some(3));
        group.step(0.08);
        group.render(&mut frame);

        // 4. GlassTabs (with Icons)
        let mut tabs = GlassTabs::from_options(
            vec![
                TabOption::with_icon("Grid", IconKind::Grid),
                TabOption::with_icon("List", IconKind::List),
                TabOption::with_icon("Rows", IconKind::Rows),
            ],
            RectF::new(20.0, 124.0, 260.0, 38.0),
            Orientation::Horizontal,
            0,
        );
        tabs.select(2);
        tabs.step(0.08);
        tabs.render(&mut frame);

        // 5. GlassBadge (colored + dot_rgb)
        let mut badge = GlassBadge::colored(
            "LIQUID GLASS",
            RectF::new(300.0, 130.0, 88.0, 26.0),
            [0.98, 0.45, 0.09],
            [1.0, 1.0, 1.0],
        )
        .with_dot_rgb([0.99, 0.88, 0.28]);
        badge.step(0.4);
        badge.render(&mut frame);

        // 6. GlassSlideToConfirm
        let mut slide = GlassSlideToConfirm::new("Slide to confirm", RectF::new(20.0, 174.0, 240.0, 44.0))
            .with_bare_track(true);
        slide.set_progress(0.55, true);
        slide.step(0.1);
        slide.render(&mut frame);

        // 7. GlassSlider + RangeSlider + end icons
        let mut slider = GlassSlider::range(RectF::new(280.0, 180.0, 220.0, 32.0), 0.25, 0.72, [0.0, 0.48, 1.0])
            .with_label("Brightness", true)
            .with_end_icons(IconKind::Moon, IconKind::Sun);
        slider.set_pressed(true);
        slider.step(0.1);
        slider.render(&mut frame);

        // 8. GlassSwitch (with label + description)
        let mut sw = GlassSwitch::new(RectF::new(20.0, 232.0, 62.0, 34.0), false)
            .with_label("Glass Lens", "Refraction active", LabelSide::Right);
        sw.toggle();
        sw.step(0.08);
        sw.render(&mut frame);

        // 9. GlassCheckbox (Circle shape)
        let mut cb = GlassCheckbox::new((100.0, 236.0), ControlSize::Md, "Circle", false)
            .with_shape(CheckboxShape::Circle);
        cb.toggle();
        cb.step(0.1);
        cb.render(&mut frame);

        // 10. GlassSelect (with label + disabled option)
        let mut sel = GlassSelect::with_options(
            RectF::new(20.0, 280.0, 170.0, 38.0),
            vec![
                SelectOption::new("Vulkan 1.3"),
                SelectOption::disabled("Legacy OpenGL"),
                SelectOption::new("Wayland"),
            ],
            Some(0),
            false,
        )
        .with_label("Backend", "Select backend");
        sel.set_open(true);
        sel.step(0.12);
        sel.render(&mut frame);

        // 11. GlassDropdownMenu (OverCenter)
        let dd = GlassDropdownMenu::new(
            "Actions",
            RectF::new(210.0, 280.0, 150.0, 38.0),
            vec![
                DropdownItem::new(IconKind::Copy, "Duplicate"),
                DropdownItem::destructive(IconKind::Trash, "Delete", true),
            ],
            true,
        )
        .with_opening(DropdownOpening::OverCenter {
            from: PopupFrom::Bottom,
        });
        dd.render(&mut frame);

        // 12. GlassPopover (with actions)
        let pop = GlassPopover::with_actions(
            "Settings",
            Some(IconKind::Sliders),
            "Optics",
            "Adjust live refraction parameters.",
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
            RectF::new(380.0, 280.0, 110.0, 38.0),
            (210.0, 140.0),
            true,
        );
        pop.render(&mut frame);

        // 13. GlassMenu (with trigger Grow + Submenu + Checkbox + Radio + Destructive)
        let menu = GlassMenu::with_trigger(
            RectF::new(20.0, 336.0, 96.0, 34.0),
            IconKind::Ellipsis,
            "Menu",
            RectF::new(20.0, 376.0, 180.0, 140.0),
            PopupSide::Bottom,
            vec![
                MenuEntry::Section("DISPLAY".into()),
                MenuEntry::Checkbox {
                    label: "Dispersion".into(),
                    checked: true,
                },
                MenuEntry::Radio {
                    label: "Light".into(),
                    selected: true,
                },
                MenuEntry::Submenu {
                    icon: IconKind::Layers,
                    label: "Theme".into(),
                    items: vec!["Light".into(), "Dark".into()],
                    open: true,
                },
                MenuEntry::Destructive {
                    icon: IconKind::Trash,
                    label: "Reset".into(),
                },
            ],
            true,
        );
        menu.render(&mut frame);

        // 14. GlassSearch (with layers + completion)
        let mut search = GlassSearch::new(
            RectF::new(220.0, 340.0, 180.0, 38.0),
            "Search…",
            "",
            vec![(IconKind::Folder, "Receipts".into(), "Files".into())],
        )
        .with_layers(vec![
            SearchLayer::new("Mail", IconKind::Mail),
            SearchLayer::new("People", IconKind::Users),
            SearchLayer::new("Files", IconKind::Folder),
            SearchLayer::new("Actions", IconKind::Zap),
        ])
        .with_completion("liquid glass");
        search.step(0.2);
        search.render(&mut frame);

        // 15. GlassInput (with adornments + floating error pill)
        let mut input = GlassInput::new(RectF::new(220.0, 390.0, 180.0, 38.0), "Email", "hello@glass.dev", true)
            .with_label("Account")
            .with_start(InputAdornment::Icon(IconKind::Mail))
            .with_error_message("Invalid email format");
        input.step(0.08);
        input.render(&mut frame);

        // 16. GlassAccordion (Tiles with bounce & Pills with nav)
        let mut acc = GlassAccordion::new(
            AccordionVariant::Tiles,
            (420.0, 20.0),
            190.0,
            vec![("First", "Body 1", true), ("Second", "Body 2", false)],
        )
        .with_bounce(true);
        acc.step(0.1);
        acc.render(&mut frame);

        // 17. GlassCard (ActivityRing + Marquee underlay)
        let card = GlassCard::new(CardPreset::ActivityRing, RectF::new(420.0, 160.0, 200.0, 130.0));
        card.render(&mut frame);

        // 18. GlassDialog (Icon + Checkbox + 3-button stack)
        let dialog = GlassDialog::new(
            RectF::new(420.0, 300.0, 200.0, 170.0),
            RectF::new(430.0, 306.0, 180.0, 158.0),
            "Save Changes?",
            "Unsaved edits will be lost.",
            "Cancel",
            "Save",
            true,
        )
        .with_icon(IconKind::Warning)
        .with_dont_ask_again(true)
        .with_three_stacked_actions("Discard");
        dialog.render(&mut frame);

        // 19. GlassToaster + GlassToast (6 kinds)
        let mut toaster = GlassToaster::new(RectF::new(20.0, 420.0, 260.0, 44.0), "Notifications", false);
        toaster.push(
            GlassToast::new(RectF::new(0.0, 0.0, 260.0, 44.0), "Export complete", "View", true)
                .with_kind(ToastKind::Success)
                .with_description("Saved 21 glass presets"),
        );
        toaster.render(&mut frame);

        // 20. GlassDateReel (5-wheel DateTime)
        let reel = GlassDateReel::with_mode(
            RectF::new(300.0, 410.0, 220.0, 140.0),
            DateReelMode::DateTime,
            5,
            12,
        );
        reel.render(&mut frame);

        // 21. GlassSweep
        let mut swp = GlassSweep::new(SweepOrigin::Top, [320.0, 0.0], SweepPalettePreset::GlacierCyan);
        swp.set_static_progress(0.42);
        swp.render(&mut frame);

        assert!(panels.len() >= 22, "all 21 components should emit glass instances");
        assert!(
            panels.iter().any(|p| p.style.droplets[0].radius > 0.0),
            "droplet SDF components (ActionButton/Search/Input) must populate droplets"
        );
        assert!(
            panels.iter().any(|p| p.style.blob.melt_k > 0.0),
            "blob morph components (Cohesion/Select/Dropdown) must populate GlassMorphBlob"
        );
        assert!(
            panels.iter().any(|p| p.style.magnification > 0.1),
            "lens controls (Tabs/Slider/Switch/DateReel) must emit lens magnification"
        );
        assert!(
            sweep.as_ref().map(|s| s.active).unwrap_or(false),
            "GlassSweep must activate SweepWaveParams"
        );
    }

    #[test]
    fn action_button_full_lifecycle_done_reset_and_error() {
        let mut act = GlassActionButton::new("Deploy", "Deploying…", "Deployed", RectF::new(0.0, 0.0, 120.0, 42.0))
            .with_reset_after(0.5);
        assert_eq!(act.phase, ActionPhase::Idle);
        act.trigger();
        assert!(matches!(act.phase, ActionPhase::Melting(_)));
        for _ in 0..40 {
            act.step(1.0 / 60.0);
        }
        assert!(matches!(act.phase, ActionPhase::Pending(_)));
        // Pending runs 1.1s (~66 frames) -> enters Done
        for _ in 0..72 {
            act.step(1.0 / 60.0);
        }
        assert!(matches!(act.phase, ActionPhase::Done { .. }));
        // Auto reset after 0.5s transitions through Splitting -> Idle
        for _ in 0..80 {
            act.step(1.0 / 60.0);
        }
        assert_eq!(act.phase, ActionPhase::Idle);

        // Error branch splits droplet off and can be retried
        act.fail();
        assert!(matches!(act.phase, ActionPhase::Error { .. }));
        for _ in 0..30 {
            act.step(1.0 / 60.0);
        }
        if let ActionPhase::Error { split } = act.phase {
            assert!(split > 0.9, "error droplet should split back out");
        }
    }

    #[test]
    fn glass_gather_and_toaster_emit_page_ripple_pass5() {
        let mut gather = GlassGather::new([720.0, 820.0]);
        gather.trigger([720.0, 820.0]);
        assert!(gather.active);
        let p_lean = gather.to_wave_params();
        assert!(p_lean.active);
        assert_eq!(p_lean.origin_mode, 5, "GlassGather must use Vulkan Pass 5 mode 5");
        // Advance past 0.34s gather lean (~21 frames) into outward ripple
        for _ in 0..28 {
            gather.step(1.0 / 60.0);
        }
        let p_rip = gather.to_wave_params();
        assert!(p_rip.progress > 0.0);
        // Settle cleanly back to idle
        for _ in 0..90 {
            gather.step(1.0 / 60.0);
        }
        assert!(!gather.active);
    }

    #[test]
    fn date_reel_flick_and_bounded_overdrag() {
        let mut reel12 = GlassDateReel::with_mode(
            RectF::new(0.0, 0.0, 320.0, 200.0),
            DateReelMode::DateTime,
            5,
            12,
        );
        assert_eq!(reel12.columns.len(), 6, "DateTime 12h mode must have 6 drums (M/D/Y/H/Min/AMPM)");
        let reel24 = GlassDateReel::with_mode(
            RectF::new(0.0, 0.0, 320.0, 200.0),
            DateReelMode::DateTime,
            5,
            24,
        );
        assert_eq!(reel24.columns.len(), 5, "DateTime 24h mode must have 5 drums (M/D/Y/H/Min)");
        let start = reel12.offsets[0];
        reel12.flick_column(0, 12.0);
        for _ in 0..60 {
            reel12.step(1.0 / 60.0);
        }
        assert!((reel12.offsets[0] - start).abs() > 0.5, "flick must carry momentum");
        // Bounded overdrag resists beyond edge
        let over = date_reel_overdrag(10.0, 0.0, 5.0);
        assert!(over > 5.0 && over < 6.5, "bounded overdrag must stretch smoothly without flying off");
    }

    #[test]
    fn accordion_tiles_bounce_vs_flat_and_corner_radii() {
        let (mut painter, mut underlay, mut overlay) = make_test_pixmaps();
        let mut panels = Vec::new();
        let mut sweep = None;
        let mut frame = GlassFrameBuilder {
            palette: GlassPalette::light(),
            painter: &mut painter,
            underlay: &mut underlay,
            overlay: &mut overlay,
            panels: &mut panels,
            sweep: &mut sweep,
            pointer_pos: (0.0, 0.0),
        };
        let mut acc_bounce = GlassAccordion::new(
            AccordionVariant::Tiles,
            (10.0, 10.0),
            200.0,
            vec![("One", "A", false), ("Two", "B", false), ("Three", "C", false)],
        )
        .with_bounce(true);
        acc_bounce.render(&mut frame);
        assert_eq!(frame.panels.len(), 3);
        // Top tile: rounded top, tight bottom
        assert!(frame.panels[0].style.corner_radii[0] > 14.0);
        assert!(frame.panels[0].style.corner_radii[2] < 6.0);
        // Middle tile: all 4 tight
        assert!(frame.panels[1].style.corner_radii[0] < 6.0);
        // Bottom tile: tight top, rounded bottom
        assert!(frame.panels[2].style.corner_radii[0] < 6.0);
        assert!(frame.panels[2].style.corner_radii[2] > 14.0);

        // Toggle open and verify bounce overshoots > 1.0 whereas flat does not
        acc_bounce.toggle(0);
        let mut acc_flat = GlassAccordion::new(
            AccordionVariant::Tiles,
            (10.0, 10.0),
            200.0,
            vec![("One", "A", false)],
        )
        .with_bounce(false);
        acc_flat.toggle(0);
        let mut max_bounce = 0.0f32;
        let mut max_flat = 0.0f32;
        for _ in 0..80 {
            acc_bounce.step(1.0 / 60.0);
            acc_flat.step(1.0 / 60.0);
            max_bounce = max_bounce.max(acc_bounce.items[0].spring.value);
            max_flat = max_flat.max(acc_flat.items[0].spring.value);
        }
        assert!(max_bounce > 1.03, "bounce=true Tiles must overshoot >1.0");
        assert!(max_flat <= 1.005, "bounce=false Tiles must settle flat without overshoot");
    }

    #[test]
    fn search_and_input_droplets_bud_and_retract_properly() {
        let (mut painter, mut underlay, mut overlay) = make_test_pixmaps();
        let mut panels = Vec::new();
        let mut sweep = None;
        let mut frame = GlassFrameBuilder {
            palette: GlassPalette::light(),
            painter: &mut painter,
            underlay: &mut underlay,
            overlay: &mut overlay,
            panels: &mut panels,
            sweep: &mut sweep,
            pointer_pos: (0.0, 0.0),
        };

        let search_idle = GlassSearch::new(
            RectF::new(10.0, 10.0, 200.0, 40.0),
            "Search",
            "",
            vec![(IconKind::Folder, "Docs".into(), "Files".into())],
        );
        search_idle.render(&mut frame);
        let idle_drops = frame.panels[0].style.droplets.iter().filter(|d| d.radius > 0.0).count();
        assert_eq!(idle_drops, 4, "idle GlassSearch must bud 4 SDF droplets");

        let search_active = GlassSearch::new(
            RectF::new(10.0, 70.0, 200.0, 40.0),
            "Search",
            "docs",
            vec![(IconKind::Folder, "Docs".into(), "Files".into())],
        );
        search_active.render(&mut frame);
        let active_drops = frame.panels[1].style.droplets.iter().filter(|d| d.radius > 0.0).count();
        assert_eq!(active_drops, 0, "typed GlassSearch must retract droplets");
        assert!(frame.panels[1].style.blob.melt_k > 0.0, "typed GlassSearch must expand results blob");

        let inp_empty = GlassInput::new(RectF::new(10.0, 130.0, 200.0, 40.0), "Name", "", false);
        inp_empty.render(&mut frame);
        assert_eq!(frame.panels[2].style.droplets[0].radius, 0.0);

        let inp_filled = GlassInput::new(RectF::new(10.0, 190.0, 200.0, 40.0), "Name", "Glass", false);
        inp_filled.render(&mut frame);
        assert!(frame.panels[3].style.droplets[0].radius > 5.0);
    }

    #[test]
    fn sweep_gather_and_run_complete_cleanly() {
        let mut swp = GlassSweep::new(SweepOrigin::Center, [720.0, 450.0], SweepPalettePreset::Candy);
        swp.trigger_with_gather(SweepOrigin::Center, [720.0, 450.0]);
        assert!(matches!(swp.phase, SweepPhase::Gather { .. }));
        assert_eq!(swp.to_params().origin_mode, 5, "Gather phase must emit Pass 5 mode 5");
        // Advance past gather_duration_sec (~0.36s = 22 frames) into Run phase
        for _ in 0..30 {
            swp.step(1.0 / 60.0);
        }
        assert!(matches!(swp.phase, SweepPhase::Run));
        for _ in 0..100 {
            swp.step(1.0 / 60.0);
        }
        assert!(!swp.active);
        assert_eq!(swp.phase, SweepPhase::Idle);
        assert_eq!(swp.progress, 1.0);
    }

    #[test]
    fn optical_typography_loads_and_renders_cleanly() {
        let mut painter = KitPainter::new();
        // 若本机已安装本地光学字体则验证文本/标题族自动切换，未安装商业字体的洁净 CI/Debian 环境则优雅走系统回退字体
        if let Some(text_fam) = painter.text_family_name() {
            assert!(!text_fam.is_empty());
            assert!(
                painter.display_family_name().is_some(),
                "display optical family must resolve whenever a primary text family is present"
            );
        }
        let mut px = Pixmap::new(320, 120).unwrap();
        painter.draw_text_left(
            &mut px,
            "Liquid Glass Text 14pt",
            10.0,
            12.0,
            280.0,
            14.0,
            true,
            tiny_skia::Color::BLACK,
        );
        painter.draw_text_left(
            &mut px,
            "Display Heading 28pt",
            10.0,
            46.0,
            300.0,
            28.0,
            true,
            tiny_skia::Color::BLACK,
        );
        assert!(
            px.data().iter().any(|&b| b > 0),
            "Optical or fallback system glyphs must rasterize non-empty pixels"
        );
    }

    #[test]
    fn text_bitmap_lru_cache_hits_across_color_and_alpha_changes() {
        let mut painter = KitPainter::with_config(KitPainterConfig {
            font_mode: FontLoadMode::SfProFast,
            text_cache_mb: 8,
            prewarm_glyphs: true,
        });
        let mut px = Pixmap::new(320, 100).unwrap();
        // First draw misses cache and populates 1B/px coverage mask
        painter.draw_text_left(
            &mut px,
            "Liquid Glass 120Hz",
            10.0,
            10.0,
            260.0,
            14.0,
            true,
            tiny_skia::Color::from_rgba8(20, 24, 30, 255),
        );
        let s1 = painter.text_cache_stats();
        assert_eq!(s1.misses, 1);
        assert_eq!(s1.hits, 0);

        // Second draw with DIFFERENT color & translucent alpha must still hit cache!
        painter.draw_text_left(
            &mut px,
            "Liquid Glass 120Hz",
            10.0,
            40.0,
            260.0,
            14.0,
            true,
            tiny_skia::Color::from_rgba8(245, 248, 255, 160),
        );
        let s2 = painter.text_cache_stats();
        assert_eq!(s2.hits, 1, "alpha-mask LRU must hit even when color/alpha changes");
        assert_eq!(s2.misses, 1);
    }

    #[test]
    fn retained_layer_cache_restores_dirty_regions_bit_exact() {
        let mut cache = RetainedLayerCache::new(true);
        let mut u_cached = Pixmap::new(320, 200).unwrap();
        let mut o_cached = Pixmap::new(320, 200).unwrap();
        let mut p_cached = Vec::new();

        let draw_static = |u: &mut Pixmap, o: &mut Pixmap, _p: &mut Vec<smithay_liquid_glass::PendingGlassPanel>| {
            KitPainter::fill_rounded_rect(
                u,
                RectF::new(10.0, 10.0, 300.0, 180.0),
                16.0,
                tiny_skia::Color::from_rgba8(230, 236, 246, 255),
            );
            KitPainter::fill_circle(
                o,
                40.0,
                40.0,
                16.0,
                tiny_skia::Color::from_rgba8(59, 130, 246, 255),
            );
        };

        // Frame 1: dynamic widget at rect A
        let rect_a = RectF::new(100.0, 60.0, 48.0, 32.0);
        let hit1 = cache.prepare_frame(42, &mut u_cached, &mut o_cached, &mut p_cached, draw_static);
        assert!(!hit1);
        KitPainter::fill_rounded_rect(
            &mut o_cached,
            rect_a,
            8.0,
            tiny_skia::Color::from_rgba8(255, 107, 53, 255),
        );
        let dmg1 = cache.finish_frame(hit1, &[rect_a], 320, 200);
        assert_eq!(dmg1.len(), 1);
        assert_eq!(dmg1[0].width, 320);

        // Frame 2: dynamic widget moves to rect B -> incremental restore must erase A and draw B bit-exact!
        let rect_b = RectF::new(180.0, 90.0, 48.0, 32.0);
        let hit2 = cache.prepare_frame(42, &mut u_cached, &mut o_cached, &mut p_cached, draw_static);
        assert!(hit2);
        KitPainter::fill_rounded_rect(
            &mut o_cached,
            rect_b,
            8.0,
            tiny_skia::Color::from_rgba8(16, 185, 129, 255),
        );
        let dmg2 = cache.finish_frame(hit2, &[rect_b], 320, 200);
        assert!(!dmg2.is_empty());
        assert!(cache.stats().last_damage_area_pct < 15.0);

        // Compare bit-for-bit against clean full scratch render of Frame 2
        let mut u_ref = Pixmap::new(320, 200).unwrap();
        let mut o_ref = Pixmap::new(320, 200).unwrap();
        let mut p_ref = Vec::new();
        draw_static(&mut u_ref, &mut o_ref, &mut p_ref);
        KitPainter::fill_rounded_rect(
            &mut o_ref,
            rect_b,
            8.0,
            tiny_skia::Color::from_rgba8(16, 185, 129, 255),
        );
        assert_eq!(u_cached.data(), u_ref.data(), "underlay must match full render bit-for-bit");
        assert_eq!(o_cached.data(), o_ref.data(), "overlay must match full render bit-for-bit");
    }

    #[test]
    fn dmabuf_client_negotiation_falls_back_gracefully_to_shm() {
        use smithay_liquid_glass::DmaBufMode;

        let mut caps = DmaBufClientCapabilities::default();
        assert_eq!(caps.negotiate_transport(DmaBufMode::Auto), BufferTransport::WlShmPooled);
        assert_eq!(caps.negotiate_transport(DmaBufMode::ForceOn), BufferTransport::WlShmPooled);

        assert!(caps.observe_registry_global(7, "zwp_linux_dmabuf_v1", 3));
        caps.record_format_modifier(CLIENT_DRM_FORMAT_ARGB8888, CLIENT_DRM_MOD_LINEAR);
        assert_eq!(caps.negotiate_transport(DmaBufMode::Auto), BufferTransport::DmaBufZeroCopy);
        assert_eq!(caps.negotiate_transport(DmaBufMode::ForceShm), BufferTransport::WlShmPooled);
    }

    #[test]
    fn six_domain_precision_invalidation_prevents_stale_cache_reuse() {
        let mut tracker = InvalidationTracker::new(240, 160, 1.0);
        let mut cache = RetainedLayerCache::new(true);
        let mut u = Pixmap::new(240, 160).unwrap();
        let mut o = Pixmap::new(240, 160).unwrap();
        let mut panels = Vec::new();
        let mut sweep = None;
        let mut static_builds = 0u32;

        // Initial build
        let r0 = cache.render_three_layers(
            &mut (),
            tracker.static_stamp(),
            tracker.dynamic_version(),
            tracker.transient_version(),
            &mut u,
            &mut o,
            &mut panels,
            &mut sweep,
            |_, su, _so, _p| {
                static_builds += 1;
                KitPainter::fill_rounded_rect(
                    su,
                    RectF::new(0.0, 0.0, 240.0, 160.0),
                    0.0,
                    tiny_skia::Color::from_rgba8(10, 20, 30, 255),
                );
            },
            |_, _du, _do, _p, _sw| Vec::new(),
            |_, _tu, _to, _p| Vec::new(),
        );
        assert!(!r0.static_hit);
        assert_eq!(static_builds, 1);

        // Mutate EACH of the 6 static domains independently and verify exact invalidation mask + fresh pixels
        let domains = [
            (InvalidationDomain::Geometry, InvalidationMask::GEOMETRY, 40u8),
            (InvalidationDomain::Style, InvalidationMask::STYLE, 80u8),
            (InvalidationDomain::Content, InvalidationMask::CONTENT, 120u8),
            (InvalidationDomain::Font, InvalidationMask::FONT, 160u8),
            (InvalidationDomain::Scale, InvalidationMask::SCALE, 200u8),
            (InvalidationDomain::Background, InvalidationMask::BACKGROUND, 240u8),
        ];
        for (idx, (domain, expected_bit, color_r)) in domains.into_iter().enumerate() {
            tracker.bump(domain);
            let res = cache.render_three_layers(
                &mut (),
                tracker.static_stamp(),
                tracker.dynamic_version(),
                tracker.transient_version(),
                &mut u,
                &mut o,
                &mut panels,
                &mut sweep,
                |_, su, _so, _p| {
                    static_builds += 1;
                    KitPainter::fill_rounded_rect(
                        su,
                        RectF::new(10.0, 10.0, 40.0, 40.0),
                        0.0,
                        tiny_skia::Color::from_rgba8(color_r, 50, 90, 255),
                    );
                },
                |_, _du, _do, _p, _sw| Vec::new(),
                |_, _tu, _to, _p| Vec::new(),
            );
            assert!(
                !res.static_hit,
                "Domain {domain:?} must invalidate Static Layer cache"
            );
            assert!(
                res.invalidation.contains(expected_bit),
                "Expected invalidation bit {expected_bit}, got {}",
                res.invalidation
            );
            assert_eq!(static_builds, (idx + 2) as u32);
            // Verify pixel at (20, 20) updated to new color_r (zero stale pixel reuse!)
            let off = (20 * 240 + 20) * 4;
            assert_eq!(u.data()[off], color_r, "Stale pixel reused for {domain:?}");
        }
    }

    #[test]
    fn three_layer_separation_static_dynamic_transient_bit_exact() {
        let mut tracker = InvalidationTracker::new(320, 200, 1.0);
        let mut cache = RetainedLayerCache::new(true);
        let mut u_c = Pixmap::new(320, 200).unwrap();
        let mut o_c = Pixmap::new(320, 200).unwrap();
        let mut p_c = Vec::new();
        let mut sw_c = None;

        let mut static_calls = 0u32;
        let mut dynamic_calls = 0u32;
        let mut transient_calls = 0u32;

        let paint_static = |su: &mut Pixmap, so: &mut Pixmap, _p: &mut Vec<smithay_liquid_glass::PendingGlassPanel>| {
            KitPainter::fill_rounded_rect(
                su,
                RectF::new(8.0, 8.0, 304.0, 184.0),
                16.0,
                tiny_skia::Color::from_rgba8(30, 50, 80, 255),
            );
            KitPainter::fill_rounded_rect(
                so,
                RectF::new(16.0, 16.0, 100.0, 24.0),
                6.0,
                tiny_skia::Color::from_rgba8(240, 245, 255, 220),
            );
        };

        let paint_dyn = |x: f32, du: &mut Pixmap, do_: &mut Pixmap, sw: &mut Option<smithay_liquid_glass::SweepWaveParams>| -> Vec<RectF> {
            let r = RectF::new(x, 70.0, 48.0, 36.0);
            KitPainter::fill_rounded_rect(du, r, 10.0, tiny_skia::Color::from_rgba8(255, 110, 40, 255));
            KitPainter::fill_rounded_rect(do_, RectF::new(x + 6.0, 76.0, 36.0, 24.0), 6.0, tiny_skia::Color::from_rgba8(255, 255, 255, 210));
            *sw = Some(smithay_liquid_glass::SweepWaveParams {
                active: true,
                progress: x / 320.0,
                ..Default::default()
            });
            vec![r]
        };

        let paint_trans = |cx: f32, cy: f32, to: &mut Pixmap| -> Vec<RectF> {
            let r = RectF::new(cx - 10.0, cy - 10.0, 20.0, 20.0);
            KitPainter::fill_circle(to, cx, cy, 8.0, tiny_skia::Color::from_rgba8(16, 220, 140, 235));
            vec![r]
        };

        // Frame 0: cold miss across all 3 layers
        let r0 = cache.render_three_layers(
            &mut (),
            tracker.static_stamp(),
            tracker.dynamic_version(),
            tracker.transient_version(),
            &mut u_c,
            &mut o_c,
            &mut p_c,
            &mut sw_c,
            |_, su, so, p| { static_calls += 1; paint_static(su, so, p); },
            |_, du, do_, _p, sw| { dynamic_calls += 1; paint_dyn(40.0, du, do_, sw) },
            |_, _tu, to, _p| { transient_calls += 1; paint_trans(60.0, 88.0, to) },
        );
        assert!(!r0.static_hit && !r0.dynamic_hit);
        assert_eq!((static_calls, dynamic_calls, transient_calls), (1, 1, 1));

        // Frame 1: ONLY Dynamic changes (Sweep/spring moves 40 -> 140) -> Static MUST hit!
        tracker.bump(InvalidationDomain::Dynamic);
        let r1 = cache.render_three_layers(
            &mut (),
            tracker.static_stamp(),
            tracker.dynamic_version(),
            tracker.transient_version(),
            &mut u_c,
            &mut o_c,
            &mut p_c,
            &mut sw_c,
            |_, su, so, p| { static_calls += 1; paint_static(su, so, p); },
            |_, du, do_, _p, sw| { dynamic_calls += 1; paint_dyn(140.0, du, do_, sw) },
            |_, _tu, to, _p| { transient_calls += 1; paint_trans(60.0, 88.0, to) },
        );
        assert!(r1.static_hit && !r1.dynamic_hit);
        assert_eq!((static_calls, dynamic_calls, transient_calls), (1, 2, 2));
        assert!((sw_c.unwrap().progress - 140.0 / 320.0).abs() < 1e-5);

        // Frame 2: ONLY Transient changes (cursor moves 60,88 -> 240,140) -> BOTH Static AND Dynamic MUST hit!
        tracker.bump(InvalidationDomain::Transient);
        let r2 = cache.render_three_layers(
            &mut (),
            tracker.static_stamp(),
            tracker.dynamic_version(),
            tracker.transient_version(),
            &mut u_c,
            &mut o_c,
            &mut p_c,
            &mut sw_c,
            |_, su, so, p| { static_calls += 1; paint_static(su, so, p); },
            |_, du, do_, _p, sw| { dynamic_calls += 1; paint_dyn(140.0, du, do_, sw) },
            |_, _tu, to, _p| { transient_calls += 1; paint_trans(240.0, 140.0, to) },
        );
        assert!(r2.static_hit && r2.dynamic_hit && !r2.transient_hit);
        assert_eq!((static_calls, dynamic_calls, transient_calls), (1, 2, 3));
        assert!(r2.damage_area_pct < 5.0, "cursor-only transient damage should be tiny");

        // Compare Frame 2 bit-for-bit against fresh full scratch render!
        let mut u_ref = Pixmap::new(320, 200).unwrap();
        let mut o_ref = Pixmap::new(320, 200).unwrap();
        let mut p_ref = Vec::new();
        let mut sw_ref = None;
        paint_static(&mut u_ref, &mut o_ref, &mut p_ref);
        let _ = paint_dyn(140.0, &mut u_ref, &mut o_ref, &mut sw_ref);
        let _ = paint_trans(240.0, 140.0, &mut o_ref);
        assert_eq!(u_c.data(), u_ref.data(), "3-layer underlay mismatch after transient move");
        assert_eq!(o_c.data(), o_ref.data(), "3-layer overlay mismatch after transient move");
        assert_eq!(sw_c.unwrap().progress, sw_ref.unwrap().progress);

        // Frame 3: completely idle -> all 3 layers hit, 0% damage!
        let r3 = cache.render_three_layers(
            &mut (),
            tracker.static_stamp(),
            tracker.dynamic_version(),
            tracker.transient_version(),
            &mut u_c,
            &mut o_c,
            &mut p_c,
            &mut sw_c,
            |_, su, so, p| { static_calls += 1; paint_static(su, so, p); },
            |_, du, do_, _p, sw| { dynamic_calls += 1; paint_dyn(140.0, du, do_, sw) },
            |_, _tu, to, _p| { transient_calls += 1; paint_trans(240.0, 140.0, to) },
        );
        assert!(r3.static_hit && r3.dynamic_hit && r3.transient_hit);
        assert!(r3.damage_rects.is_empty());
        assert_eq!((static_calls, dynamic_calls, transient_calls), (1, 2, 3));
    }

    fn alpha_centroid_and_mass(px: &Pixmap) -> (f64, f64, f64) {
        let w = px.width() as usize;
        let h = px.height() as usize;
        let data = px.data();
        let mut sum_a = 0.0f64;
        let mut sum_x = 0.0f64;
        let mut sum_y = 0.0f64;
        for y in 0..h {
            for x in 0..w {
                let a = data[(y * w + x) * 4 + 3] as f64;
                if a > 0.0 {
                    sum_a += a;
                    sum_x += (x as f64) * a;
                    sum_y += (y as f64) * a;
                }
            }
        }
        (sum_x / sum_a.max(1.0), sum_y / sum_a.max(1.0), sum_a)
    }

    #[test]
    fn subpixel_marquee_blitter_transfers_energy_smoothly_across_fractional_shifts() {
        let mut painter = KitPainter::new();
        let clip = RectF::new(0.0, 0.0, 260.0, 48.0);
        let mut centroids = Vec::new();
        let mut masses = Vec::new();
        for step in 0..=4 {
            let mut px = Pixmap::new(260, 48).unwrap();
            let fx = 24.0 + step as f32 * 0.25;
            painter.draw_text_clipped_subpixel(
                &mut px,
                "LIQUID GLASS",
                fx,
                14.0,
                11.5,
                true,
                tiny_skia::Color::WHITE,
                clip,
            );
            let (cx, _, mass) = alpha_centroid_and_mass(&px);
            assert!(mass > 500.0, "subpixel marquee text must rasterize visible ink");
            centroids.push(cx);
            masses.push(mass);
        }
        // Horizontal centroid must advance smoothly by ~0.25px per step (eliminating 0/1px integer stepping)
        for i in 0..4 {
            let dx = centroids[i + 1] - centroids[i];
            assert!(
                (dx - 0.25).abs() < 0.06,
                "subpixel step {i} shifted centroid by {dx:.4}px (expected ~0.25px)"
            );
            let mass_rel = (masses[i + 1] - masses[0]).abs() / masses[0];
            assert!(
                mass_rel < 0.03,
                "subpixel shift {i} altered total ink energy by {:.2}%",
                mass_rel * 100.0
            );
        }
    }

    fn alpha_x_span(px: &Pixmap) -> (usize, usize) {
        let w = px.width() as usize;
        let h = px.height() as usize;
        let data = px.data();
        let mut min_x = w;
        let mut max_x = 0usize;
        for y in 0..h {
            for x in 0..w {
                if data[(y * w + x) * 4 + 3] > 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                }
            }
        }
        (min_x, max_x)
    }

    #[test]
    fn drum_row_vertical_foreshortening_keeps_horizontal_centroid_locked() {
        let mut painter = KitPainter::new();
        let clip = RectF::new(0.0, 0.0, 180.0, 64.0);
        let scales = [1.0f32, 0.90, 0.78, 0.62, 0.50];
        let mut base_span: Option<(usize, usize)> = None;
        let mut base_cx: Option<f64> = None;
        for &sy in &scales {
            let mut px = Pixmap::new(180, 64).unwrap();
            painter.draw_text_drum_row(
                &mut px,
                "42",
                90.0,
                32.0,
                16.5,
                true,
                sy,
                tiny_skia::Color::WHITE,
                clip,
            );
            let span = alpha_x_span(&px);
            let (cx, _, mass) = alpha_centroid_and_mass(&px);
            assert!(mass > 100.0);
            if let Some(s0) = base_span {
                assert_eq!(
                    span, s0,
                    "DateReel horizontal ink span must stay strictly 0px locked at scale_y={sy}"
                );
            } else {
                base_span = Some(span);
            }
            if let Some(c0) = base_cx {
                assert!(
                    (cx - c0).abs() < 0.25,
                    "DateReel horizontal centroid drifted by {:.4}px at scale_y={sy}",
                    (cx - c0).abs()
                );
            } else {
                base_cx = Some(cx);
            }
        }
    }

    #[test]
    fn date_reel_wrap_around_takes_shortest_arc_without_backward_snap() {
        let mut reel =
            GlassDateReel::with_mode(RectF::new(0.0, 0.0, 260.0, 176.0), DateReelMode::Time, 1, 12);
        let len = reel.columns[0].len() as f32;
        assert!(len >= 12.0);
        reel.set_column_offset(0, len - 0.18);
        reel.step_column_by(0, 1); // wraps target cleanly to 0 across boundary
        let mut min_dist_to_boundary = f32::MAX;
        for _ in 0..120 {
            reel.step(1.0 / 60.0);
            let off = reel.offsets[0];
            // Offset must stay near boundary (either > len-1.0 or < 1.0), never snapping backward through mid-column!
            let dist = off.min(len - off);
            min_dist_to_boundary = min_dist_to_boundary.min(dist);
            assert!(
                dist < 1.2,
                "wrap-around jumped backward to off={off:.3} (len={len})"
            );
        }
        assert!(min_dist_to_boundary < 0.05);
    }

    #[test]
    fn glass_tabs_relies_on_vulkan_optical_magnification_without_cpu_size_jump() {
        let mut painter = KitPainter::new();
        let mut underlay = Pixmap::new(400, 100).unwrap();
        let mut overlay = Pixmap::new(400, 100).unwrap();
        let mut panels = Vec::new();
        let mut sweep = None;
        let mut frame = GlassFrameBuilder {
            palette: GlassPalette::light(),
            painter: &mut painter,
            underlay: &mut underlay,
            overlay: &mut overlay,
            panels: &mut panels,
            sweep: &mut sweep,
            pointer_pos: (200.0, 50.0),
        };
        let mut tabs = GlassTabs::new(
            vec!["Prism".into(), "Dome".into(), "Caustic".into()],
            RectF::new(20.0, 20.0, 360.0, 44.0),
            2,
        );
        tabs.press_spring.snap(0.95);
        tabs.thumb_pos.value = 1.6;
        tabs.render(&mut frame);
        let lens = panels
            .last()
            .expect("GlassTabs must emit active liquid-glass lens panel");
        assert!(
            lens.style.magnification >= 0.18,
            "Active GlassTabs lens must use optical magnification >= 0.18 (got {})",
            lens.style.magnification
        );
    }
}

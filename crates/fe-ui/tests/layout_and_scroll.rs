use core::time::Duration;

use fe_ui::testing::{TestApp, TestConfig};
use fe_ui::{
    App, CrossAlign, Direction, Family, FontSet, Id, Length, MainAlign, Modifiers, Point, RectF,
    ScrollOptions, ScrollPhysics, ScrollState, Size, StackLayout, Ui, Vec2, exp_neg_f32,
    flex_sizes, key,
};

fn plex_fonts() -> FontSet {
    let mut fonts = FontSet::new();
    let regular: &[u8] = include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Regular.ttf");
    let semibold: &[u8] =
        include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-SemiBold.ttf");
    let _ = fonts.add(Family::Sans, regular);
    let _ = fonts.add(Family::Sans, semibold);
    fonts
}

#[test]
fn exp_neg_f32_matches_reference_values() {
    assert_eq!(exp_neg_f32(0.0), 1.0);
    assert_eq!(exp_neg_f32(-5.0), 1.0);
    assert_eq!(exp_neg_f32(100.0), 0.0);
    assert_eq!(exp_neg_f32(f32::INFINITY), 0.0);
    assert_eq!(exp_neg_f32(f32::NAN), 0.0);

    for &(x, expected) in &[
        (0.5_f32, (-0.5_f64).exp() as f32),
        (1.0_f32, (-1.0_f64).exp() as f32),
        (2.5_f32, (-2.5_f64).exp() as f32),
        (7.5_f32, (-7.5_f64).exp() as f32),
        (15.0_f32, (-15.0_f64).exp() as f32),
    ] {
        let got = exp_neg_f32(x);
        let rel = (got - expected).abs() / expected.max(1e-12);
        assert!(
            rel < 1e-5,
            "exp_neg_f32({x}) = {got}, expected {expected} (rel err {rel})"
        );
    }
}

#[test]
fn flex_sizes_resolves_mixed_lengths_accurately() {
    let specs = [
        Length::Fixed(100.0),
        Length::Fill(1.0),
        Length::Fill(2.0),
        Length::Auto,
    ];
    let intrinsics = [0.0, 0.0, 0.0, 70.0];
    // total=500, gap=10 -> 3 gaps = 30 -> avail=470; fixed+auto=170 -> remaining=300 -> Fill(1)=100, Fill(2)=200
    let sizes = flex_sizes(500.0, 10.0, &specs, &intrinsics);
    assert_eq!(sizes.len(), 4);
    assert!((sizes[0] - 100.0).abs() < 1e-3);
    assert!((sizes[1] - 100.0).abs() < 1e-3);
    assert!((sizes[2] - 200.0).abs() < 1e-3);
    assert!((sizes[3] - 70.0).abs() < 1e-3);

    // Fraction + Fill
    let frac_specs = [Length::Fraction(0.25), Length::Fill(1.0)];
    let frac_sizes = flex_sizes(410.0, 10.0, &frac_specs, &[]);
    assert!((frac_sizes[0] - 100.0).abs() < 1e-3);
    assert!((frac_sizes[1] - 300.0).abs() < 1e-3);
}

#[test]
fn flex_row_flex_column_and_wrap_row_position_children_on_first_frame() {
    #[derive(Default)]
    struct FlexWrapApp {
        row_slots: Vec<RectF>,
        col_slots: Vec<RectF>,
        wrap_rects: Vec<RectF>,
        clicked_wrap: Option<usize>,
    }

    impl App for FlexWrapApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            self.row_slots.clear();
            self.col_slots.clear();
            self.wrap_rects.clear();

            ui.flex_row(
                &[Length::Fixed(80.0), Length::Fill(1.0), Length::Fill(2.0)],
                |ui, idx, slot| {
                    self.row_slots.push(slot);
                    ui.button(&format!("Slot {idx}"));
                },
            );

            ui.flex_column(
                120.0,
                &[Length::Fixed(30.0), Length::Fill(1.0)],
                |ui, idx, slot| {
                    self.col_slots.push(slot);
                    ui.label(&format!("Band {idx}"));
                },
            );

            let chips = [
                Size::new(110.0, 28.0),
                Size::new(110.0, 28.0),
                Size::new(110.0, 28.0),
                Size::new(110.0, 28.0),
            ];
            ui.wrap_row(&chips, 8.0, 8.0, |ui, idx, rect| {
                self.wrap_rects.push(rect);
                if ui.button(&format!("Chip {idx}")).clicked {
                    self.clicked_wrap = Some(idx);
                }
            });
        }
    }

    // Window width 360 - 32 padding = 328 available width.
    let cfg = TestConfig::new(360.0, 340.0).fonts(plex_fonts());
    let mut app = TestApp::new(FlexWrapApp::default(), cfg).expect("app builds");

    let s = app.app();
    assert_eq!(s.row_slots.len(), 3);
    assert!((s.row_slots[0].w - 80.0).abs() < 0.5);
    assert!(s.row_slots[2].w > s.row_slots[1].w * 1.9);
    assert!(s.row_slots[1].x > s.row_slots[0].right());
    assert!(s.row_slots[2].x > s.row_slots[1].right());

    assert_eq!(s.col_slots.len(), 2);
    assert!((s.col_slots[0].h - 30.0).abs() < 0.5);
    assert!(s.col_slots[1].h > 75.0);

    // 328px fits two 110px chips + 8px gap = 228px, third wraps to line 2.
    assert_eq!(s.wrap_rects.len(), 4);
    assert!((s.wrap_rects[0].y - s.wrap_rects[1].y).abs() < 0.5);
    assert!(s.wrap_rects[2].y > s.wrap_rects[0].bottom());
    assert!((s.wrap_rects[2].y - s.wrap_rects[3].y).abs() < 0.5);

    app.click_label("Chip 3").expect("chip 3 clickable");
    assert_eq!(app.app().clicked_wrap, Some(3));
}

#[test]
fn row_with_supports_main_and_cross_alignment_without_truncating_tall_items() {
    #[derive(Default)]
    struct AlignApp {
        end_rects: Vec<RectF>,
        between_rects: Vec<RectF>,
        mixed_short: RectF,
        mixed_tall: RectF,
    }

    impl App for AlignApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            self.end_rects.clear();
            self.between_rects.clear();

            ui.row_with(StackLayout::row(8.0).main_align(MainAlign::End), |ui| {
                self.end_rects.push(ui.allocate(Size::new(60.0, 24.0)));
                self.end_rects.push(ui.allocate(Size::new(60.0, 24.0)));
            });

            ui.row_with(
                StackLayout::row(8.0).main_align(MainAlign::SpaceBetween),
                |ui| {
                    self.between_rects.push(ui.allocate(Size::new(50.0, 24.0)));
                    self.between_rects.push(ui.allocate(Size::new(50.0, 24.0)));
                },
            );

            ui.row_with(
                StackLayout::row(8.0).cross_align(CrossAlign::Center),
                |ui| {
                    self.mixed_short = ui.allocate(Size::new(60.0, 20.0));
                    self.mixed_tall = ui.allocate(Size::new(60.0, 80.0));
                },
            );
        }
    }

    let cfg = TestConfig::new(400.0, 300.0).fonts(plex_fonts());
    let mut app = TestApp::new(AlignApp::default(), cfg).expect("app builds");
    // Converge immediate-mode alignment memory.
    app.step();

    let s = app.app();
    // Window width 400, right padding 16 -> right edge is 384.
    assert!(
        (s.end_rects[1].right() - 384.0).abs() < 1.0,
        "End-aligned items should reach right edge: {:?}",
        s.end_rects
    );
    assert!(
        (s.between_rects[0].x - 16.0).abs() < 1.0
            && (s.between_rects[1].right() - 384.0).abs() < 1.0,
        "SpaceBetween should pin items to edges: {:?}",
        s.between_rects
    );
    assert!((s.mixed_tall.h - 80.0).abs() < 0.5);
    assert!(
        (s.mixed_short.center().y - s.mixed_tall.center().y).abs() < 1.0,
        "Short child should vertically center against tall sibling: short={:?}, tall={:?}",
        s.mixed_short,
        s.mixed_tall
    );
}

#[test]
fn kinetic_scrolling_coasts_on_ticks_and_respects_reduce_motion() {
    #[derive(Default)]
    struct KineticApp {
        last_scroll: ScrollState,
    }

    impl App for KineticApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let id = ui.make_id("kinetic_scroll");
            self.last_scroll = ui.scroll_area(id, Size::new(300.0, 120.0), |ui| {
                for i in 0..40 {
                    ui.label(&format!("Row number {i}"));
                }
            });
        }
    }

    // 1. Normal motion: wheel flick should coast further across ticks and then settle.
    let cfg = TestConfig::new(360.0, 220.0).fonts(plex_fonts());
    let mut app = TestApp::new(KineticApp::default(), cfg).expect("app builds");
    app.move_to(120.0, 80.0);
    app.scroll(0.0, -40.0);
    let after_wheel = app.app().last_scroll.offset.y;
    assert!(
        after_wheel >= 39.0,
        "immediate wheel delta applied: {after_wheel}"
    );

    for _ in 0..20 {
        app.advance_time(Duration::from_millis(16));
    }
    let after_coast = app.app().last_scroll.offset.y;
    assert!(
        after_coast > after_wheel + 10.0,
        "kinetic inertia should coast beyond initial wheel delta: {after_wheel} -> {after_coast}"
    );
    assert!(app.assert_damage_matches_full().is_ok());

    // Continue advancing until physics settles.
    for _ in 0..80 {
        app.advance_time(Duration::from_millis(16));
    }
    let settled = app.app().last_scroll.offset.y;
    app.advance_time(Duration::from_millis(16));
    assert!(
        (app.app().last_scroll.offset.y - settled).abs() < 0.01,
        "kinetic scroll must settle to rest"
    );

    // 2. Reduced motion: wheel moves immediately, zero coast on ticks.
    let cfg_rm = TestConfig::new(360.0, 220.0)
        .reduce_motion(true)
        .fonts(plex_fonts());
    let mut app_rm = TestApp::new(KineticApp::default(), cfg_rm).expect("app builds");
    app_rm.move_to(120.0, 80.0);
    app_rm.scroll(0.0, -40.0);
    let rm_initial = app_rm.app().last_scroll.offset.y;
    for _ in 0..10 {
        app_rm.advance_time(Duration::from_millis(16));
    }
    assert!(
        (app_rm.app().last_scroll.offset.y - rm_initial).abs() < 0.01,
        "reduce_motion must disable kinetic coasting"
    );
}

#[test]
fn scrollbar_drag_track_jump_horizontal_and_keyboard_scroll() {
    #[derive(Default)]
    struct ScrollControlsApp {
        scroll: ScrollState,
        scroll_id: Id,
        button_clicks: u32,
        focus_requested: bool,
    }

    impl App for ScrollControlsApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let id = ui.make_id("controls_scroll");
            self.scroll_id = id;
            if self.focus_requested {
                ui.request_focus(id);
                self.focus_requested = false;
            }
            let opts = ScrollOptions::both().kinetic(false).content_width(600.0);
            self.scroll = ui.scroll_area_with(id, Size::new(260.0, 120.0), opts, |ui| {
                for i in 0..24 {
                    if ui.button(&format!("Wide Item {i}")).clicked {
                        self.button_clicks += 1;
                    }
                }
            });
        }
    }

    let cfg = TestConfig::new(340.0, 220.0).fonts(plex_fonts());
    let mut app = TestApp::new(ScrollControlsApp::default(), cfg).expect("app builds");
    let scroll_rect = RectF::new(16.0, 16.0, 260.0, 120.0);
    let metrics = fe_ui::Theme::default().metrics;
    let corner = metrics.scrollbar_width + 2.0;
    let (v_track, v_thumb) = app
        .app()
        .scroll
        .vertical_scrollbar(
            scroll_rect,
            metrics.scrollbar_width,
            2.0,
            metrics.scrollbar_min_thumb,
            corner,
        )
        .expect("vertical scrollbar visible");

    // Drag vertical scrollbar thumb downward.
    app.drag(
        Point::new(v_thumb.center().x, v_thumb.center().y),
        Point::new(v_thumb.center().x, v_thumb.center().y + 30.0),
    );
    app.step();
    let after_drag = app.app().scroll.offset.y;
    assert!(
        after_drag > 50.0,
        "dragging scrollbar thumb should scroll: {after_drag}"
    );
    assert_eq!(
        app.app().button_clicks,
        0,
        "dragging scrollbar must not trigger buttons underneath"
    );

    // Click track below thumb to jump one page.
    let before_jump = app.app().scroll.offset.y;
    app.click_at(v_track.center().x, v_track.bottom() - 4.0);
    app.step();
    assert!(
        app.app().scroll.offset.y > before_jump + 40.0,
        "clicking below thumb should jump a page"
    );

    // Horizontal wheel scrolling.
    app.move_to(scroll_rect.center().x, scroll_rect.center().y);
    app.scroll(-60.0, 0.0);
    app.step();
    assert!(
        app.app().scroll.offset.x >= 59.0,
        "horizontal scroll delta should advance offset.x: {}",
        app.app().scroll.offset.x
    );

    // Keyboard scroll when focused: Home returns to top, End jumps to bottom, PageUp/PageDown move.
    app.app_mut().focus_requested = true;
    app.step();
    app.press_key(key::KEY_HOME, Modifiers::NONE);
    assert!(app.app().scroll.offset.y < 0.5);
    app.press_key(key::KEY_END, Modifiers::NONE);
    assert!((app.app().scroll.offset.y - app.app().scroll.max_offset().y).abs() < 1.0);
    app.press_key(key::KEY_PAGEUP, Modifiers::NONE);
    assert!(app.app().scroll.offset.y < app.app().scroll.max_offset().y - 50.0);
    assert!(app.assert_damage_matches_full().is_ok());
}

#[test]
fn virtual_list_hundred_thousand_rows_and_navigate_list() {
    #[derive(Default)]
    struct BigListApp {
        selected: usize,
        visible_drawn: usize,
        list_id: Id,
        focus_list: bool,
    }

    impl App for BigListApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            let id = ui.make_id("huge_list");
            self.list_id = id;
            if self.focus_list {
                ui.request_focus(id);
                self.focus_list = false;
            }
            ui.navigate_list(id, &mut self.selected, 100_000, 10);
            let mut drawn = 0;
            ui.virtual_list(id, 100_000, 28.0, 168.0, |ui, idx, _rect| {
                drawn += 1;
                ui.label(&format!("Entry #{idx}"));
            });
            self.visible_drawn = drawn;
        }
    }

    let cfg = TestConfig::new(400.0, 240.0).fonts(plex_fonts());
    let mut app = TestApp::new(BigListApp::default(), cfg).expect("app builds");
    assert!(
        app.app().visible_drawn <= 10,
        "virtual_list must draw only visible rows, drew {}",
        app.app().visible_drawn
    );

    app.app_mut().focus_list = true;
    app.step();
    app.press_key(key::KEY_DOWN, Modifiers::NONE);
    assert_eq!(app.app().selected, 1);
    app.press_key(key::KEY_PAGEDOWN, Modifiers::NONE);
    assert_eq!(app.app().selected, 11);
    app.press_key(key::KEY_END, Modifiers::NONE);
    assert_eq!(app.app().selected, 99_999);
    app.press_key(key::KEY_HOME, Modifiers::NONE);
    assert_eq!(app.app().selected, 0);

    // Scroll with wheel and verify kinetic step + damage match.
    app.move_to(120.0, 80.0);
    app.scroll(0.0, -56.0);
    app.advance_time(Duration::from_millis(16));
    assert!(app.assert_damage_matches_full().is_ok());

    // Direct unit check on ScrollPhysics clamping against boundaries.
    let mut phys = ScrollPhysics::new();
    let mut st = ScrollState {
        offset: Vec2::ZERO,
        content_size: Size::new(200.0, 400.0),
        viewport_size: Size::new(200.0, 200.0),
    };
    phys.impulse(Vec2::new(0.0, -100.0), false);
    phys.step(&mut st, 0.016, false);
    assert_eq!(st.offset.y, 0.0);
    assert_eq!(phys.velocity.y, 0.0);
    let _ = Direction::Vertical;
}

#[test]
fn nested_rows_sibling_panels_and_split_pane_settle_without_repaint_loop() {
    use fe_ui::PanelSide;

    #[derive(Default)]
    struct ComplexLayoutApp {
        left_row_items: Vec<RectF>,
        center_outer_items: Vec<RectF>,
        center_nested_items: Vec<RectF>,
        split_left_items: Vec<RectF>,
        split_right_items: Vec<RectF>,
    }

    impl App for ComplexLayoutApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            self.left_row_items.clear();
            self.center_outer_items.clear();
            self.center_nested_items.clear();
            self.split_left_items.clear();
            self.split_right_items.clear();

            ui.panel(PanelSide::Left, 200.0, |ui| {
                ui.row_with(
                    StackLayout::row(6.0)
                        .main_align(MainAlign::SpaceBetween)
                        .cross_align(CrossAlign::Center),
                    |ui| {
                        self.left_row_items.push(ui.allocate(Size::new(40.0, 20.0)));
                        self.left_row_items.push(ui.allocate(Size::new(50.0, 32.0)));
                    },
                );
            });

            ui.panel(PanelSide::Center, 0.0, |ui| {
                ui.row_with(
                    StackLayout::row(8.0)
                        .main_align(MainAlign::SpaceBetween)
                        .cross_align(CrossAlign::Center),
                    |ui| {
                        self.center_outer_items
                            .push(ui.allocate(Size::new(60.0, 24.0)));
                        let nested_rect = ui.row_with(
                            StackLayout::row(4.0)
                                .main_align(MainAlign::End)
                                .cross_align(CrossAlign::Center),
                            |ui| {
                                self.center_nested_items
                                    .push(ui.allocate(Size::new(30.0, 18.0)));
                                self.center_nested_items
                                    .push(ui.allocate(Size::new(45.0, 30.0)));
                            },
                        );
                        self.center_outer_items.push(nested_rect);
                    },
                );

                let split_id = ui.make_id("nested_split");
                ui.split_pane(
                    split_id,
                    Direction::Horizontal,
                    0.45,
                    |ui| {
                        ui.row_with(
                            StackLayout::row(6.0).main_align(MainAlign::SpaceBetween),
                            |ui| {
                                self.split_left_items
                                    .push(ui.allocate(Size::new(30.0, 22.0)));
                                self.split_left_items
                                    .push(ui.allocate(Size::new(35.0, 22.0)));
                            },
                        );
                    },
                    |ui| {
                        ui.row_with(
                            StackLayout::row(6.0).main_align(MainAlign::SpaceBetween),
                            |ui| {
                                self.split_right_items
                                    .push(ui.allocate(Size::new(55.0, 26.0)));
                                self.split_right_items
                                    .push(ui.allocate(Size::new(45.0, 26.0)));
                            },
                        );
                    },
                );
            });
        }
    }

    let cfg = TestConfig::new(640.0, 360.0).fonts(plex_fonts());
    let mut app = TestApp::new(ComplexLayoutApp::default(), cfg).expect("app builds");
    let drained = app.drain_repaints(10);
    assert!(
        drained < 10,
        "layout must converge without an infinite 0 ms repaint loop (drained {drained})"
    );
    assert_eq!(
        app.repaint_after(),
        None,
        "settled layout should not schedule another repaint"
    );

    let left_before = app.app().left_row_items.clone();
    let outer_before = app.app().center_outer_items.clone();
    let nested_before = app.app().center_nested_items.clone();
    let split_l_before = app.app().split_left_items.clone();
    let split_r_before = app.app().split_right_items.clone();

    // Stepping again must keep every container stable with zero spurious repaints.
    app.step();
    assert_eq!(app.repaint_after(), None);
    assert_eq!(app.app().left_row_items, left_before);
    assert_eq!(app.app().center_outer_items, outer_before);
    assert_eq!(app.app().center_nested_items, nested_before);
    assert_eq!(app.app().split_left_items, split_l_before);
    assert_eq!(app.app().split_right_items, split_r_before);

    // Sibling panels should align independently within their own widths.
    assert!(left_before[1].right() < 220.0);
    assert!(split_l_before[1].x > split_l_before[0].right() + 6.0);
    assert!(split_r_before[1].x > split_r_before[0].right() + 6.0);
    assert!(split_r_before[0].x > split_l_before[1].right());
}

#[test]
fn virtual_list_sanitizes_non_positive_nan_and_fractional_item_height() {
    struct VListHeightApp {
        item_height: f32,
        drawn: Vec<(usize, RectF)>,
        scroll: Option<ScrollState>,
        range_len: usize,
        total_height: f32,
    }

    impl App for VListHeightApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            self.drawn.clear();
            let id = ui.make_id("vl_height_case");
            let range = ui.virtual_list(id, 100, self.item_height, 40.0, |_ui, idx, rect| {
                self.drawn.push((idx, rect));
            });
            self.range_len = range.end_index.saturating_sub(range.first_index);
            self.total_height = range.total_height;
            self.scroll = ui.scroll_state(id);
        }
    }

    for &bad_h in &[0.0_f32, -12.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let cfg = TestConfig::new(280.0, 120.0).fonts(plex_fonts());
        let app = TestApp::new(
            VListHeightApp {
                item_height: bad_h,
                drawn: Vec::new(),
                scroll: None,
                range_len: 0,
                total_height: -1.0,
            },
            cfg,
        )
        .expect("app builds");
        assert_eq!(
            app.app().range_len,
            0,
            "bad height {bad_h} should yield empty range"
        );
        assert!(app.app().drawn.is_empty());
        assert_eq!(app.app().total_height, 0.0);
        let scroll = app.app().scroll.expect("scroll state persisted");
        assert_eq!(scroll.content_size.h, 0.0);
        assert_eq!(scroll.max_offset().y, 0.0);
    }

    // Fractional positive item_height (0.5) must be used consistently everywhere.
    let cfg = TestConfig::new(280.0, 120.0).fonts(plex_fonts());
    let app = TestApp::new(
        VListHeightApp {
            item_height: 0.5,
            drawn: Vec::new(),
            scroll: None,
            range_len: 0,
            total_height: 0.0,
        },
        cfg,
    )
    .expect("app builds");
    let scroll = app.app().scroll.expect("scroll state persisted");
    assert!(
        (scroll.content_size.h - 50.0).abs() < 1e-3,
        "100 rows * 0.5 height should produce 50.0 content_size.h, got {}",
        scroll.content_size.h
    );
    assert!((app.app().total_height - 50.0).abs() < 1e-3);
    assert!(!app.app().drawn.is_empty());
    let base_y = app.app().drawn[0].1.y;
    for &(idx, rect) in &app.app().drawn {
        assert!((rect.h - 0.5).abs() < 1e-5);
        assert!((rect.y - (base_y + idx as f32 * 0.5)).abs() < 1e-3);
    }
}

#[test]
fn scroll_physics_non_finite_impulse_invalid_content_width_and_space_alignment() {
    // ScrollPhysics::impulse ignores non-finite deltas instead of poisoning velocity.
    let mut phys = ScrollPhysics::new();
    phys.impulse(Vec2::new(10.0, 20.0), false);
    let saved = phys.velocity;
    phys.impulse(Vec2::new(f32::NAN, 10.0), false);
    assert_eq!(phys.velocity, saved);
    phys.impulse(Vec2::new(10.0, f32::INFINITY), false);
    assert_eq!(phys.velocity, saved);
    phys.impulse(Vec2::new(f32::NEG_INFINITY, 0.0), false);
    assert_eq!(phys.velocity, saved);
    assert!(phys.velocity.x.is_finite() && phys.velocity.y.is_finite());

    // scroll_area_with filters non-finite and negative content_width, and add_space enters items_main_sum.
    #[derive(Default)]
    struct EdgeCasesApp {
        scrolls: Vec<ScrollState>,
        row_rect: RectF,
        end_items: Vec<RectF>,
        center_items: Vec<RectF>,
    }

    impl App for EdgeCasesApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            self.scrolls.clear();
            self.end_items.clear();
            self.center_items.clear();

            for (i, &cw) in [f32::NAN, f32::INFINITY, -80.0_f32].iter().enumerate() {
                let id = ui.make_id(("bad_cw", i));
                let st = ui.scroll_area_with(
                    id,
                    Size::new(180.0, 40.0),
                    ScrollOptions::both().content_width(cw).kinetic(false),
                    |ui| {
                        ui.allocate(Size::new(100.0, 20.0));
                    },
                );
                self.scrolls.push(st);
            }

            self.row_rect = ui.row_with(StackLayout::row(8.0).main_align(MainAlign::End), |ui| {
                self.end_items.push(ui.allocate(Size::new(40.0, 20.0)));
                ui.space(24.0);
                self.end_items.push(ui.allocate(Size::new(50.0, 20.0)));
            });

            ui.row_with(StackLayout::row(8.0).main_align(MainAlign::Center), |ui| {
                self.center_items.push(ui.allocate(Size::new(40.0, 20.0)));
                ui.space(24.0);
                self.center_items.push(ui.allocate(Size::new(40.0, 20.0)));
            });
        }
    }

    let cfg = TestConfig::new(360.0, 280.0).fonts(plex_fonts());
    let mut app = TestApp::new(EdgeCasesApp::default(), cfg).expect("app builds");
    let drained = app.drain_repaints(6);
    assert!(drained < 6, "alignment with space should settle cleanly");
    assert_eq!(app.repaint_after(), None);

    for st in &app.app().scrolls {
        assert!(st.content_size.w.is_finite() && st.content_size.w >= 0.0);
        assert!((st.content_size.w - 100.0).abs() < 1.0);
    }

    let row = app.app().row_rect;
    let end_items = &app.app().end_items;
    assert!(
        (end_items[1].right() - row.right()).abs() < 1.0,
        "MainAlign::End with space(24) should flush last item to right edge: item={:?} row={:?}",
        end_items[1],
        row
    );
    assert!(
        (end_items[1].x - (end_items[0].right() + 24.0 + 8.0)).abs() < 1.0,
        "space(24) + gap(8) should separate items: {:?}",
        end_items
    );

    let center_items = &app.app().center_items;
    let left_margin = center_items[0].x - row.x;
    let right_margin = row.right() - center_items[1].right();
    assert!(
        (left_margin - right_margin).abs() < 1.0,
        "MainAlign::Center with space(24) should balance left ({left_margin}) and right ({right_margin}) margins"
    );
}

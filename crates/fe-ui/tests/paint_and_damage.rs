use std::time::Instant;

use fe_gfx::{ShadowCache, Surface};
use fe_image::Image;
use fe_ui::testing::{TestApp, TestConfig};
use fe_ui::{
    Align, App, Color, DamageTracker, Ellipsis, Family, FontSet, GlyphCache, LayoutOptions,
    PaintList, Painter, Point, RectF, TextStyle, Theme, Ui, Wrap, load_system_fonts,
    render_paint_list,
};

fn plex_fonts() -> FontSet {
    let mut fonts = FontSet::new();
    let regular: &[u8] = include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Regular.ttf");
    let semibold: &[u8] =
        include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-SemiBold.ttf");
    let mono: &[u8] = include_bytes!("../../../third_party/fonts/plex/IBMPlexMono-Regular.ttf");
    let _ = fonts.add(Family::Sans, regular);
    let _ = fonts.add(Family::Sans, semibold);
    let _ = fonts.add(Family::Mono, mono);
    fonts
}

#[test]
fn all_drawing_primitives_clip_and_render_across_scales() {
    let fonts = plex_fonts();
    let theme = Theme::default();
    let img_pixels = vec![Color::rgb(220, 40, 60).premultiplied(); 16 * 16];
    let img = Image::from_pixels(16, 16, img_pixels).expect("valid image");

    let mut list = PaintList::new();
    {
        let mut p = Painter::new(&mut list, RectF::new(0.0, 0.0, 320.0, 220.0));
        p.clear(theme.colors.surface);
        p.shadow(RectF::new(16.0, 16.0, 80.0, 40.0), 8.0, theme.shadows.popup);
        p.fill_round_rect(RectF::new(16.0, 16.0, 80.0, 40.0), 8.0, theme.colors.accent);
        p.stroke_round_rect(
            RectF::new(16.0, 16.0, 80.0, 40.0),
            8.0,
            2.0,
            theme.colors.line_strong,
        );
        p.fill_rect(RectF::new(112.0, 16.0, 40.0, 30.0), Color::hex(0x1F5FA8));
        p.stroke_rect(
            RectF::new(112.0, 16.0, 40.0, 30.0),
            1.0,
            Color::hex(0x111111),
        );
        p.fill_circle(Point::new(186.0, 34.0), 14.0, Color::hex(0x0B7358));
        p.stroke_circle(Point::new(224.0, 34.0), 14.0, 2.0, Color::hex(0xB4532A));
        p.hline(16.0, 72.0, 280.0, theme.colors.line_strong);
        p.vline(160.0, 72.0, 60.0, theme.colors.line_strong);
        p.line(
            Point::new(16.0, 84.0),
            Point::new(120.0, 120.0),
            2.0,
            Color::hex(0x222222),
        );
        p.focus_ring(
            RectF::new(176.0, 84.0, 96.0, 32.0),
            6.0,
            2.0,
            2.0,
            theme.colors.focus_ring,
        );
        p.text(Point::new(16.0, 134.0), "Ferrite UI", theme.fonts.strong);
        p.text_layout(
            Point::new(16.0, 164.0),
            "Wrapped aligned text that overflows across two lines cleanly",
            theme.fonts.body,
            &LayoutOptions {
                max_width: Some(150.0),
                wrap: Wrap::Word,
                align: Align::Left,
                ellipsis: Ellipsis::None,
                ..LayoutOptions::default()
            },
        );
        p.icon(
            "search",
            RectF::new(256.0, 16.0, 20.0, 20.0),
            theme.colors.text,
        );
        p.app_icon("terminal", RectF::new(280.0, 16.0, 24.0, 24.0));
        p.image(RectF::new(256.0, 48.0, 24.0, 24.0), &img);

        // Clipping must prevent any pixel outside [200..230, 140..170] from being painted.
        p.with_clip(RectF::new(200.0, 140.0, 30.0, 30.0), |cp| {
            cp.fill_rect(RectF::new(180.0, 130.0, 120.0, 80.0), Color::hex(0xCC2244));
        });
    }

    let bg = theme.colors.surface.premultiplied();
    let clipped_red = Color::hex(0xCC2244).premultiplied();

    for scale in [1.0_f32, 1.5, 2.0] {
        let w = (320.0 * scale) as i32;
        let h = (220.0 * scale) as i32;
        let mut surface = Surface::new(w, h);
        let mut glyphs = GlyphCache::default();
        let mut shadows = ShadowCache::new();
        render_paint_list(
            &list,
            &mut surface,
            scale,
            None,
            &fonts,
            &mut glyphs,
            &mut shadows,
        );

        // Inside clipped red rectangle:
        let inside_x = (215.0 * scale) as i32;
        let inside_y = (155.0 * scale) as i32;
        assert_eq!(surface.row(inside_y)[inside_x as usize], clipped_red);

        // Outside clipped red rectangle (inside fill_rect, outside clip):
        let outside_x = (245.0 * scale) as i32;
        let outside_y = (155.0 * scale) as i32;
        assert_eq!(
            surface.row(outside_y)[outside_x as usize],
            bg,
            "clip rectangle must cut drawing at scale {scale}"
        );

        // Text region must contain non-background glyph pixels:
        let text_y0 = (134.0 * scale) as i32;
        let text_y1 = (158.0 * scale) as i32;
        let text_x0 = (16.0 * scale) as usize;
        let text_x1 = (120.0 * scale) as usize;
        let mut ink = 0usize;
        for y in text_y0..text_y1 {
            for &px in &surface.row(y)[text_x0..text_x1] {
                if px != bg {
                    ink += 1;
                }
            }
        }
        assert!(
            ink > 20,
            "rendered text must produce visible pixels at scale {scale}"
        );
    }
}

#[test]
fn clip_stack_aware_damage_stays_partial_across_multiple_clipped_widgets() {
    let fonts = plex_fonts();
    let mut glyphs = GlyphCache::default();
    let mut shadows = ShadowCache::new();

    let build = |c1: Color, c2: Color| {
        let mut list = PaintList::new();
        let mut p = Painter::new(&mut list, RectF::new(0.0, 0.0, 400.0, 300.0));
        p.clear(Color::hex(0xF7F9FB));
        p.with_clip(RectF::new(10.0, 10.0, 80.0, 40.0), |cp| {
            cp.fill_rect(RectF::new(0.0, 0.0, 120.0, 60.0), c1);
        });
        p.fill_round_rect(
            RectF::new(150.0, 120.0, 100.0, 50.0),
            6.0,
            Color::hex(0x334455),
        );
        p.with_clip(RectF::new(300.0, 220.0, 80.0, 50.0), |cp| {
            cp.fill_round_rect(RectF::new(290.0, 210.0, 100.0, 70.0), 8.0, c2);
        });
        list
    };

    let list1 = build(Color::hex(0x0B7358), Color::hex(0xB4532A));
    let list2 = build(Color::hex(0x1F5FA8), Color::hex(0x993377));

    let mut tracker = DamageTracker::new();
    let mut inc = Surface::new(400, 300);
    let d1 = tracker.diff(&list1, 400, 300, 1.0, false);
    render_paint_list(
        &list1,
        &mut inc,
        1.0,
        Some(&d1),
        &fonts,
        &mut glyphs,
        &mut shadows,
    );

    // Both clipped widgets changed on the same frame, with an unchanged widget in between.
    let d2 = tracker.diff(&list2, 400, 300, 1.0, false);
    assert!(!d2.is_empty());
    let total_damaged_area: i64 = d2.rects().iter().map(|r| (r.w as i64) * (r.h as i64)).sum();
    assert!(
        total_damaged_area < 400 * 300 / 2,
        "clip-stack-aware damage must remain partial, got area {total_damaged_area} ({:?})",
        d2.rects()
    );

    render_paint_list(
        &list2,
        &mut inc,
        1.0,
        Some(&d2),
        &fonts,
        &mut glyphs,
        &mut shadows,
    );

    let mut full = Surface::new(400, 300);
    render_paint_list(
        &list2,
        &mut full,
        1.0,
        None,
        &fonts,
        &mut glyphs,
        &mut shadows,
    );
    assert_eq!(inc.pixels(), full.pixels());
}

#[test]
fn load_system_fonts_finds_plex_on_host() {
    let fonts = load_system_fonts();
    let style = TextStyle::new(14.0);
    let layout = fe_font::layout_text(&fonts, "Ferrite", style, &LayoutOptions::default());
    assert!(
        layout.width() > 20.0,
        "load_system_fonts should load Plex font on host, got width {}",
        layout.width()
    );
}

#[test]
fn typical_window_update_and_draw_meet_performance_budgets() {
    struct DashboardApp {
        clicks: u32,
        toggle: bool,
        slider: f32,
        selected: usize,
        query: String,
    }

    impl Default for DashboardApp {
        fn default() -> Self {
            Self {
                clicks: 0,
                toggle: true,
                slider: 0.65,
                selected: 2,
                query: String::from("ferrite-os"),
            }
        }
    }

    impl App for DashboardApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            ui.panel(fe_ui::PanelSide::Left, 180.0, |ui| {
                ui.section_title("Workspace");
                for (idx, name) in ["Overview", "Processes", "Storage", "Network", "GPIO", "AI"]
                    .iter()
                    .enumerate()
                {
                    if ui
                        .sidebar_item(name, "folder", self.selected == idx)
                        .clicked
                    {
                        self.selected = idx;
                    }
                }
            });
            ui.heading("System Monitor");
            ui.row(|ui| {
                if ui.primary_button("Refresh").clicked {
                    self.clicks += 1;
                }
                ui.button("Export");
                ui.toggle("Live telemetry", &mut self.toggle);
            });
            ui.text_field("Filter", &mut self.query);
            ui.slider("Sample rate", &mut self.slider, 0.0, 1.0);
            ui.progress_bar(self.slider);
            let list_id = ui.make_id("proc_list");
            ui.virtual_list(list_id, 5_000, 28.0, 260.0, |ui, idx, _| {
                ui.list_item(
                    &format!("worker-{idx:04}"),
                    Some("running  12.4 MiB"),
                    idx == self.selected,
                );
            });
        }
    }

    let cfg = TestConfig::new(900.0, 600.0).fonts(plex_fonts());
    let mut app = TestApp::new(DashboardApp::default(), cfg).expect("dashboard builds");
    // Warm up glyph and shadow caches.
    app.click_label("Refresh").expect("refresh button");
    app.drain_repaints(4);
    assert!(app.assert_damage_matches_full().is_ok());

    // Measure incremental frames (idle + button click partial redraws) and full 900x600 redraws.
    let mut inc_times_us = Vec::new();
    for i in 0..10 {
        let t0 = Instant::now();
        if i % 2 == 0 {
            app.click_label("Refresh").expect("refresh button");
        } else {
            app.step();
        }
        inc_times_us.push(t0.elapsed().as_micros());
    }
    inc_times_us.sort_unstable();
    let median_inc_us = inc_times_us[inc_times_us.len() / 2];

    let mut full_times_us = Vec::new();
    for _ in 0..7 {
        let t0 = Instant::now();
        app.render_full();
        full_times_us.push(t0.elapsed().as_micros());
    }
    full_times_us.sort_unstable();
    let median_full_us = full_times_us[full_times_us.len() / 2];

    assert!(
        median_inc_us < 4_000,
        "median incremental update+draw exceeded 4 ms budget: {median_inc_us} us"
    );
    assert!(
        median_full_us < 8_000,
        "median full 900x600 update+draw exceeded 8 ms budget: {median_full_us} us"
    );
}

#[test]
fn rounding_helpers_and_text_bounds_handle_extreme_floats_and_tiny_max_width() {
    use fe_ui::geom::{ceil_f32, floor_f32, round_f32};
    use fe_ui::{Align, Ellipsis, PaintCmd, PaintList, TextStyle, Wrap};

    // Extreme finite floats outside i64 range must not panic and stay exact.
    for &v in &[
        -1e20_f32,
        1e20_f32,
        f32::MAX,
        f32::MIN,
        8_388_608.0_f32,
        -8_388_608.0_f32,
    ] {
        assert_eq!(round_f32(v), v);
        assert_eq!(floor_f32(v), v);
        assert_eq!(ceil_f32(v), v);
    }

    // Non-finite floats are returned directly without panicking.
    assert!(round_f32(f32::NAN).is_nan());
    assert!(floor_f32(f32::NAN).is_nan());
    assert!(ceil_f32(f32::NAN).is_nan());
    assert_eq!(round_f32(f32::INFINITY), f32::INFINITY);
    assert_eq!(floor_f32(f32::NEG_INFINITY), f32::NEG_INFINITY);
    assert_eq!(ceil_f32(f32::INFINITY), f32::INFINITY);

    // Normal rounding, floor, and ceil checks around boundary and negative numbers.
    assert_eq!(round_f32(1.4), 1.0);
    assert_eq!(round_f32(1.6), 2.0);
    assert_eq!(round_f32(-1.6), -2.0);
    assert_eq!(floor_f32(1.9), 1.0);
    assert_eq!(floor_f32(-1.1), -2.0);
    assert_eq!(ceil_f32(1.1), 2.0);
    assert_eq!(ceil_f32(-1.9), -1.0);
    assert_eq!(floor_f32(8_388_607.5), 8_388_607.0);
    assert_eq!(ceil_f32(8_388_607.5), 8_388_608.0);

    // Tiny positive, zero, negative, and non-finite max_width must never panic or overflow.
    for &mw in &[
        1e-20_f32,
        f32::MIN_POSITIVE,
        0.0,
        -5.0,
        f32::NAN,
        f32::INFINITY,
    ] {
        let cmd = PaintCmd::Text {
            pos: Point::new(10.0, 20.0),
            text: String::from("supercalifragilisticexpialidocious word wrap check"),
            style: TextStyle::new(14.0),
            max_width: Some(mw),
            wrap: Wrap::Word,
            ellipsis: Ellipsis::None,
            align: Align::Left,
        };
        let bounds = cmd.bounds().expect("text command produces bounds");
        assert!(bounds.x.is_finite() && bounds.y.is_finite());
        assert!(bounds.w.is_finite() && bounds.w > 0.0);
        assert!(bounds.h.is_finite() && bounds.h > 0.0 && bounds.h < 10_000.0);

        let mut list = PaintList::new();
        list.push(cmd);
        let mut tracker = fe_ui::DamageTracker::new();
        let region = tracker.diff(&list, 200, 200, 1.0, false);
        assert!(!region.is_empty());
    }
}

//! Immediate mode widget toolkit for Ferrite OS.
//!
//! Applications implement [`App`] and call [`run`] (or [`run_with_proxy`]) with
//! [`WindowOptions`]. All widgets draw through recorded [`PaintList`] commands
//! with incremental [`DamageTracker`] updates and logical pixel coordinates.
//! The [`testing`] module renders any [`App`] offscreen without a compositor,
//! replays scripted input, exposes widget rectangles and labels, and dumps PNG
//! images through `fe-image`.
#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;

pub mod app;
pub mod context;
pub mod event;
pub mod geom;
pub mod id;
pub mod layout;
pub mod paint;
pub mod testing;
pub mod text;
pub mod widgets;

pub use app::{
    App, PRIMARY_WINDOW, Proxy, WindowCommand, WindowId, WindowOptions, load_system_fonts,
    primary_window_key, run, run_with_proxy,
};
pub use context::{
    DialogSpec, FrameOutput, OverlayKind, OverlayLayer, PopupSpec, StateStore, Style, ThemeContext,
    Ui, WidgetRecord,
};
pub use event::{
    Appearance, InputState, KeyAction, KeyEvent, Modifiers, PointerButton, PointerShape,
    PointerState, Response, ScrollDelta, Shortcut, UiEvent, WindowState,
};
pub use fe_abi::input as key;
pub use fe_font::{
    Align, Ellipsis, Family, FontSet, GlyphCache, LayoutOptions, TextStyle, Weight, Wrap,
};
pub use fe_theme::{Accent, Colors, Fonts, Metrics, Shadows, Theme, ThemeId};
pub use geom::{
    Color, Constraints, CrossAlign, Direction, Edges, Length, MainAlign, Point, Rect, RectF,
    Region, Size, Vec2, exp_neg_f32, from_display_rect, scale_rect, to_display_rect,
};
pub use id::Id;
pub use layout::{
    GridSpec, LayoutCursor, PanelSide, ScrollOptions, ScrollPhysics, ScrollState, SplitState,
    StackLayout, VirtualListRange, flex_sizes,
};
pub use paint::{DamageTracker, PaintCmd, PaintList, Painter, render_paint_list};
pub use text::{CursorPos, EditBuffer, Selection};
pub use widgets::{
    BadgeTone, ButtonStyle, ChartSeries, FileChooserMode, FileChooserResult, LabelStyle, MenuItem,
    MessageBoxButtons, MessageBoxResult, SortOrder, TableColumn, TextFieldOptions, ToastKind,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{InputScript, TestApp, TestConfig, TestError};
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::time::Duration;
    use fe_gfx::{ShadowCache, Surface};

    struct DemoApp {
        clicks: u32,
        checked: bool,
        toggled: bool,
        tab: usize,
        slider: f32,
        text: String,
        saved_shortcut: u32,
        canvas_painted: bool,
    }

    impl Default for DemoApp {
        fn default() -> DemoApp {
            DemoApp {
                clicks: 0,
                checked: false,
                toggled: false,
                tab: 0,
                slider: 0.25,
                text: String::new(),
                saved_shortcut: 0,
                canvas_painted: false,
            }
        }
    }

    impl App for DemoApp {
        fn update(&mut self, ui: &mut Ui<'_>) {
            if ui.shortcut("Ctrl+S") {
                self.saved_shortcut += 1;
            }
            ui.heading("Ferrite Demo");
            ui.label(&format!("Clicks: {}", self.clicks));
            if ui.primary_button("Increment").clicked {
                self.clicks += 1;
                ui.set_title("Updated Demo");
            }
            ui.checkbox("Enable feature", &mut self.checked);
            ui.toggle("Dark mode hint", &mut self.toggled);
            ui.tabs(&["Overview", "Details"], &mut self.tab);
            ui.slider("Volume", &mut self.slider, 0.0, 1.0);
            ui.text_field("Name", &mut self.text);
            ui.progress_bar(self.slider);
            let accent = ui.colors().accent;
            ui.canvas(Size::new(80.0, 24.0), |painter, rect, _| {
                painter.fill_round_rect(rect, 4.0, accent);
                self.canvas_painted = true;
            });
            ui.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn test_fonts() -> FontSet {
        let mut fonts = FontSet::new();
        let regular: &[u8] =
            include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-Regular.ttf");
        let semibold: &[u8] =
            include_bytes!("../../../third_party/fonts/plex/IBMPlexSans-SemiBold.ttf");
        let _ = fonts.add(Family::Sans, regular);
        let _ = fonts.add(Family::Sans, semibold);
        fonts
    }

    #[test]
    fn id_hierarchy_is_deterministic() {
        let a = Id::new("window").with_str("toolbar").with_index(2);
        let b = Id::new("window").with_str("toolbar").with_index(2);
        let c = Id::new("window").with_str("toolbar").with_index(3);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(!a.is_null());
    }

    #[test]
    fn theme_context_parses_appearance_conf() {
        let conf = "\
            theme = core-dark\n\
            accent = copper\n\
            scale = 1.5\n\
            reduce_motion = true\n\
            font_size = 15\n\
            clock_24h = false\n\
            wallpaper = core-plane\n";
        let ctx = ThemeContext::from_config_str(conf);
        assert_eq!(ctx.theme.id, ThemeId::CoreDark);
        assert_eq!(ctx.theme.accent, Accent::Copper);
        assert_eq!(ctx.theme.font_size, 15);
        assert_eq!(ctx.scale, 1.5);
        assert!(ctx.reduce_motion);
        assert!(!ctx.clock_24h);
        assert_eq!(ctx.motion_ms(160), 0);
        assert_eq!(ctx.wallpaper, "core-plane");
    }

    #[test]
    fn edit_buffer_utf8_and_undo_redo() {
        let mut buf = EditBuffer::from_text("hello");
        assert_eq!(buf.line_count(), 1);
        buf.insert(" world");
        assert_eq!(buf.as_str(), "hello world");
        buf.move_word_left(true);
        assert_eq!(buf.selected_text(), "world");
        buf.insert("Ferrite");
        assert_eq!(buf.as_str(), "hello Ferrite");
        assert!(buf.undo());
        assert_eq!(buf.as_str(), "hello world");
        assert!(buf.redo());
        assert_eq!(buf.as_str(), "hello Ferrite");
        assert!(buf.delete_backward());
        assert_eq!(buf.as_str(), "hello Ferrit");
    }

    #[test]
    fn virtual_list_handles_large_counts() {
        let range = VirtualListRange::compute(100_000, 32.0, 3200.0, 320.0, 2);
        assert_eq!(range.first_index, 98);
        assert_eq!(range.end_index, 112);
        assert_eq!(range.total_height, 3_200_000.0);
        assert_eq!(range.first_offset_y, 98.0 * 32.0);
    }

    #[test]
    fn proxy_wake_is_atomic_and_consumable() {
        let proxy = Proxy::new();
        assert!(!proxy.has_pending_wake());
        let clone = proxy.clone();
        clone.wake();
        assert!(proxy.has_pending_wake());
        assert_eq!(proxy.wake_count(), 1);
        assert!(proxy.take_wake());
        assert!(!proxy.has_pending_wake());
    }

    #[test]
    fn damage_redraw_matches_full_redraw() {
        let fonts = FontSet::new();
        let mut glyphs = GlyphCache::default();
        let mut shadows = ShadowCache::new();

        let mut list1 = PaintList::new();
        {
            let mut p = Painter::new(&mut list1, RectF::new(0.0, 0.0, 120.0, 80.0));
            p.clear(Color::hex(0xF7F9FB));
            p.fill_round_rect(RectF::new(8.0, 8.0, 40.0, 24.0), 6.0, Color::hex(0x0B7358));
            p.fill_round_rect(RectF::new(60.0, 8.0, 40.0, 24.0), 6.0, Color::hex(0xB4532A));
        }

        let mut list2 = PaintList::new();
        {
            let mut p = Painter::new(&mut list2, RectF::new(0.0, 0.0, 120.0, 80.0));
            p.clear(Color::hex(0xF7F9FB));
            p.fill_round_rect(RectF::new(8.0, 8.0, 40.0, 24.0), 6.0, Color::hex(0x0B7358));
            p.fill_round_rect(RectF::new(60.0, 8.0, 40.0, 24.0), 6.0, Color::hex(0x1F5FA8));
        }

        let mut tracker = DamageTracker::new();
        let mut incremental = Surface::new(120, 80);
        let d1 = tracker.diff(&list1, 120, 80, 1.0, false);
        render_paint_list(
            &list1,
            &mut incremental,
            1.0,
            Some(&d1),
            &fonts,
            &mut glyphs,
            &mut shadows,
        );

        let d2 = tracker.diff(&list2, 120, 80, 1.0, false);
        assert!(!d2.is_empty());
        assert!(d2.bounds().w < 120);
        render_paint_list(
            &list2,
            &mut incremental,
            1.0,
            Some(&d2),
            &fonts,
            &mut glyphs,
            &mut shadows,
        );

        let mut full = Surface::new(120, 80);
        render_paint_list(
            &list2,
            &mut full,
            1.0,
            None,
            &fonts,
            &mut glyphs,
            &mut shadows,
        );
        assert_eq!(incremental.pixels(), full.pixels());
    }

    #[test]
    fn testing_harness_runs_input_script_and_verifies_damage() {
        let cfg = TestConfig::new(420.0, 380.0)
            .theme_id(ThemeId::CoreLight, Accent::Enamel)
            .fonts(test_fonts());
        let mut app = TestApp::new(DemoApp::default(), cfg).expect("test app builds");

        assert!(app.find_by_label("Increment").is_some());
        assert!(app.app().canvas_painted);
        assert_eq!(app.repaint_after(), Some(Duration::from_millis(250)));

        let script = InputScript::new()
            .click_label("Increment")
            .click_label("Enable feature")
            .click_label("Dark mode hint")
            .click_label("Details")
            .click_label("Name")
            .type_text("Ferrite OS")
            .shortcut("Ctrl+S");
        app.run_script(&script).expect("script succeeds");

        assert_eq!(app.app().clicks, 1);
        assert!(app.app().checked);
        assert!(app.app().toggled);
        assert_eq!(app.app().tab, 1);
        assert_eq!(app.app().text, "Ferrite OS");
        assert_eq!(app.app().saved_shortcut, 1);
        assert!(app.labels().contains(&"Clicks: 1"));
        assert!(app.assert_damage_matches_full().is_ok());

        // Missing label reports WidgetNotFound instead of panicking.
        assert_eq!(
            app.click_label("Does not exist"),
            Err(TestError::WidgetNotFound(String::from("Does not exist")))
        );
    }

    #[test]
    fn testing_harness_encodes_and_saves_png_across_themes_and_scales() {
        let cfg = TestConfig::new(360.0, 320.0)
            .scale(1.5)
            .theme_id(ThemeId::CoreDark, Accent::Enamel)
            .fonts(test_fonts());
        let mut app = TestApp::new(DemoApp::default(), cfg).expect("test app builds");

        assert_eq!(app.surface().width_px(), 540);
        assert_eq!(app.surface().height_px(), 480);

        let png = app.encode_png().expect("png encoding succeeds");
        assert_eq!(fe_image::detect(&png), Some(fe_image::Format::Png));
        let decoded = fe_image::decode(&png, &fe_image::Limits::default()).expect("png decodes");
        assert_eq!(decoded.image.width, 540);
        assert_eq!(decoded.image.height, 480);
        assert!(!decoded.truncated);

        // Save PNG to temporary directory and read back.
        let tmp_dir = fe_ulib::env::var("CARGO_TARGET_DIR")
            .map(|d| format!("{d}/tmp"))
            .unwrap_or_else(|_| String::from("/tmp"));
        let _ = fe_ulib::fs::create_dir_all(&tmp_dir);
        let out_path = format!("{tmp_dir}/fe-ui-testing-smoke.png");
        app.save_png(&out_path).expect("save_png writes file");
        let on_disk = fe_ulib::fs::read(&out_path).expect("saved png is readable");
        assert_eq!(on_disk, png);
        let _ = fe_ulib::fs::remove_file(&out_path);

        // Switch theme and scale dynamically and confirm damage consistency.
        app.set_theme(Theme::new(ThemeId::HighContrast, Accent::Copper, 13));
        app.set_scale(1.0).expect("scale change succeeds");
        assert_eq!(app.surface().width_px(), 360);
        assert_eq!(app.surface().height_px(), 320);
        assert!(app.assert_damage_matches_full().is_ok());
    }

    #[test]
    fn tab_focus_cycles_across_buttons_and_space_activates() {
        let cfg = TestConfig::new(320.0, 260.0).fonts(test_fonts());
        let mut app = TestApp::new(DemoApp::default(), cfg).expect("test app builds");

        // Tab focuses the first focusable control ("Increment").
        app.press_key(key::KEY_TAB, Modifiers::NONE);
        let inc_id = app.find_by_label("Increment").expect("button exists").id;
        assert_eq!(app.focused_id(), Some(inc_id));

        // Space activates the focused button.
        app.press_key(key::KEY_SPACE, Modifiers::NONE);
        assert_eq!(app.app().clicks, 1);

        // Tab moves focus to the next control ("Enable feature").
        app.press_key(key::KEY_TAB, Modifiers::NONE);
        let chk_id = app
            .find_by_label("Enable feature")
            .expect("checkbox exists")
            .id;
        assert_eq!(app.focused_id(), Some(chk_id));
    }

    #[test]
    fn ui_layout_helpers_split_panels_and_grids() {
        let ctx = ThemeContext::default();
        let fonts = FontSet::new();
        let mut state = StateStore::new();
        let mut paint = PaintList::new();
        let mut widgets = Vec::new();
        let input = InputState::default();

        let left_r;
        let mut grid_cells = Vec::new();
        {
            let mut ui = Ui::new(
                Size::new(600.0, 400.0),
                &ctx,
                &input,
                &mut state,
                &mut paint,
                &fonts,
                &mut widgets,
            );
            left_r = ui.panel(PanelSide::Left, 180.0, |p| {
                p.sidebar_item("Home", "home", true);
            });
            let spec = GridSpec {
                columns: 2,
                column_gap: 8.0,
                row_gap: 8.0,
                row_height: 32.0,
            };
            ui.grid(spec, 4, |_u, _idx, cell| {
                grid_cells.push(cell);
            });
            let _ = ui.finish();
        }
        assert_eq!(left_r.w, 180.0);
        assert_eq!(grid_cells.len(), 4);
        assert!(grid_cells[1].x > grid_cells[0].right());
        assert!(grid_cells[2].y > grid_cells[0].bottom());
    }

    #[test]
    fn row_preserves_tall_child_height_and_shares_width_across_columns() {
        struct RowColsApp {
            row_rect: RectF,
            col1_rect: RectF,
            col2_rect: RectF,
            tall_canvas_rect: RectF,
            greedy_col1: RectF,
            greedy_col2: RectF,
        }

        impl Default for RowColsApp {
            fn default() -> Self {
                Self {
                    row_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    col1_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    col2_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    tall_canvas_rect: RectF::new(0.0, 0.0, 0.0, 0.0),
                    greedy_col1: RectF::new(0.0, 0.0, 0.0, 0.0),
                    greedy_col2: RectF::new(0.0, 0.0, 0.0, 0.0),
                }
            }
        }

        impl App for RowColsApp {
            fn update(&mut self, ui: &mut Ui<'_>) {
                self.row_rect = ui.row(|ui| {
                    self.col1_rect = ui.column(|ui| {
                        ui.button("Left A");
                        ui.button("Left B");
                        ui.button("Left C");
                    });
                    self.col2_rect = ui.column(|ui| {
                        ui.button("Right A");
                        self.tall_canvas_rect = ui.canvas(Size::new(80.0, 72.0), |_, _, _| {}).rect;
                    });
                });
                ui.row(|ui| {
                    self.greedy_col1 = ui.column(|ui| {
                        ui.label("CPU");
                        ui.progress_bar(0.4);
                    });
                    self.greedy_col2 = ui.column(|ui| {
                        ui.label("Memory");
                        ui.progress_bar(0.7);
                    });
                });
            }
        }

        let cfg = TestConfig::new(500.0, 400.0).fonts(test_fonts());
        let mut app = TestApp::new(RowColsApp::default(), cfg).expect("test app builds");
        // Run one follow-up step so multi-column rows with greedy widgets converge.
        app.step();

        let state = app.app();
        // Three stacked 30px buttons + 2*8px gaps = 106px, must not be cut to 30px.
        assert!(
            state.col1_rect.h >= 100.0,
            "first column height truncated: {:?}",
            state.col1_rect
        );
        assert!(
            state.row_rect.h >= 100.0,
            "row height truncated: {:?}",
            state.row_rect
        );
        assert!(
            state.tall_canvas_rect.h >= 70.0,
            "canvas inside row column truncated: {:?}",
            state.tall_canvas_rect
        );
        assert!(
            state.col1_rect.w > 0.0 && state.col2_rect.w > 0.0,
            "columns inside row must have non-zero width: {:?}, {:?}",
            state.col1_rect,
            state.col2_rect
        );
        assert!(
            state.col2_rect.x >= state.col1_rect.right(),
            "second column overlaps first: {:?}, {:?}",
            state.col1_rect,
            state.col2_rect
        );
        assert!(
            state.greedy_col1.w > 0.0 && state.greedy_col2.w > 0.0,
            "greedy columns inside row must share non-zero width: {:?}, {:?}",
            state.greedy_col1,
            state.greedy_col2
        );
        assert!(
            state.greedy_col2.x >= state.greedy_col1.right(),
            "greedy columns overlap: {:?}, {:?}",
            state.greedy_col1,
            state.greedy_col2
        );
    }

    #[test]
    fn click_requests_followup_repaint_for_preceding_label() {
        #[derive(Default)]
        struct CounterApp {
            count: u32,
            name: String,
        }

        impl App for CounterApp {
            fn update(&mut self, ui: &mut Ui<'_>) {
                ui.label(&format!("Count: {}", self.count));
                ui.label(&format!("Mirror: {}", self.name));
                if ui.button("Increment").clicked {
                    self.count += 1;
                }
                ui.text_field("Input", &mut self.name);
            }
        }

        let cfg = TestConfig::new(360.0, 260.0).fonts(test_fonts());
        let mut app = TestApp::new(CounterApp::default(), cfg).expect("test app builds");
        assert!(app.labels().contains(&"Count: 0"));
        assert_eq!(app.repaint_after(), None);

        app.click_label("Increment").expect("button exists");
        assert_eq!(app.app().count, 1);
        assert_eq!(
            app.repaint_after(),
            Some(Duration::ZERO),
            "click must request an immediate follow-up repaint"
        );
        app.step();
        assert!(app.labels().contains(&"Count: 1"));
        assert_eq!(app.repaint_after(), None);
        assert!(app.assert_damage_matches_full().is_ok());

        app.click_label("Input").expect("text field exists");
        app.step();
        app.type_text("Hi");
        assert_eq!(app.app().name, "Hi");
        assert_eq!(
            app.repaint_after(),
            Some(Duration::ZERO),
            "text edit must request an immediate follow-up repaint"
        );
        app.step();
        assert!(app.labels().contains(&"Mirror: Hi"));
        assert!(app.assert_damage_matches_full().is_ok());
    }

    #[test]
    fn text_area_wrapped_line_damage_matches_full() {
        struct EditorApp {
            buf: EditBuffer,
        }

        impl App for EditorApp {
            fn update(&mut self, ui: &mut Ui<'_>) {
                let id = ui.make_id("editor");
                ui.text_area(id, &mut self.buf, 200.0);
            }
        }

        let initial = "Ferrite wraps long paragraphs across several visual lines without any embedded newline characters so incremental damage must cover every wrapped row cleanly.";
        let cfg = TestConfig::new(260.0, 260.0).fonts(test_fonts());
        let mut app = TestApp::new(
            EditorApp {
                buf: EditBuffer::from_text(initial),
            },
            cfg,
        )
        .expect("test app builds");

        let area_rect = app
            .widgets()
            .iter()
            .find(|w| w.kind == "text_area")
            .expect("text_area recorded")
            .rect;
        app.click_at(area_rect.center().x, area_rect.center().y);
        app.step();

        app.type_text(
            " Adding more wrapped words at the tail of the paragraph to grow extra lines.",
        );
        assert!(
            app.assert_damage_matches_full().is_ok(),
            "wrapped text_area append failed damage check: {:?}",
            app.assert_damage_matches_full()
        );

        for _ in 0..30 {
            app.press_key(key::KEY_BACKSPACE, Modifiers::NONE);
        }
        assert!(
            app.assert_damage_matches_full().is_ok(),
            "wrapped text_area delete failed damage check: {:?}",
            app.assert_damage_matches_full()
        );

        app.set_scale(1.5).expect("scale change succeeds");
        app.type_text(" Scaled wrapped edit.");
        assert!(
            app.assert_damage_matches_full().is_ok(),
            "scaled wrapped text_area failed damage check: {:?}",
            app.assert_damage_matches_full()
        );
    }

    #[test]
    fn scroll_area_clips_pointer_hit_testing_for_scrolled_out_buttons() {
        #[derive(Default)]
        struct ScrollHitApp {
            header_clicks: u32,
            footer_clicks: u32,
            item_clicks: [u32; 6],
        }

        impl App for ScrollHitApp {
            fn update(&mut self, ui: &mut Ui<'_>) {
                if ui.button("Header Action").clicked {
                    self.header_clicks += 1;
                }
                let scroll_id = ui.make_id("items_scroll");
                ui.scroll_area(scroll_id, Size::new(260.0, 76.0), |ui| {
                    for (idx, clicks) in self.item_clicks.iter_mut().enumerate() {
                        if ui.button(&format!("Item {idx}")).clicked {
                            *clicks += 1;
                        }
                    }
                });
                if ui.button("Footer Action").clicked {
                    self.footer_clicks += 1;
                }
            }
        }

        let cfg = TestConfig::new(340.0, 320.0).fonts(test_fonts());
        let mut app = TestApp::new(ScrollHitApp::default(), cfg).expect("test app builds");

        // Before scrolling, Item 3..5 sit below the scroll viewport and overlap Footer Action.
        app.click_label("Footer Action").expect("footer exists");
        app.step();
        assert_eq!(app.app().footer_clicks, 1);
        assert_eq!(
            app.app().item_clicks,
            [0, 0, 0, 0, 0, 0],
            "items clipped below the scroll viewport must not capture clicks"
        );

        // Scroll down so Item 0 moves upward out of the scroll viewport onto Header Action.
        let header_rect = app.find_by_label("Header Action").expect("header").rect;
        let scroll_center_x = header_rect.center().x;
        let scroll_center_y = header_rect.bottom() + 40.0;
        app.move_to(scroll_center_x, scroll_center_y);
        app.scroll(0.0, -44.0);
        app.step();

        // Clicking Header Action must not trigger scrolled-out Item 0.
        app.click_label("Header Action").expect("header exists");
        app.step();
        assert_eq!(app.app().header_clicks, 1);
        assert_eq!(
            app.app().item_clicks[0],
            0,
            "item scrolled above viewport must not capture header clicks"
        );

        // A visible item inside the scroll viewport still receives clicks normally.
        app.click_label("Item 2").expect("visible item exists");
        app.step();
        assert_eq!(app.app().item_clicks[2], 1);
    }

    #[test]
    fn focused_widget_can_capture_tab_without_losing_focus() {
        #[derive(Default)]
        struct TerminalTabApp {
            tabs: u32,
            shift_tabs: u32,
            term_id: Id,
        }

        impl App for TerminalTabApp {
            fn update(&mut self, ui: &mut Ui<'_>) {
                ui.button("Before");
                let rect = ui.allocate(Size::new(200.0, 60.0));
                let term_id = ui.make_id("terminal");
                self.term_id = term_id;
                let _resp = ui.interact(term_id, rect, true);
                ui.record_widget(term_id, "terminal", "Terminal", rect);
                if ui.consume_tab(term_id) {
                    self.tabs += 1;
                    if ui.input().modifiers.shift {
                        self.shift_tabs += 1;
                    }
                }
                ui.button("After");
            }
        }

        let cfg = TestConfig::new(320.0, 220.0).fonts(test_fonts());
        let mut app = TestApp::new(TerminalTabApp::default(), cfg).expect("test app builds");

        // Normal Tab cycles from none -> Before -> Terminal.
        app.press_key(key::KEY_TAB, Modifiers::NONE);
        let before_id = app.find_by_label("Before").expect("before").id;
        assert_eq!(app.focused_id(), Some(before_id));

        app.press_key(key::KEY_TAB, Modifiers::NONE);
        let term_id = app.app().term_id;
        assert_eq!(app.focused_id(), Some(term_id));
        assert_eq!(app.app().tabs, 0);

        // Once Terminal is focused, Tab and Shift+Tab stay inside Terminal.
        app.press_key(key::KEY_TAB, Modifiers::NONE);
        assert_eq!(
            app.focused_id(),
            Some(term_id),
            "Tab must not move focus away from a tab-capturing widget"
        );
        assert_eq!(app.app().tabs, 1);
        assert_eq!(app.app().shift_tabs, 0);

        app.press_key(
            key::KEY_TAB,
            Modifiers {
                shift: true,
                ..Modifiers::NONE
            },
        );
        assert_eq!(app.focused_id(), Some(term_id));
        assert_eq!(app.app().tabs, 2);
        assert_eq!(app.app().shift_tabs, 1);

        // Clicking a normal button restores normal Tab focus cycling.
        app.click_label("After").expect("after button");
        let after_id = app.find_by_label("After").expect("after").id;
        assert_eq!(app.focused_id(), Some(after_id));

        app.press_key(key::KEY_TAB, Modifiers::NONE);
        assert_eq!(app.focused_id(), Some(before_id));
    }

    #[test]
    fn virtual_list_and_grid_activate_cell_and_row_rects() {
        #[derive(Default)]
        struct GridAndListApp {
            grid_cells: Vec<RectF>,
            row_rects: Vec<RectF>,
            clicked_cell: Option<usize>,
            clicked_row: Option<usize>,
        }

        impl App for GridAndListApp {
            fn update(&mut self, ui: &mut Ui<'_>) {
                self.grid_cells.clear();
                self.row_rects.clear();
                let spec = GridSpec {
                    columns: 2,
                    column_gap: 8.0,
                    row_gap: 8.0,
                    row_height: 36.0,
                };
                ui.grid(spec, 4, |ui, idx, cell| {
                    self.grid_cells.push(cell);
                    if ui.button(&format!("Cell {idx}")).clicked {
                        self.clicked_cell = Some(idx);
                    }
                });
                let list_id = ui.make_id("vlist");
                ui.virtual_list(list_id, 20, 32.0, 96.0, |ui, idx, row_rect| {
                    self.row_rects.push(row_rect);
                    if ui.list_item(&format!("Row {idx}"), None, false).clicked {
                        self.clicked_row = Some(idx);
                    }
                });
            }
        }

        let cfg = TestConfig::new(400.0, 320.0).fonts(test_fonts());
        let mut app = TestApp::new(GridAndListApp::default(), cfg).expect("test app builds");

        for idx in 0..4 {
            let expected = app.app().grid_cells[idx];
            let actual = app
                .find_by_label(&format!("Cell {idx}"))
                .expect("grid cell widget exists")
                .rect;
            assert!(
                (actual.x - expected.x).abs() < 0.5 && (actual.y - expected.y).abs() < 0.5,
                "Cell {idx} widget landed at {actual:?}, expected inside {expected:?}"
            );
        }

        for (i, expected) in app.app().row_rects.iter().copied().enumerate() {
            let actual = app
                .find_by_label(&format!("Row {i}"))
                .expect("virtual list row widget exists")
                .rect;
            assert!(
                (actual.x - expected.x).abs() < 0.5 && (actual.y - expected.y).abs() < 0.5,
                "Row {i} widget landed at {actual:?}, expected inside {expected:?}"
            );
        }

        app.click_label("Cell 3").expect("cell 3 clickable");
        app.click_label("Row 1").expect("row 1 clickable");
        assert_eq!(app.app().clicked_cell, Some(3));
        assert_eq!(app.app().clicked_row, Some(1));
    }

    #[test]
    fn multi_window_popup_and_dialog_content_and_headless_testing() {
        #[derive(Default)]
        struct MultiSurfaceApp {
            inspector_opened: u32,
            inspector_closed: u32,
            inspector_applied: u32,
            bg_clicks: u32,
            popup_open: bool,
            popup_action: Option<String>,
            dialog_open: bool,
            dialog_confirmed: u32,
        }

        impl App for MultiSurfaceApp {
            fn update(&mut self, ui: &mut Ui<'_>) {
                ui.heading("Main Window");
                if ui.button("Open Inspector").clicked {
                    ui.open_window(
                        Id::new("inspector"),
                        WindowOptions::new("org.ferrite.demo", "Inspector").size(300.0, 200.0),
                    );
                }
                let menu_btn = ui.button("Open Menu");
                if menu_btn.clicked {
                    self.popup_open = !self.popup_open;
                }
                if ui.button("Background").clicked {
                    self.bg_clicks += 1;
                }
                if ui.button("Open Dialog").clicked {
                    self.dialog_open = true;
                }

                if self.popup_open {
                    let popup_id = Id::new("context_menu");
                    if ui.popup_dismissed(popup_id) {
                        self.popup_open = false;
                    } else {
                        ui.popup(
                            PopupSpec {
                                id: popup_id,
                                anchor: menu_btn.rect,
                                size: Size::new(160.0, 110.0),
                                label: String::from("Actions"),
                            },
                            |ui| {
                                if ui.button("Copy").clicked {
                                    self.popup_action = Some(String::from("Copy"));
                                    self.popup_open = false;
                                }
                                if ui.button("Paste").clicked {
                                    self.popup_action = Some(String::from("Paste"));
                                    self.popup_open = false;
                                }
                            },
                        );
                    }
                }

                if self.dialog_open {
                    ui.dialog(
                        DialogSpec {
                            id: Id::new("confirm_dialog"),
                            title: String::from("Confirm Action"),
                            size: Size::new(260.0, 150.0),
                            modal: true,
                            native_window: true,
                        },
                        |ui| {
                            ui.label("Proceed with operation?");
                            ui.row(|ui| {
                                if ui.button("Cancel").clicked {
                                    self.dialog_open = false;
                                }
                                if ui.primary_button("Confirm").clicked {
                                    self.dialog_confirmed += 1;
                                    self.dialog_open = false;
                                }
                            });
                        },
                    );
                }
            }

            fn update_window(&mut self, window_id: WindowId, ui: &mut Ui<'_>) {
                assert_eq!(ui.window_id(), window_id);
                if ui.window_key() == Id::new("inspector") {
                    assert!(!ui.is_primary_window());
                    ui.heading("Inspector Panel");
                    if ui.primary_button("Apply Inspector").clicked {
                        self.inspector_applied += 1;
                    }
                    if ui.button("Close Inspector").clicked {
                        ui.close_window();
                    }
                } else {
                    assert!(ui.is_primary_window());
                    self.update(ui);
                }
            }

            fn on_window_opened(&mut self, _window_id: WindowId, key: Id) {
                if key == Id::new("inspector") {
                    self.inspector_opened += 1;
                }
            }

            fn on_window_closed(&mut self, _window_id: WindowId, key: Id) {
                if key == Id::new("inspector") {
                    self.inspector_closed += 1;
                }
            }
        }

        let cfg = TestConfig::new(420.0, 340.0).fonts(test_fonts());
        let mut app = TestApp::new(MultiSurfaceApp::default(), cfg).expect("test app builds");
        assert_eq!(app.window_count(), 1);
        assert_eq!(app.active_window_id(), PRIMARY_WINDOW);

        // 1. Open secondary window and verify distinct content and interaction.
        app.click_label("Open Inspector").expect("open inspector");
        assert_eq!(app.window_count(), 2);
        assert_eq!(app.app().inspector_opened, 1);
        let inspector_id = app
            .window_id_for_key(Id::new("inspector"))
            .expect("inspector window id exists");
        assert_eq!(app.window_title(inspector_id), Some("Inspector"));
        assert!(
            app.window_labels(inspector_id)
                .expect("inspector labels")
                .contains(&"Inspector Panel")
        );

        app.focus_window_by_key(Id::new("inspector"))
            .expect("focus inspector");
        app.click_label("Apply Inspector").expect("apply button");
        app.step();
        assert_eq!(app.app().inspector_applied, 1);
        assert!(app.assert_all_windows_damage_matches_full().is_ok());

        // Close secondary window from inside its own UI.
        app.click_label("Close Inspector").expect("close button");
        assert_eq!(app.window_count(), 1);
        assert_eq!(app.app().inspector_closed, 1);
        assert_eq!(app.active_window_id(), PRIMARY_WINDOW);

        // 2. Open content-bearing popup, verify overlay surface and no click-through.
        app.click_label("Open Menu").expect("open menu");
        app.step();
        let popup_id = Id::new("context_menu");
        assert_eq!(app.overlays().len(), 1);
        let popup_labels = app.overlay_labels(popup_id).expect("popup overlay exists");
        assert!(popup_labels.contains(&"Copy"));
        assert!(popup_labels.contains(&"Paste"));
        let popup_surface = app
            .render_overlay(popup_id)
            .expect("standalone popup renders");
        assert!(popup_surface.width_px() > 0 && popup_surface.height_px() > 0);
        assert!(app.assert_damage_matches_full().is_ok());

        // Clicking Copy inside the popup activates it without clicking Background underneath.
        app.click_label("Copy").expect("copy in popup");
        app.step();
        assert_eq!(app.app().popup_action.as_deref(), Some("Copy"));
        assert_eq!(app.app().bg_clicks, 0);
        assert!(app.overlays().is_empty());
        assert!(app.assert_damage_matches_full().is_ok());

        // Re-open popup and verify dismissal via compositor PopupDismissed event.
        app.click_label("Open Menu").expect("open menu again");
        app.step();
        assert_eq!(app.overlays().len(), 1);
        app.dismiss_popup();
        app.step();
        assert!(app.overlays().is_empty());

        // 3. Open modal dialog, verify background blocking, trapped Tab focus, and standalone render.
        app.click_label("Open Dialog").expect("open dialog");
        app.step();
        let dialog_id = Id::new("confirm_dialog");
        assert_eq!(app.overlays().len(), 1);
        let dialog_labels = app
            .overlay_labels(dialog_id)
            .expect("dialog overlay exists");
        assert!(dialog_labels.contains(&"Cancel"));
        assert!(dialog_labels.contains(&"Confirm"));
        let dialog_surface = app
            .render_overlay(dialog_id)
            .expect("standalone dialog renders");
        assert!(dialog_surface.width_px() > 0 && dialog_surface.height_px() > 0);
        assert!(app.assert_damage_matches_full().is_ok());

        // Clicking Background while modal dialog is active must be blocked.
        let bg_rect = app.find_by_label("Background").expect("bg exists").rect;
        app.click_at(bg_rect.center().x, bg_rect.center().y);
        app.step();
        assert_eq!(
            app.app().bg_clicks,
            0,
            "modal dialog must block clicks to background controls"
        );

        // Tab cycles strictly among modal dialog controls (Cancel <-> Confirm).
        let cancel_id = app.find_by_label("Cancel").expect("cancel").id;
        let confirm_id = app.find_by_label("Confirm").expect("confirm").id;
        app.press_key(key::KEY_TAB, Modifiers::NONE);
        assert_eq!(app.focused_id(), Some(cancel_id));
        app.press_key(key::KEY_TAB, Modifiers::NONE);
        assert_eq!(app.focused_id(), Some(confirm_id));
        app.press_key(key::KEY_TAB, Modifiers::NONE);
        assert_eq!(app.focused_id(), Some(cancel_id));

        // Confirm closes dialog and restores interaction with Background.
        app.click_label("Confirm").expect("confirm button");
        app.step();
        assert_eq!(app.app().dialog_confirmed, 1);
        assert!(app.overlays().is_empty());
        assert!(app.assert_damage_matches_full().is_ok());

        app.click_label("Background").expect("bg clickable again");
        app.step();
        assert_eq!(app.app().bg_clicks, 1);
    }
}

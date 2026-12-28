//! Immediate mode widget toolkit for Ferrite OS.
//!
//! Applications implement [`App`] and call [`run`] (or [`run_with_proxy`]) with
//! [`WindowOptions`]. All widgets draw through recorded [`PaintList`] commands
//! with incremental [`DamageTracker`] updates and logical pixel coordinates.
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
pub mod text;
pub mod widgets;

pub use app::{App, Proxy, WindowCommand, WindowOptions, load_system_fonts, run, run_with_proxy};
pub use context::{DialogSpec, PopupSpec, StateStore, Style, ThemeContext, Ui, WidgetRecord};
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
    Region, Size, Vec2, from_display_rect, scale_rect, to_display_rect,
};
pub use id::Id;
pub use layout::{
    GridSpec, LayoutCursor, PanelSide, ScrollState, SplitState, StackLayout, VirtualListRange,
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
    use alloc::vec::Vec;
    use fe_gfx::{ShadowCache, Surface};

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
    fn ui_records_widgets_and_handles_tab_focus() {
        let ctx = ThemeContext::default();
        let fonts = FontSet::new();
        let mut state = StateStore::new();
        let mut paint = PaintList::new();
        let mut widgets = Vec::new();
        let mut input = InputState::default();

        // First frame registers two buttons.
        {
            let mut ui = Ui::new(
                Size::new(320.0, 200.0),
                &ctx,
                &input,
                &mut state,
                &mut paint,
                &fonts,
                &mut widgets,
            );
            ui.button("First");
            ui.button("Second");
            let _ = ui.finish();
        }
        assert_eq!(widgets.len(), 2);
        assert_eq!(widgets[0].label, "First");
        assert_eq!(widgets[1].label, "Second");

        // Pressing Tab focuses the first button.
        input.begin_frame();
        input.apply_event(UiEvent::Key(KeyEvent {
            code: key::KEY_TAB,
            action: KeyAction::Pressed,
            modifiers: Modifiers::NONE,
            symbol: None,
            text: alloc::string::String::new(),
        }));
        {
            let mut ui = Ui::new(
                Size::new(320.0, 200.0),
                &ctx,
                &input,
                &mut state,
                &mut paint,
                &fonts,
                &mut widgets,
            );
            ui.button("First");
            ui.button("Second");
            let _ = ui.finish();
        }
        assert_eq!(state.focused(), Some(widgets[0].id));
        assert!(state.is_keyboard_focused(widgets[0].id));
    }
}

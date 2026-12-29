# fe-ui

Immediate mode widget toolkit for Ferrite OS. `no_std` with `alloc`, `#![forbid(unsafe_code)]`, built on `fe-gfx`, `fe-font`, `fe-theme`, `fe-display`, `fe-image`, `fe-ulib`, `fe-util`, and `fe-abi`.

Applications implement `App`, describe their windows inside `update` (or `update_window`), and react to widget `Response` values. Drawing records a flat `PaintList` that is diffed against the previous frame by `DamageTracker` so only changed rectangles are rasterized and committed. Nothing runs while nothing happens.

## Quick start

```rust,no_run
use fe_ui::{App, Ui, WindowOptions, run};

#[derive(Default)]
struct Counter {
    count: u32,
}

impl App for Counter {
    fn update(&mut self, ui: &mut Ui<'_>) {
        if ui.shortcut("Ctrl+R") {
            self.count = 0;
        }
        ui.heading("Counter");
        ui.label(&alloc::format!("Value: {}", self.count));
        ui.row(|ui| {
            if ui.primary_button("Add").clicked {
                self.count += 1;
            }
            if ui.button("Reset").clicked {
                self.count = 0;
            }
        });
    }
}

pub fn main() -> fe_ulib::Result<()> {
    let options = WindowOptions::new("org.ferrite.counter", "Counter")
        .size(360.0, 220.0)
        .min_size(240.0, 160.0);
    run(Counter::default(), options)
}
```

## What is where

| Module | Purpose |
|---|---|
| `fe_ui::app` | `App`, `WindowOptions`, `WindowCommand`, `Proxy`, `run`, `run_with_proxy`, `load_system_fonts` |
| `fe_ui::context` | `Ui`, `ThemeContext`, `Style`, `StateStore`, `PopupSpec`, `DialogSpec`, `OverlayLayer`, `FrameOutput` |
| `fe_ui::layout` | `StackLayout`, `LayoutCursor`, `PanelSide`, `GridSpec`, `ScrollOptions`, `ScrollState`, `ScrollPhysics`, `SplitState`, `VirtualListRange`, `flex_sizes` |
| `fe_ui::geom` | `Vec2`, `Size`, `Edges`, `Direction`, `MainAlign`, `CrossAlign`, `Length`, `Constraints`, `RectF`, `Region`, `Color` |
| `fe_ui::event` | `UiEvent`, `InputState`, `Response`, `PointerButton`, `PointerShape`, `KeyEvent`, `Modifiers`, `Shortcut`, `Appearance` |
| `fe_ui::paint` | `PaintCmd`, `PaintList`, `Painter`, `DamageTracker`, `render_paint_list` |
| `fe_ui::text` | `EditBuffer` (chunked UTF-8 rope), `Selection`, `CursorPos` |
| `fe_ui::id` | `Id` deterministic 64-bit FNV-1a widget identifiers |
| `fe_ui::widgets` | Standard controls, option structs, and dialogs |
| `fe_ui::testing` | `TestApp`, `TestConfig`, `TestSurface`, `InputScript`, `TestStep` for offscreen verification |

Most types are re-exported at the crate root (`fe_ui::*`).

## Stable IDs and persisted state

Transient UI state such as scroll offsets, text cursors, split ratios, and focus is stored inside `StateStore` under a stable `Id`.

* Call `ui.make_id(key)` to derive an `Id` scoped to the current window and any active `push_id` prefix.
* Wrap repeated rows or dynamic panels with `ui.push_id(index, |ui| ...)` so controls with the same label do not collide.
* Store custom widget state via `ui.state_mut().get_or_insert_with(id, Default::default)`.

## Layout

All layout coordinates are in logical pixels. Spacing, radii, and control sizes come from `ui.metrics()`.

### Rows, columns, and alignment

Use `ui.row` and `ui.column` for standard spacing from the active theme. Use `ui.row_with` and `ui.column_with` with a `StackLayout` to customize gap, `Edges` padding, `MainAlign` (`Start`, `Center`, `End`, `SpaceBetween`, `SpaceAround`), and `CrossAlign` (`Start`, `Center`, `End`, `Stretch`).

```rust,no_run
use fe_ui::{CrossAlign, Edges, MainAlign, StackLayout, Ui};

fn toolbar(ui: &mut Ui<'_>) {
    let layout = StackLayout::row(ui.metrics().space_2)
        .padding(Edges::xy(12.0, 8.0))
        .main_align(MainAlign::SpaceBetween)
        .cross_align(CrossAlign::Center);
    ui.row_with(layout, |ui| {
        ui.heading("Documents");
        ui.primary_button("New");
    });
}
```

### Single-pass flex and wrapping

When slot widths or heights are known up front, `flex_row` and `flex_column` distribute space in a single pass with zero frame latency using `Length::Fixed`, `Length::Fill`, `Length::Fraction`, and `Length::Auto`.

```rust,no_run
use fe_ui::{Length, Size, Ui};

fn header_and_chips(ui: &mut Ui<'_>) {
    ui.flex_row(&[Length::Fixed(180.0), Length::Fill(1.0), Length::Fill(2.0)], |ui, idx, _slot| {
        match idx {
            0 => { ui.label("Sidebar"); }
            1 => { ui.label("Summary"); }
            _ => { ui.label("Details"); }
        }
    });

    let chip_sizes = [Size::new(90.0, 28.0); 8];
    ui.wrap_row(&chip_sizes, 8.0, 8.0, |ui, idx, _rect| {
        ui.button(&alloc::format!("Tag {idx}"));
    });
}
```

### Panels, grids, and split panes

* `ui.panel(PanelSide::Left | Right | Top | Bottom | Center, extent, |ui| ...)` carves docked regions from the available rectangle.
* `ui.grid(GridSpec { columns, column_gap, row_gap, row_height }, count, |ui, index, cell_rect| ...)` activates each cell rectangle automatically so widgets drawn inside the closure land directly in their cell.
* `ui.split_pane(id, Direction::Horizontal, 0.35, |ui| ..., |ui| ...)` draws a draggable divider and persists the ratio under `id`.

### Scroll areas and virtual lists

`ui.scroll_area(id, size, |ui| ...)` creates a vertical scroll viewport. For horizontal or two-axis scrolling, canvas width floors, kinetic momentum control, or keyboard scrolling, use `ui.scroll_area_with`:

```rust,no_run
use fe_ui::{ScrollOptions, Size, Ui};

fn scrollable_pane(ui: &mut Ui<'_>) {
    let id = ui.make_id("log_scroll");
    let opts = ScrollOptions::both()
        .content_width(1200.0)
        .kinetic(true)
        .keyboard_scroll(true);
    let state = ui.scroll_area_with(id, Size::new(500.0, 300.0), opts, |ui| {
        for i in 0..80 {
            ui.label(&alloc::format!("Line {i}"));
        }
    });
    let _ = state.fraction();
}
```

Scroll viewports automatically clip both painting and pointer hit-testing so scrolled-out controls cannot capture clicks. Shift+wheel scrolls horizontally. Dragging an overlay scrollbar thumb or clicking its track updates the scroll offset directly. Kinetic coasting stops automatically when `ThemeContext::reduce_motion` is active. Use `ui.scroll_state(id)` and `ui.set_scroll_offset(id, offset)` for programmatic scrolling.

For large datasets (100,000+ rows), use `ui.virtual_list(id, count, item_height, viewport_height, |ui, index, row_rect| ...)`, which computes only the visible window in constant time and activates `row_rect` before calling the closure.

## Widgets and interaction

Every interactive widget returns a `Response` with `clicked`, `double_clicked`, `secondary_clicked`, `changed`, `hovered`, `pressed`, `focused`, `keyboard_focused`, `dragged`, and `drag_delta`. When an interaction modifies state, `Ui` automatically requests a follow-up repaint so widgets drawn earlier in the same `update` pass reflect the new state immediately.

Use `ui.with_disabled(true, |ui| ...)` to disable a subtree of controls.

## Large text editing with `EditBuffer`

`EditBuffer` is backed by a pure safe-Rust chunked UTF-8 rope tested up to 20 MiB. Text editors and multi-line inputs share it directly without copying the whole document on every edit:

```rust,no_run
use fe_ui::EditBuffer;

let mut buf = EditBuffer::from_text("first line
second line");
buf.move_line_end(false);
buf.insert("!");
buf.move_down(false);
buf.select_word_at(buf.cursor());
let copied = buf.copy_selected();
assert!(!copied.is_empty());
assert!(buf.undo());
assert!(buf.redo());
```

Key capabilities:

* UTF-8 char-boundary clamping (`clamp_boundary`) on all cursor and range operations
* Character, word, and line movement with sticky preferred column across `move_up` / `move_down`
* Double-click word selection (`select_word_at`) and triple-click line selection (`select_line_at`)
* Clipboard helpers (`copy_selected`, `cut_selected`) and bounded undo/redo history (`set_max_undo`)
* Zero-copy chunk iteration (`for_each_chunk_in_range`) and line queries (`line_count`, `line_range`, `line_to_string`)

## Keyboard focus, shortcuts, and navigation

* `Tab` and `Shift+Tab` cycle across focusable controls in draw order.
* Focus rings are drawn only for keyboard focus (`ui.is_keyboard_focused(id)` and `ui.draw_focus_ring(rect, radius)`), never after a mouse click.
* `ui.shortcut("Ctrl+S")` matches key chords against the active modifiers and returns `true` on the press frame.
* `ui.navigate_list(id, &mut selected, count, page_size)` handles `Up`, `Down`, `Home`, `End`, `PageUp`, and `PageDown` when `id` is focused.
* Terminals and code editors call `ui.consume_tab(id)` (or `ui.capture_tab()`) so `Tab` and `Shift+Tab` stay inside the control instead of moving focus away.

## Custom drawing and incremental damage

Use `ui.canvas(size, |painter, rect, response| ...)` for custom graphics, meters, or interactive canvases:

```rust,no_run
use fe_ui::{Point, Size, Ui};

fn status_dot(ui: &mut Ui<'_>, online: bool) {
    let color = if online { ui.colors().ok } else { ui.colors().danger };
    ui.canvas(Size::new(24.0, 24.0), |painter, rect, _| {
        painter.fill_circle(Point::new(rect.center().x, rect.center().y), 6.0, color);
    });
}
```

`Painter` records `PaintCmd` entries into `PaintList` (rectangles, rounded rectangles, circles, crisp 1-pixel lines, shadows, focus rings, laid-out text, `fe-theme` icons, `fe-image` bitmaps, and nested clips). Between frames, `DamageTracker::diff` compares command lists with clip-stack awareness and produces minimal dirty rectangles in screen pixels. The rasterizer (`render_paint_list`) culls commands outside the damaged clip so incremental redraws produce the exact same pixels as a full redraw.

## Multi-window apps, popups, and dialogs

Secondary windows are opened and closed through `Ui` commands and handled in `App::update_window`:

```rust,no_run
use fe_ui::{App, Id, Ui, WindowId, WindowOptions};

struct MultiApp;

impl App for MultiApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        if ui.button("Open Inspector").clicked {
            ui.open_window(
                Id::new("inspector"),
                WindowOptions::new("org.ferrite.app", "Inspector").size(320.0, 240.0),
            );
        }
    }

    fn update_window(&mut self, _window_id: WindowId, ui: &mut Ui<'_>) {
        if ui.window_key() == Id::new("inspector") {
            ui.heading("Inspector");
            if ui.button("Close").clicked {
                ui.close_window();
            }
        } else {
            self.update(ui);
        }
    }
}
```

Overlays are declared in immediate mode:

* `ui.popup(PopupSpec { id, anchor, size, label }, |ui| ...)` anchors a popup near `anchor`, blocks click-through to overlapped controls, and renders as a native compositor popup window under `run` / `run_with_proxy`. Check `ui.popup_dismissed(id)` to close it on Escape, outside click, or compositor dismissal.
* `ui.dialog(DialogSpec { id, title, size, modal, native_window }, |ui| ...)` displays a centered dialog. When `modal` is `true`, background pointer events are blocked and Tab focus cycles strictly inside the dialog.

## Background threads and animations

The event loop sleeps until an event, timer, or wake arrives.

* Call `ui.request_repaint_after(Duration::from_millis(500))` for clocks or timed animations.
* Call `run_with_proxy(options, |proxy| MyApp::new(proxy))` to obtain a cloneable `Send + Sync` `Proxy`. Background worker threads call `proxy.wake()` when new data is ready.

## Themes, appearance, and scaling

`ThemeContext` tracks the active `Theme`, display `scale` (1.0 to 2.0), `reduce_motion`, `clock_24h`, and `wallpaper`. When the compositor sends `AppearanceChanged`, `fe-ui` updates `ThemeContext`, notifies `App::on_appearance_changed`, invalidates cached damage across all open windows, and triggers an immediate redraw. Read colors, metrics, and fonts from `ui.colors()`, `ui.metrics()`, and `ui.fonts()` rather than hardcoding values so Core Light, Core Dark, and High Contrast work automatically.

## Headless testing with `fe_ui::testing`

Every application can be tested without a compositor using `TestApp` and `InputScript`:

```rust,no_run
use fe_ui::testing::{InputScript, TestApp, TestConfig};
use fe_ui::{Accent, App, ThemeId, Ui};

#[derive(Default)]
struct HelloApp {
    clicks: u32,
}

impl App for HelloApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        ui.label(&alloc::format!("Clicks: {}", self.clicks));
        if ui.primary_button("Tap").clicked {
            self.clicks += 1;
        }
    }
}

fn test_hello() {
    let cfg = TestConfig::new(360.0, 240.0)
        .scale(1.5)
        .theme_id(ThemeId::CoreDark, Accent::Enamel);
    let mut app = TestApp::new(HelloApp::default(), cfg).unwrap();

    let script = InputScript::new()
        .click_label("Tap")
        .step();
    app.run_script(&script).unwrap();

    assert_eq!(app.app().clicks, 1);
    assert!(app.labels().contains(&"Clicks: 1"));
    assert!(app.assert_damage_matches_full().is_ok());
}
```

Useful `TestApp` methods:

* Input replay: `move_to`, `click_at`, `double_click_at`, `triple_click_at`, `right_click_at`, `click_label`, `drag`, `scroll`, `scroll_with_modifiers`, `type_text`, `press_key`, `press_shortcut`, `set_clipboard`, `advance_time`, `resize`, `apply_appearance`, `set_theme`, `set_scale`, `dismiss_popup`, `run_script`, `drain_repaints`
* Inspection: `widgets`, `labels`, `find_by_label`, `find_all_by_label`, `find_by_kind`, `find_by_id`, `widget_rect`, `focused_id`, `is_keyboard_focused`, `last_damage`, `is_damage_partial`, `last_clipboard_written`, `overlays`, `overlay_labels`, `render_overlay`
* Multi-window: `window_count`, `window_ids`, `window_id_for_key`, `focus_window_by_key`, `close_window`, `assert_all_windows_damage_matches_full`
* Pixel verification: `assert_damage_matches_full`, `surface`, `encode_png`, `save_png`

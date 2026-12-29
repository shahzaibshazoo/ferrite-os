# fe-ui, the widget toolkit

* State on 29 December 2026: **core toolkit complete (Track 18), widget visual polish and gallery in progress (Track 19)**
* Paths: `crates/fe-ui`
* Builds on: [gfx](gfx.md), [font](font.md), [theme](theme.md), [display](display.md), [ulib](ulib.md), [image](image.md), [util](util.md)

## Ownership boundary

The crate is split along a clean directory boundary so parallel tracks do not conflict:

* **Track 18** owns the core toolkit in `crates/fe-ui/src/` outside `widgets/`: `lib.rs`, `app.rs`, `context.rs`, `event.rs`, `geom.rs`, `id.rs`, `layout.rs`, `paint.rs`, `text.rs`, `testing.rs`, plus integration tests in `crates/fe-ui/tests/` and `crates/fe-ui/README.md`.
* **Track 19** owns `crates/fe-ui/src/widgets/` (starting from `widgets/mod.rs`), expanding all standard controls, popups, dialogs, visual states, widget polish, and the multi-page `gallery` example while preserving the public method signatures on `Ui`.
* **Tracks 32 to 39** (desktop and GUI applications) build strictly against the top-level re-exports of `fe_ui` and `fe_ui::testing`.

## Public interface contract

### Application lifecycle and multi-window model (`fe_ui::app`)

* `WindowId` (re-exported from `fe_display`), `PRIMARY_WINDOW` (`1`), and `primary_window_key() -> Id`.
* `App` trait: requires `fn update(&mut self, ui: &mut Ui<'_>)` for single-window apps, with optional multi-window and lifecycle defaults:
  * `update_window(&mut self, window_id: WindowId, ui: &mut Ui<'_>)`: defaults to `self.update(ui)`. Multi-window apps either override `update_window` or inspect `ui.window_id()`, `ui.window_key()`, and `ui.is_primary_window()`.
  * `on_close_requested(&mut self) -> bool` and `on_window_close_requested(&mut self, window_id: WindowId) -> bool` (defaults to `on_close_requested`).
  * `on_event(&mut self, event: &UiEvent)` and `on_window_event(&mut self, window_id: WindowId, event: &UiEvent)` (defaults to `on_event`).
  * `on_window_opened(&mut self, window_id: WindowId, key: Id)` and `on_window_closed(&mut self, window_id: WindowId, key: Id)`.
  * `on_appearance_changed(&mut self, appearance: &Appearance)`.
* `WindowOptions`: builder for `app_id`, `title`, `icon`, `size`, `min_size`, `max_size`, `kind` (`fe_display::WindowKind`), optional `theme` and `scale`, and `to_window_spec(scale)`.
* `WindowCommand`: commands queued by `Ui` and executed by the runtime loop (`SetTitle`, `SetPointer`, `SetClipboard`, `RequestClipboard`, `SetState`, `Notify`, `OpenWindow { key, options }`, `CloseWindow(Id)`, `OpenPopup(PopupSpec)`, `OpenDialog(DialogSpec)`, `Close`).
* `Proxy`: cloneable `Send + Sync` wake handle (`wake`, `has_pending_wake`, `take_wake`, `wake_count`) for background worker threads.
* `run(app, options)` and `run_with_proxy(options, make_app)`: multi-window `fe-display` client event loop with per-window shared-memory `WindowBuffer`, incremental damage redraw, native compositor child windows for popups (`WindowKind::Popup`) and `native_window: true` dialogs (`WindowKind::Dialog`) with live `Request::Move` (popups) and `Request::Resize` synchronization, and immediate appearance updates with full damage invalidation across all open windows.
* `load_system_fonts() -> FontSet`: loads IBM Plex fonts from `/usr/share/fonts/plex` on Ferrite with host fallback to `third_party/fonts/plex` during desktop development.

### Popups and dialogs (`fe_ui::context`)

* `PopupSpec { id, anchor, size, label }` and `DialogSpec { id, title, size, modal, native_window }` describe overlay geometry and policy.
* Content is supplied directly in immediate mode through closures:
  * `ui.popup(spec, |ui| ...)` anchors a floating popup below `spec.anchor` (flipping above or clamping horizontally inside the window), records its paint list and widget records into an `OverlayLayer`, blocks click-through to overlapped parent controls, and renders above the parent window (or in a real compositor `WindowKind::Popup` window when running under `run` / `run_with_proxy`).
  * `ui.dialog(spec, |ui| ...)` centers a dialog with chrome and optional title header, records its content into an `OverlayLayer`, and when `spec.modal` is true paints a modal scrim (for inline rendering), blocks pointer interaction on background controls, and restricts Tab focus cycling strictly inside the dialog.
  * `ui.popup_dismissed(id) -> bool` returns true on compositor `PopupDismissed`, Escape key, or a primary click outside the popup's previous-frame bounds.
* `OverlayKind` (`Popup(PopupSpec)` or `Dialog(DialogSpec)`), `OverlayLayer` (`kind`, `rect`, `paint`, `widgets`, plus `id()`, `is_popup()`, `is_dialog()`, `is_modal()`, `is_native_window()`, and `local_paint_list(clear_color)`), and `FrameOutput` returned by `Ui::finish_frame()` (with `Ui::finish()` retained for single-surface callers).

### Geometry, IDs, and layout (`fe_ui::geom`, `fe_ui::id`, `fe_ui::layout`)

* `Id`: deterministic 64-bit FNV-1a widget identifier (`Id::NULL`, `Id::new`, `Id::with`, `Id::with_str`, `Id::with_index`, `Id::from_raw`, `Id::raw`).
* Geometry: `Vec2`, `Size`, `Edges`, `Direction`, `MainAlign`, `CrossAlign`, `Length` (`Auto`, `Fixed`, `Fill`, `Fraction`), `Constraints`, `exp_neg_f32`, plus re-exports `Color`, `Point`, `Rect`, `RectF`, `Region` from `fe-gfx`, and helpers `scale_rect`, `to_display_rect`, `from_display_rect`.
* Layout primitives: `PanelSide` (`Left`, `Right`, `Top`, `Bottom`, `Center`), `StackLayout`, `GridSpec`, `ScrollOptions`, `ScrollState` (with vertical/horizontal scrollbar track and thumb geometry and fraction helpers), `ScrollPhysics` (exponential-decay kinetic coasting disabled automatically under `reduce_motion`), `SplitState`, `VirtualListRange::compute` (constant-time windowing for 100,000+ rows), `flex_sizes`, and `LayoutCursor`.
* Single-pass flex and wrapping: `flex_row`, `flex_column`, and `wrap_row` distribute `Length` specs and multi-line wrapped items in one pass. `row_with` and `column_with` remember item sums and cross extents for `MainAlign` (`Start`, `Center`, `End`, `SpaceBetween`, `SpaceAround`) and `CrossAlign` (`Start`, `Center`, `End`, `Stretch`).
* Row and column sizing: `row()` / `row_with()` preserve each child's full natural height rather than clamping to a fixed row height, and multiple `column()` / `column_with()` containers inside a row share the available width cleanly with non-zero width for every column.
* Configurable scroll areas and virtual lists: `scroll_area` and `scroll_area_with` support vertical, horizontal, and two-axis scrolling, Shift+wheel horizontal scrolling, kinetic physics, interactive overlay scrollbars (thumb drag and track page jump without leaking clicks to content underneath), keyboard navigation (`Up`, `Down`, `Left`, `Right`, `PageUp`, `PageDown`, `Home`, `End`), and programmatic `scroll_state` / `set_scroll_offset`.
* Automatic cell and row rectangles: `grid(spec, count, |ui, index, cell_rect| ...)` and `virtual_list(id, count, item_height, viewport_height, |ui, index, row_rect| ...)` activate `cell_rect` / `row_rect` internally via `with_rect` before invoking the closure, so widgets called directly inside the closure land inside their assigned cell or row without a manual `with_rect` call. The `RectF` argument is still passed for convenience and custom painting.

### Events, focus, and interaction (`fe_ui::event`, `fe_ui::context`)

* `PointerButton`, `PointerState`, `KeyEvent`, `ScrollDelta`, `UiEvent` (with `UiEvent::from_display`), `InputState` (including `popup_dismissed`), and `Response` (`id`, `rect`, `clicked`, `double_clicked`, `secondary_clicked`, `changed`, `hovered`, `pressed`, `focused`, `keyboard_focused`, `dragged`, `drag_delta`).
* Re-exports from `fe-display` and `fe-abi`: `Appearance`, `KeyAction`, `Modifiers`, `PointerShape`, `Shortcut`, `WindowId`, `WindowState`, and `fe_ui::key` (`fe_abi::input`).
* `ThemeContext`: holds `Theme`, `scale` (1.0 to 2.0), `reduce_motion`, `clock_24h`, and `wallpaper`. Supports `from_appearance`, `from_config_str` (parses `appearance.conf` via `fe-util`), `apply_appearance`, `scaled_style`, and `motion_ms`.
* `Style`: scoped visual overrides (`spacing`, `padding`, `radius`, `text_color`, `surface_color`, `border_color`, `enabled`).
* `StateStore`: typed per-`Id` state storage (`get`, `get_mut`, `get_or_insert_with`, `remove`) plus focus and keyboard tab-order tracking (`focused`, `is_focused`, `is_keyboard_focused`, `request_focus`, `clear_focus`).
* `Ui`: immediate-mode context providing window identity (`window_id`, `window_key`, `is_primary_window`), theme accessors, layout containers (`row`, `row_with`, `column`, `column_with`, `flex_row`, `flex_column`, `wrap_row`, `panel`, `grid`, `scroll_area`, `scroll_area_with`, `split_pane`, `virtual_list`, `with_rect`), hit-test clipping (`clip_rect`, `with_clip_rect`, applied automatically in `scroll_area`, `scroll_area_with`, and `virtual_list` so scrolled-out widgets cannot capture clicks outside the visible viewport), ID scoping (`make_id`, `push_id`), interaction (`interact`, `request_focus`, `request_keyboard_focus`, `clear_focus`, `focused_id`, `is_focused`, `is_keyboard_focused`, `key_pressed`, `key_pressed_or_repeat`, `navigate_list`, `draw_focus_ring`, `shortcut`, `set_pointer`), Tab capture (`capture_tab`, `wants_tab`, `consume_tab`, `tab_captured` so focused terminals and editors can consume Tab / Shift+Tab without losing focus), custom drawing (`painter`, `measure_text`, `canvas`), repaint scheduling (`request_repaint`, `request_repaint_after`, requested automatically when clicks or widget interactions change state so preceding widgets redraw on the next pass), multi-window commands (`open_window`, `close_window`, `close_window_by_key`), immediate-mode overlays (`popup`, `dialog`, `popup_dismissed`), clipboard, and widget recording (`record_widget`).

### Painting, damage, and text editing (`fe_ui::paint`, `fe_ui::text`)

* `PaintCmd` (with `bounds()` covering AA padding and visual wrapped text lines and `translated(dx, dy)` for standalone overlay surfaces), `PaintList`, and `Painter`: records flat vector primitives, rounded rectangles, crisp 1-pixel lines, shadows, focus rings, laid-out text, `fe-theme` line/app icons, `fe-image` bitmaps, and nested clips.
* `DamageTracker::diff`: compares consecutive `PaintList` frames with clip-stack awareness to compute minimal damaged pixel regions (`fe_gfx::Region`), intersecting changed command bounds with active clip rectangles while falling back safely if clip-stack structures diverge.
* `render_paint_list`: software rasterizer using `fe-gfx::Canvas`, `fe-font`, and `fe-theme`, supporting both full redraws and clipped damage passes with conservative device-clip culling.
* `EditBuffer`, `Selection`, and `CursorPos`: pure safe-Rust chunked UTF-8 rope (`CHUNK_TARGET = 4096`, `CHUNK_MAX = 8192`, `CHUNK_MIN = 1024`) with lazy flat cache via `fe_ulib::sync::OnceLock`, char-boundary safety, multi-line navigation with sticky preferred column, word and line selection, clipboard cut/copy, and bounded undo/redo. Verified on 20 MiB documents in `crates/fe-ui/tests/edit_buffer.rs`.

### Widgets (`fe_ui::widgets`, owned by Track 19)

Public widget option and result types: `ButtonStyle`, `LabelStyle`, `BadgeTone`, `ToastKind`, `TextFieldOptions`, `TableColumn`, `SortOrder`, `MenuItem`, `ChartSeries`, `FileChooserMode`, `FileChooserResult`, `MessageBoxButtons`, `MessageBoxResult`.

`Ui` widget methods provided with working baseline implementations for Track 19 to expand: `label`, `label_styled`, `heading`, `section_title`, `caption`, `button`, `primary_button`, `danger_button`, `flat_button`, `button_styled`, `icon_button`, `checkbox`, `toggle`, `radio`, `segmented_control`, `slider`, `number_field`, `progress_bar`, `spinner`, `text_field`, `text_field_with`, `search_field`, `text_area`, `combo_box`, `list_item`, `sidebar_item`, `tabs`, `breadcrumbs`, `separator`, `card`, `collapsible`, `badge`, `status_bar`, `empty_state`, `tooltip`, `toast`, `image_view`, `line_chart`, `bar_meter`, `color_picker`, `table_header`, `menu_bar`, `context_menu`, `message_box`, and `file_chooser`.

### Headless testing (`fe_ui::testing`)

* `TestConfig`: configures logical width, height, display scale (1.0 to 2.0), `Theme` (or `ThemeId` and `Accent`), `reduce_motion`, and `FontSet`.
* `TestSurface`: offscreen `fe-gfx::Surface` with pixel readback, `to_image`, `encode_png`, and `save_png(path)`.
* `InputScript` and `TestStep`: deterministic script replay (`move_to`, `click_at`, `double_click_at`, `triple_click_at`, `right_click_at`, `click_label`, `drag`, `scroll`, `type_text`, `press_key`, `shortcut`, `advance`, `resize`, `set_theme`, `set_scale`, `apply_appearance`, `set_clipboard`, `focus_window_by_key`, `dismiss_popup`, `step`).
* `TestApp<A: App>`: runs single-window and multi-window applications offscreen without a compositor, manages secondary windows opened via `ui.open_window`, exposes `widgets()`, `labels()`, `find_by_label()`, `find_all_by_label()`, `find_by_kind()`, `find_by_id()`, `widget_rect()`, `focused_id()`, `is_keyboard_focused()`, `last_damage()`, `is_damage_partial()`, `last_clipboard_written()`, `drain_repaints()`, `last_commands()`, `repaint_after()`, `scroll_with_modifiers()`, `triple_click_at()`, `apply_appearance()`, `set_clipboard()`, `assert_damage_matches_full()`, `assert_all_windows_damage_matches_full()`, `encode_png()`, `save_png(path)`, multi-window helpers (`active_window_id`, `active_window_key`, `window_ids`, `window_keys`, `window_count`, `window_id_for_key`, `window_title`, `focus_window`, `focus_window_by_key`, `close_window`, `window_surface`, `window_widgets`, `window_labels`), and overlay helpers (`overlays`, `window_overlays`, `find_overlay`, `overlay_labels`, `render_overlay`, `dismiss_popup`).

## Verification and performance

Integration tests in `crates/fe-ui/tests/` verify:

* `edit_buffer.rs`: chunked UTF-8 rope editing, multi-line sticky column, word/line selection, undo/redo, and 20 MiB document throughput.
* `layout_and_scroll.rs`: `flex_sizes`, `flex_row`, `flex_column`, `wrap_row`, `MainAlign`/`CrossAlign`, kinetic scrolling (and suppression under `reduce_motion`), interactive scrollbar drag and track jump, Shift+wheel horizontal scrolling, keyboard scroll, and 100,000-row virtual list.
* `paint_and_damage.rs`: clip-stack-aware partial damage across scrolled and overlapping controls, rasterizer device-clip culling, pixel-exact equality against full redraws, and 900 x 600 frame budgets (incremental update under 4 ms, full draw under 8 ms).
* `events_focus_theme.rs`: keyboard focus ring visibility (keyboard vs mouse), `navigate_list`, `consume_tab`, `triple_click_at`, clipboard round-trip, live `Appearance` updates (theme, accent, scale, font size, reduce motion), and `InputScript` replay.

## Remaining work for Track 19

* **Track 19**: complete visual polish and interaction for every widget in `crates/fe-ui/src/widgets/`, popup menus with submenus using `ui.popup`, sortable and resizable tables, full color picker, real filesystem file chooser dialog using `ui.dialog`, and the multi-page `gallery` example rendered in Core Light, Core Dark, and High contrast at scale 1.0 and 1.5.

## Task

All applications are written with this toolkit, so its interface must be small, clear and pleasant, and its widgets must look and feel finished. It is an immediate mode toolkit: an application implements a trait App { fn update(&mut self, ui: &mut Ui) } which describes the whole window each time something happens, widgets return a Response (clicked, double_clicked, changed, hovered, focused, dragged). State such as scroll positions, text cursors and open menus is kept by the toolkit under stable ids.
- Drawing is recorded as a list of commands, compared with the previous list, and only the areas that changed are drawn again and committed. Nothing runs while nothing happens. ui.request_repaint_after(duration) for clocks and animations. Background work: a Proxy that other threads use to wake the window.
- Layout: rows, columns, grids, panels (left, right, top, bottom, centre), fixed, flexible and content sizes, alignment, spacing from the theme, scroll areas in both directions with wheel, dragging, keyboard and kinetic feel, split panes that can be dragged. Virtual lists and tables for a hundred thousand rows.
- Widgets: label (rich text, selectable, wrapped, ellipsis), heading, button (normal, primary, danger, flat, icon, with menu), icon button with tooltip, toggle switch, check box, radio, segmented control, slider with value, number field, progress bar and spinner, text field with placeholder, icon, clear button and password mode, multi line text area, combo box, list item with icon, sidebar item, table with sortable and resizable columns, tabs, breadcrumbs, menu bar, context menu with submenus, icons, shortcuts and check marks, dialog (modal inside the window, and as real dialog windows), message box, toast, tooltip, card, separator, collapsible section, badge, colour picker, image view, line chart and bar meter for the system monitor, empty state, search field with results, status bar, file chooser dialog (open, save, choose directory).
- Text editing in fields: cursor movement by character, word, line, selection with mouse and keyboard, double and triple click, clipboard, undo and redo, scrolling to the cursor, right behaviour with UTF-8. Provide the edit buffer as a separate type that the text editor can reuse for large files (rope or gap buffer, tested up to 20 MB).
- Full keyboard use: tab order, arrow keys in lists and menus, Enter, Escape, Space, mnemonics or shortcuts registered with ui.shortcut("Ctrl+S"). Visible focus ring only for keyboard focus.
- Popups and menus are real popup windows so that they can leave the window, and stay on the screen. Appearance changes (theme, accent, scale, font size) apply at once. Custom drawing through ui.canvas(size, |painter, rect, response| ...).
- run(app, options) for programs, several windows per program. testing module: render an application without a compositor into an image at a size, scale and theme, feed it a script of events (move, click by label, type, key), read back labels and widget rectangles for assertions, save PNG. All application authors rely on it.
Performance goal: an update of a normal window takes below 4 ms on the laptop, drawing below 8 ms for 900 x 600.
Example "gallery" shows every widget in every state on several pages. Render it in Core Light, Core Dark and High contrast, at scale 1.0 and 1.5, look at them, compare spacing, alignment, baselines, borders and states like a demanding designer, and fix what you see. Repeat until you would ship it. Tests for layout, focus, text editing, list virtualisation, damage calculation (drawing only the damage gives exactly the same picture as drawing everything). README.md with a complete tutorial for application authors.

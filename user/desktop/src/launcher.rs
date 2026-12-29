//! Application launcher overlay with fuzzy search, keyboard navigation and Super key trigger.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_display::KeyAction;
use fe_font::{Align, Ellipsis, Wrap};
use fe_gfx::{Point, RectF};
use fe_ui::key::{
    KEY_DOWN, KEY_END, KEY_ENTER, KEY_ESC, KEY_HOME, KEY_KPENTER, KEY_LEFT, KEY_LEFTMETA,
    KEY_RIGHT, KEY_RIGHTMETA, KEY_TAB, KEY_UP,
};
use fe_ui::{ButtonStyle, KeyEvent, LabelStyle, Size, Ui};
use fe_util::text::fuzzy::fuzzy_match;

use crate::apps::{AppRegistry, HandlerTable};
use crate::ipc::PowerAction;

/// Kind of entry surfaced in launcher results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherKind {
    /// Installed Ferrite application.
    Application,
    /// Settings page shortcut.
    Settings,
    /// Recently opened file.
    RecentFile,
}

/// One ranked search result inside the launcher overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LauncherItem {
    /// Stable identifier.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Secondary subtitle (category, settings section or file path).
    pub subtitle: String,
    /// Command line executed on launch (or program path when `args` is `Some`).
    pub exec: String,
    /// Pre-split argument vector for entries such as recent files whose paths may contain spaces or quotes.
    pub args: Option<Vec<String>>,
    /// Icon name (`fe-theme` app icon for applications, line icon for others).
    pub icon: String,
    /// Category of entry.
    pub kind: LauncherKind,
    /// Fuzzy relevance score (higher is better).
    pub score: i32,
}

/// Action returned when the user interacts with the launcher overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LauncherAction {
    /// Launch the selected command line or structured `(program, args)`.
    Launch {
        /// Display title of the launched item.
        title: String,
        /// Command line to execute (or program path when `args` is `Some`).
        exec: String,
        /// Optional pre-split argument vector passed directly without re-splitting.
        args: Option<Vec<String>>,
    },
    /// User pressed Lock or Power in the launcher footer.
    Power(PowerAction),
    /// Launcher was dismissed.
    Closed,
}

/// Tracks standalone Super/Meta key taps so pressing Super alone toggles the launcher
/// while chords such as Super+L do not trigger it.
#[derive(Clone, Copy, Debug, Default)]
pub struct SuperKeyTracker {
    meta_down: bool,
    other_key_pressed: bool,
}

impl SuperKeyTracker {
    /// Creates an idle Super-key tap tracker.
    pub fn new() -> SuperKeyTracker {
        SuperKeyTracker::default()
    }

    /// Feeds a keyboard event and returns `true` when a standalone Super tap completes.
    pub fn on_key(&mut self, event: &KeyEvent) -> bool {
        let is_meta = matches!(event.code, KEY_LEFTMETA | KEY_RIGHTMETA);
        match event.action {
            KeyAction::Pressed => {
                if is_meta {
                    self.meta_down = true;
                    self.other_key_pressed = false;
                } else if self.meta_down {
                    self.other_key_pressed = true;
                }
                false
            }
            KeyAction::Repeated => false,
            KeyAction::Released => {
                if is_meta {
                    let tapped = self.meta_down && !self.other_key_pressed;
                    self.meta_down = false;
                    self.other_key_pressed = false;
                    tapped
                } else {
                    false
                }
            }
        }
    }

    /// Resets any in-flight Super press (such as on focus loss or lock transition).
    pub fn reset(&mut self) {
        self.meta_down = false;
        self.other_key_pressed = false;
    }
}

/// Application launcher overlay state.
#[derive(Clone, Debug, Default)]
pub struct Launcher {
    open: bool,
    query: String,
    selected: usize,
    focus_search_pending: bool,
    results: Vec<LauncherItem>,
    last_query: String,
    dirty: bool,
}

impl Launcher {
    /// Creates a closed launcher.
    pub fn new() -> Launcher {
        Launcher {
            open: false,
            query: String::new(),
            selected: 0,
            focus_search_pending: false,
            results: Vec::new(),
            last_query: String::new(),
            dirty: true,
        }
    }

    /// True while the launcher overlay is visible.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens the launcher, resetting the query and selecting the first item.
    pub fn open(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected = 0;
        self.focus_search_pending = true;
        self.dirty = true;
    }

    /// Closes the launcher and clears the search query.
    pub fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected = 0;
        self.focus_search_pending = false;
        self.dirty = true;
    }

    /// Toggles the launcher open or closed.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Current search query string.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Sets the search query programmatically and refreshes results.
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.selected = 0;
        self.dirty = true;
    }

    /// Currently highlighted result index.
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// Currently filtered and ranked results.
    pub fn results(&self) -> &[LauncherItem] {
        &self.results
    }

    /// Recomputes filtered and ranked results against `registry` and `handlers`.
    pub fn refresh_results(&mut self, registry: &AppRegistry, handlers: &HandlerTable) {
        self.results = search_items(&self.query, registry, handlers);
        self.last_query = self.query.clone();
        self.dirty = false;
        if self.results.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.results.len() {
            self.selected = self.results.len() - 1;
        }
    }

    /// Moves selection by signed offset (wrapping cleanly).
    pub fn move_selection(&mut self, delta: isize) {
        let len = self.results.len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let cur = self.selected as isize;
        let next = (cur + delta).rem_euclid(len as isize);
        self.selected = next as usize;
    }

    /// Activates the currently selected result, closing the launcher and returning a launch action.
    pub fn activate_selected(&mut self) -> Option<LauncherAction> {
        let item = self.results.get(self.selected)?.clone();
        self.close();
        Some(LauncherAction::Launch {
            title: item.title,
            exec: item.exec,
            args: item.args,
        })
    }

    /// Renders the launcher overlay centered inside `screen_rect`.
    pub fn show(
        &mut self,
        ui: &mut Ui<'_>,
        screen_rect: RectF,
        registry: &AppRegistry,
        handlers: &HandlerTable,
    ) -> Option<LauncherAction> {
        if !self.open {
            return None;
        }
        if self.dirty || self.last_query != self.query {
            self.refresh_results(registry, handlers);
        }

        let metrics = *ui.metrics();
        let colors = *ui.colors();
        let fonts = *ui.fonts();
        let shadow = ui.theme().shadows.dialog;

        // Scrim behind launcher. clicking outside closes the launcher.
        {
            let mut p = ui.painter();
            p.fill_rect(screen_rect, colors.scrim);
        }

        let panel_w = 640.0f32.min((screen_rect.w - metrics.space_6).max(320.0));
        let panel_h = 460.0f32.min((screen_rect.h - metrics.space_8).max(280.0));
        let panel_rect = RectF::new(
            screen_rect.x + (screen_rect.w - panel_w) * 0.5,
            screen_rect.y + (screen_rect.h - panel_h) * 0.5,
            panel_w,
            panel_h,
        );

        // Escape closes immediately.
        if ui.key_pressed(KEY_ESC) {
            self.close();
            return Some(LauncherAction::Closed);
        }

        // Click outside the launcher panel closes it.
        if ui.input().pointer.primary_pressed()
            && ui
                .input()
                .pointer
                .pos
                .is_some_and(|pt| !panel_rect.contains(pt.x, pt.y))
        {
            self.close();
            return Some(LauncherAction::Closed);
        }

        // Paint floating launcher card.
        {
            let mut p = ui.painter();
            p.shadow(panel_rect, metrics.radius_window, shadow);
            p.fill_round_rect(panel_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(
                panel_rect,
                metrics.radius_window,
                metrics.line,
                colors.line_strong,
            );
        }

        // Handle keyboard navigation before painting items so highlight updates this frame.
        let grid_cols = if self.query.trim().is_empty() {
            4usize
        } else {
            1usize
        };
        if ui.key_pressed_or_repeat(KEY_DOWN) {
            self.move_selection(grid_cols as isize);
            ui.request_repaint();
        } else if ui.key_pressed_or_repeat(KEY_UP) {
            self.move_selection(-(grid_cols as isize));
            ui.request_repaint();
        } else if ui.key_pressed_or_repeat(KEY_RIGHT) && grid_cols > 1 {
            self.move_selection(1);
            ui.request_repaint();
        } else if ui.key_pressed_or_repeat(KEY_LEFT) && grid_cols > 1 {
            self.move_selection(-1);
            ui.request_repaint();
        } else if ui.key_pressed_or_repeat(KEY_TAB) {
            let step = if ui.input().modifiers.shift { -1 } else { 1 };
            self.move_selection(step);
            ui.capture_tab();
            ui.request_repaint();
        } else if ui.key_pressed(KEY_HOME) {
            self.selected = 0;
            ui.request_repaint();
        } else if ui.key_pressed(KEY_END) && !self.results.is_empty() {
            self.selected = self.results.len() - 1;
            ui.request_repaint();
        }

        let enter_pressed = ui.key_pressed(KEY_ENTER) || ui.key_pressed(KEY_KPENTER);

        let mut action: Option<LauncherAction> = None;
        let inner = panel_rect.inset(metrics.space_4);
        let layout = fe_ui::StackLayout::column(metrics.space_3);
        let search_id = ui.make_id(("text_field", "search"));

        ui.with_rect(inner, layout, |ui| {
            // Search input row
            let prev_query = self.query.clone();
            if self.focus_search_pending {
                ui.request_focus(search_id);
                self.focus_search_pending = false;
            }
            let search_resp =
                ui.search_field(&mut self.query, "Search applications, settings and files");
            ui.record_widget(
                search_id,
                "search_field",
                "Launcher search",
                search_resp.rect,
            );
            if self.query != prev_query {
                self.selected = 0;
                self.refresh_results(registry, handlers);
            }

            ui.separator();

            // Results area (leave 44 px for footer)
            let avail = ui.available_rect();
            let footer_h = 40.0;
            let results_h = (avail.h - footer_h - metrics.space_2).max(120.0);
            let results_rect = ui.allocate(Size::new(avail.w, results_h));

            if self.results.is_empty() {
                ui.with_rect(
                    results_rect,
                    fe_ui::StackLayout::column(metrics.space_2),
                    |ui| {
                        ui.empty_state(
                            "search",
                            "No matching applications",
                            "Try another name or keyword.",
                        );
                    },
                );
            } else if self.query.trim().is_empty() {
                // Grid view of applications when search is empty
                let cols = 4usize;
                let gap = metrics.space_2;
                let cell_w = ((results_rect.w - gap * (cols as f32 - 1.0)) / cols as f32).max(72.0);
                let cell_h = 84.0;
                let max_rows = crate::config::floor_f32((results_rect.h + gap) / (cell_h + gap))
                    .max(1.0) as usize;
                let visible_cap = cols * max_rows;
                let start_row = if self.selected >= visible_cap {
                    (self.selected / cols).saturating_sub(max_rows - 1)
                } else {
                    0
                };
                let start_idx = start_row * cols;

                for (slot, (idx, item)) in self
                    .results
                    .iter()
                    .enumerate()
                    .skip(start_idx)
                    .take(visible_cap)
                    .enumerate()
                {
                    let col = slot % cols;
                    let row = slot / cols;
                    let rx = results_rect.x + col as f32 * (cell_w + gap);
                    let ry = results_rect.y + row as f32 * (cell_h + gap);
                    let cell_rect = RectF::new(rx, ry, cell_w, cell_h);

                    let cid = ui.make_id(("launcher_grid_item", &item.id));
                    let resp = ui.interact(cid, cell_rect, true);
                    ui.record_widget(cid, "button", item.title.clone(), cell_rect);

                    let is_selected = idx == self.selected;
                    let bg = if is_selected {
                        colors.accent_soft
                    } else if resp.hovered {
                        colors.hover
                    } else {
                        colors.surface2
                    };
                    let border = if is_selected {
                        colors.accent
                    } else {
                        colors.line
                    };

                    {
                        let mut p = ui.painter();
                        p.fill_round_rect(cell_rect, metrics.radius_control, bg);
                        p.stroke_round_rect(
                            cell_rect,
                            metrics.radius_control,
                            metrics.line,
                            border,
                        );
                        let icon_size = 36.0;
                        let icon_rect = RectF::new(
                            cell_rect.x + (cell_rect.w - icon_size) * 0.5,
                            cell_rect.y + 10.0,
                            icon_size,
                            icon_size,
                        );
                        if item.kind == LauncherKind::Application {
                            p.app_icon(&item.icon, icon_rect);
                        } else {
                            p.icon(&item.icon, icon_rect, colors.accent);
                        }
                        let mut label_style = fonts.body;
                        label_style.color = colors.text.premultiplied();
                        p.text_layout(
                            Point::new(cell_rect.x + 6.0, cell_rect.y + 54.0),
                            &item.title,
                            label_style,
                            &crate::config::layout_opts(
                                Some((cell_rect.w - 12.0).max(20.0)),
                                Ellipsis::End,
                                Align::Center,
                                Wrap::None,
                            ),
                        );
                    }

                    if resp.hovered {
                        self.selected = idx;
                    }
                    if resp.clicked {
                        self.selected = idx;
                        action = Some(LauncherAction::Launch {
                            title: item.title.clone(),
                            exec: item.exec.clone(),
                            args: item.args.clone(),
                        });
                    }
                }
            } else {
                // Ranked list view when filtering with a search query
                let row_h = 44.0;
                let gap = metrics.space_1;
                let max_rows = crate::config::floor_f32((results_rect.h + gap) / (row_h + gap))
                    .max(1.0) as usize;
                let start = if self.selected >= max_rows {
                    self.selected - max_rows + 1
                } else {
                    0
                };
                for (slot, (idx, item)) in self
                    .results
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(max_rows)
                    .enumerate()
                {
                    let ry = results_rect.y + slot as f32 * (row_h + gap);
                    let row_rect = RectF::new(results_rect.x, ry, results_rect.w, row_h);
                    let cid = ui.make_id(("launcher_list_item", &item.id));
                    let resp = ui.interact(cid, row_rect, true);
                    ui.record_widget(cid, "button", item.title.clone(), row_rect);

                    let is_selected = idx == self.selected;
                    let bg = if is_selected {
                        colors.accent_soft
                    } else if resp.hovered {
                        colors.hover
                    } else {
                        colors.surface
                    };

                    {
                        let mut p = ui.painter();
                        p.fill_round_rect(row_rect, metrics.radius_control, bg);
                        if is_selected {
                            p.stroke_round_rect(
                                row_rect,
                                metrics.radius_control,
                                metrics.line,
                                colors.accent,
                            );
                        }
                        let icon_rect = RectF::new(row_rect.x + 10.0, row_rect.y + 8.0, 28.0, 28.0);
                        if item.kind == LauncherKind::Application {
                            p.app_icon(&item.icon, icon_rect);
                        } else {
                            p.icon(&item.icon, icon_rect, colors.accent);
                        }
                        let text_x = row_rect.x + 48.0;
                        let text_w = (row_rect.w - 60.0).max(40.0);
                        p.text_layout(
                            Point::new(text_x, row_rect.y + 6.0),
                            &item.title,
                            fonts.strong,
                            &crate::config::layout_opts(
                                Some(text_w),
                                Ellipsis::End,
                                Align::Left,
                                Wrap::None,
                            ),
                        );
                        let mut sub = fonts.caption;
                        sub.color = colors.text2.premultiplied();
                        p.text_layout(
                            Point::new(text_x, row_rect.y + 24.0),
                            &item.subtitle,
                            sub,
                            &crate::config::layout_opts(
                                Some(text_w),
                                Ellipsis::End,
                                Align::Left,
                                Wrap::None,
                            ),
                        );
                    }

                    if resp.hovered {
                        self.selected = idx;
                    }
                    if resp.clicked {
                        self.selected = idx;
                        action = Some(LauncherAction::Launch {
                            title: item.title.clone(),
                            exec: item.exec.clone(),
                            args: item.args.clone(),
                        });
                    }
                }
            }

            // Footer with count + Lock & Power actions
            ui.separator();
            ui.row(|ui| {
                let count_text = format!("{} items", self.results.len());
                ui.label_styled(&count_text, LabelStyle::Caption);
                ui.space(metrics.space_4);
                if ui.button_styled("Lock", ButtonStyle::Flat).clicked {
                    action = Some(LauncherAction::Power(PowerAction::Lock));
                }
                if ui.button_styled("Power", ButtonStyle::Flat).clicked {
                    action = Some(LauncherAction::Power(PowerAction::PowerOff));
                }
            });
        });

        if action.is_none() && enter_pressed {
            action = self.activate_selected();
        } else if matches!(
            action,
            Some(LauncherAction::Launch { .. } | LauncherAction::Power(_))
        ) {
            self.close();
        }

        action
    }
}

/// Performs fuzzy search across installed applications, settings pages and recent files.
pub fn search_items(
    query: &str,
    registry: &AppRegistry,
    handlers: &HandlerTable,
) -> Vec<LauncherItem> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return registry
            .apps()
            .iter()
            .map(|app| LauncherItem {
                id: format!("app:{}", app.id),
                title: app.name.clone(),
                subtitle: app.category.clone(),
                exec: app.exec.clone(),
                args: None,
                icon: app.icon.clone(),
                kind: LauncherKind::Application,
                score: 0,
            })
            .collect();
    }

    let mut items = Vec::new();
    let lower_query = trimmed.to_ascii_lowercase();

    for app in registry.apps() {
        let mut best: Option<i32> = None;

        if let Some(m) = fuzzy_match(trimmed, &app.name) {
            let mut s = m.score.saturating_add(120);
            if app.name.to_ascii_lowercase().starts_with(&lower_query) {
                s = s.saturating_add(80);
            }
            best = Some(best.map_or(s, |b| b.max(s)));
        }
        if let Some(m) = fuzzy_match(trimmed, &app.id) {
            let s = m.score.saturating_add(90);
            best = Some(best.map_or(s, |b| b.max(s)));
        }
        for kw in &app.keywords {
            if let Some(m) = fuzzy_match(trimmed, kw) {
                let s = m.score.saturating_add(40);
                best = Some(best.map_or(s, |b| b.max(s)));
            }
        }
        if let Some(m) = fuzzy_match(trimmed, &app.category) {
            let s = m.score.saturating_add(10);
            best = Some(best.map_or(s, |b| b.max(s)));
        }

        if let Some(score) = best {
            items.push(LauncherItem {
                id: format!("app:{}", app.id),
                title: app.name.clone(),
                subtitle: app.category.clone(),
                exec: app.exec.clone(),
                args: None,
                icon: app.icon.clone(),
                kind: LauncherKind::Application,
                score,
            });
        }
    }

    for page in registry.settings_pages() {
        let mut best: Option<i32> = None;
        if let Some(m) = fuzzy_match(trimmed, &page.title) {
            best = Some(m.score.saturating_add(60));
        }
        for kw in &page.keywords {
            if let Some(m) = fuzzy_match(trimmed, kw) {
                let s = m.score.saturating_add(30);
                best = Some(best.map_or(s, |b| b.max(s)));
            }
        }
        if let Some(score) = best {
            items.push(LauncherItem {
                id: format!("settings:{}", page.id),
                title: page.title.clone(),
                subtitle: String::from("Settings"),
                exec: page.exec.clone(),
                args: None,
                icon: String::from("settings"),
                kind: LauncherKind::Settings,
                score,
            });
        }
    }

    for recent in registry.recent_files() {
        if let Some(m) = fuzzy_match(trimmed, &recent.name) {
            let (prog, args) = handlers.resolve(&recent.path);
            items.push(LauncherItem {
                id: format!("file:{}", recent.path),
                title: recent.name.clone(),
                subtitle: recent.path.clone(),
                exec: prog,
                args: Some(args),
                icon: fe_theme::icon_for_file(&recent.name, false).to_string(),
                kind: LauncherKind::RecentFile,
                score: m.score.saturating_add(20),
            });
        }
    }

    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    items
}

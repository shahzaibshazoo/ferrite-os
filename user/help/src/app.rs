//! Graphical UI for Ferrite OS Welcome Tour and Help Browser (`help`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{
    KEY_ENTER, KEY_ESC, KEY_F, KEY_F1, KEY_KPENTER, KEY_LEFT, KEY_RIGHT, KEY_SLASH,
};
use fe_font::{
    Align, Ellipsis, Family, LayoutOptions, TextStyle, Weight, Wrap, layout_text, measure,
};
use fe_gfx::{Color, Point, RectF};
use fe_ui::{App, Length, Size, StackLayout, TextFieldOptions, ToastKind, Ui};

use crate::config::{HelpConfig, HelpMode};
use crate::corpus::{HelpCategory, HelpCorpus, SearchHit};
use crate::markdown::{Block, Inline, extract_links, inlines_to_plain, parse_inlines};
use crate::tour::{TOUR_PAGE_COUNT, TOUR_PAGES, draw_tour_illustration};
use crate::worker::{HelpWorker, WorkerEvent};

fn inset_xy(rect: RectF, dx: f32, dy: f32) -> RectF {
    RectF::new(
        rect.x + dx,
        rect.y + dy,
        (rect.w - 2.0 * dx).max(0.0),
        (rect.h - 2.0 * dy).max(0.0),
    )
}

fn single_line_opts(max_width: f32, align: Align) -> LayoutOptions {
    LayoutOptions {
        max_width: Some(max_width.max(8.0)),
        wrap: Wrap::None,
        align,
        ellipsis: Ellipsis::End,
        max_lines: Some(1),
        ..LayoutOptions::default()
    }
}

fn wrapped_opts(max_width: f32) -> LayoutOptions {
    LayoutOptions {
        max_width: Some(max_width.max(24.0)),
        wrap: Wrap::Word,
        align: Align::Left,
        ellipsis: Ellipsis::None,
        max_lines: None,
        ..LayoutOptions::default()
    }
}

/// Main `fe-ui` application state for Ferrite OS Help & Welcome Tour.
pub struct HelpApp {
    config: HelpConfig,
    persist_config: bool,
    config_dirty: bool,
    last_window_size: (u32, u32),

    mode: HelpMode,
    tour_page: usize,

    corpus: HelpCorpus,
    current_slug: String,
    history: Vec<String>,
    history_pos: usize,

    search_query: String,
    last_searched_query: String,
    search_seq: u64,
    search_hits: Vec<SearchHit>,
    focus_search_next: bool,

    worker: Option<HelpWorker>,
    disk_load_pending: bool,
    search_pending: bool,
    pending_initial_topic: Option<String>,
    error_banner: Option<String>,
    toast_msg: Option<(String, ToastKind, f32)>,
}

impl HelpApp {
    /// Creates a Help application with optional background disk directory loading.
    pub fn new(
        mut config: HelpConfig,
        initial_mode: HelpMode,
        initial_topic: Option<&str>,
        docs_dir: Option<(&str, bool)>,
        persist_config: bool,
        use_worker: bool,
    ) -> HelpApp {
        config.clamp_in_place();
        let mut corpus = HelpCorpus::builtin();
        let mut error_banner = None;

        // If running synchronously (tests) and a disk dir was specified, load it before resolving topic.
        if !use_worker
            && let Some((dir, warn_missing)) = docs_dir
            && let Err(msg) = corpus.merge_from_dir(dir)
            && warn_missing
        {
            error_banner = Some(msg);
        }

        let clean_topic = initial_topic.map(str::trim).filter(|t| !t.is_empty());
        let initial_match = clean_topic.and_then(|t| corpus.resolve_topic(t));

        let resolved_slug = initial_match
            .clone()
            .or_else(|| {
                if corpus.by_slug(&config.last_page).is_some() {
                    Some(config.last_page.clone())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| String::from("getting-started"));

        let disk_load_pending = use_worker && docs_dir.is_some();
        let pending_initial_topic = if disk_load_pending && initial_match.is_none() {
            clean_topic.map(String::from)
        } else {
            None
        };

        if let Some(topic) = clean_topic
            && initial_match.is_none()
            && pending_initial_topic.is_none()
            && error_banner.is_none()
        {
            error_banner = Some(format!(
                "No help page matched '{topic}'. Showing Getting Started instead."
            ));
        }

        let worker = if use_worker {
            let w = HelpWorker::spawn(corpus.clone());
            if let Some((dir, warn_missing)) = docs_dir {
                w.load_dir(String::from(dir), warn_missing);
            }
            Some(w)
        } else {
            None
        };

        HelpApp {
            last_window_size: (config.window_width, config.window_height),
            config,
            persist_config,
            config_dirty: false,
            mode: initial_mode,
            tour_page: 0,
            corpus,
            current_slug: resolved_slug.clone(),
            history: alloc::vec![resolved_slug],
            history_pos: 0,
            search_query: String::new(),
            last_searched_query: String::new(),
            search_seq: 0,
            search_hits: Vec::new(),
            focus_search_next: false,
            worker,
            disk_load_pending,
            search_pending: false,
            pending_initial_topic,
            error_banner,
            toast_msg: None,
        }
    }

    pub fn mode(&self) -> HelpMode {
        self.mode
    }

    pub fn tour_page(&self) -> usize {
        self.tour_page
    }

    pub fn current_slug(&self) -> &str {
        &self.current_slug
    }

    pub fn search_hits(&self) -> &[SearchHit] {
        &self.search_hits
    }

    pub fn error_banner(&self) -> Option<&str> {
        self.error_banner.as_deref()
    }

    pub fn config(&self) -> &HelpConfig {
        &self.config
    }

    pub fn corpus(&self) -> &HelpCorpus {
        &self.corpus
    }

    pub fn set_mode(&mut self, mode: HelpMode) {
        self.mode = mode;
    }

    pub fn set_tour_page(&mut self, page: usize) {
        self.tour_page = page.min(TOUR_PAGE_COUNT - 1);
    }

    pub fn set_search_query(&mut self, query: impl Into<String>) {
        self.search_query = query.into();
        self.refresh_search_sync();
    }

    /// Opens a help page by slug, pushing onto Back/Forward history.
    pub fn open_page(&mut self, slug: &str) {
        let trimmed = slug.trim();
        let norm = trimmed.strip_suffix(".md").unwrap_or(trimmed);
        if self.corpus.by_slug(norm).is_none() {
            self.error_banner = Some(format!(
                "Help page '{norm}' was not found. Choose a topic from the sidebar."
            ));
            return;
        }
        self.error_banner = None;
        if self.current_slug != norm {
            if self.history_pos + 1 < self.history.len() {
                self.history.truncate(self.history_pos + 1);
            }
            self.history.push(String::from(norm));
            self.history_pos = self.history.len() - 1;
            self.current_slug = String::from(norm);
            self.config.last_page = String::from(norm);
            self.config_dirty = true;
        }
        self.mode = HelpMode::Browser;
    }

    pub fn go_back(&mut self) -> bool {
        if self.history_pos > 0 {
            self.history_pos -= 1;
            let slug = self.history[self.history_pos].clone();
            self.current_slug = slug.clone();
            self.config.last_page = slug;
            self.config_dirty = true;
            true
        } else {
            false
        }
    }

    pub fn go_forward(&mut self) -> bool {
        if self.history_pos + 1 < self.history.len() {
            self.history_pos += 1;
            let slug = self.history[self.history_pos].clone();
            self.current_slug = slug.clone();
            self.config.last_page = slug;
            self.config_dirty = true;
            true
        } else {
            false
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>, kind: ToastKind) {
        self.toast_msg = Some((msg.into(), kind, 2.2));
    }

    fn refresh_search_sync(&mut self) {
        let trimmed = self.search_query.trim().to_string();
        self.last_searched_query = trimmed.clone();
        if trimmed.is_empty() {
            self.search_hits.clear();
        } else {
            self.search_hits = self.corpus.search(&trimmed);
        }
    }

    fn poll_worker(&mut self, ui: &mut Ui<'_>) {
        let events = match self.worker {
            Some(ref worker) => worker.poll_events(),
            None => return,
        };
        for ev in events {
            match ev {
                WorkerEvent::DiskLoaded {
                    corpus,
                    loaded_count,
                    warning,
                } => {
                    self.disk_load_pending = false;
                    self.corpus = corpus;
                    if let Some(msg) = warning {
                        self.error_banner = Some(msg);
                    }
                    if let Some(topic) = self.pending_initial_topic.take() {
                        if let Some(slug) = self.corpus.resolve_topic(&topic) {
                            self.open_page(&slug);
                        } else if self.error_banner.is_none() {
                            self.error_banner = Some(format!(
                                "No help page matched '{topic}'. Showing Getting Started instead."
                            ));
                        }
                    }
                    if loaded_count > 0 && !self.search_query.trim().is_empty() {
                        self.search_seq = self.search_seq.saturating_add(1);
                        self.search_pending = true;
                        if let Some(ref worker) = self.worker {
                            worker.request_search(self.search_seq, self.search_query.clone());
                        }
                    }
                    ui.request_repaint();
                }
                WorkerEvent::SearchReady { seq, query, hits } => {
                    if seq == self.search_seq && query.trim() == self.search_query.trim() {
                        self.search_pending = false;
                        self.search_hits = hits;
                        ui.request_repaint();
                    }
                }
            }
        }
    }

    fn sync_search_query(&mut self) {
        let trimmed = self.search_query.trim().to_string();
        if trimmed == self.last_searched_query {
            return;
        }
        self.last_searched_query = trimmed.clone();
        if trimmed.is_empty() {
            self.search_pending = false;
            self.search_hits.clear();
            return;
        }
        if let Some(ref worker) = self.worker {
            self.search_seq = self.search_seq.saturating_add(1);
            self.search_pending = true;
            worker.request_search(self.search_seq, trimmed);
        } else {
            self.search_pending = false;
            self.search_hits = self.corpus.search(&trimmed);
        }
    }

    fn save_config_if_dirty(&mut self) {
        if self.persist_config && self.config_dirty {
            self.config.save_default();
            self.config_dirty = false;
        }
    }

    fn inline_style_for(
        ui: &Ui<'_>,
        inline: &Inline,
        base_color: Color,
    ) -> (TextStyle, bool, bool) {
        let colors = *ui.colors();
        match inline {
            Inline::Text(_) => (
                ui.fonts().body.color(base_color.premultiplied()),
                false,
                false,
            ),
            Inline::Bold(_) => (
                ui.fonts().strong.color(base_color.premultiplied()),
                false,
                false,
            ),
            Inline::Italic(_) => (
                ui.fonts().emphasis.color(base_color.premultiplied()),
                false,
                false,
            ),
            Inline::Code(_) => (
                TextStyle {
                    family: Family::Mono,
                    size: (ui.fonts().body.size - 0.5).max(11.0),
                    color: colors.accent_text.premultiplied(),
                    ..ui.fonts().mono
                },
                true,
                false,
            ),
            Inline::Link { .. } => (
                ui.fonts().strong.color(colors.accent_text.premultiplied()),
                false,
                true,
            ),
        }
    }

    fn layout_styled_inlines(
        ui: &mut Ui<'_>,
        origin: Point,
        max_w: f32,
        inlines: &[Inline],
        base_color: Color,
        paint: bool,
    ) -> f32 {
        let colors = *ui.colors();
        let line_h = (ui.fonts().body.size * 1.48).max(19.0);
        let mut cx = 0.0_f32;
        let mut cy = 0.0_f32;
        let mut any_drawn = false;

        for span in inlines {
            let (style, is_code, is_link) = Self::inline_style_for(ui, span, base_color);
            let raw = match span {
                Inline::Text(t) | Inline::Bold(t) | Inline::Italic(t) | Inline::Code(t) => {
                    t.as_str()
                }
                Inline::Link { label, .. } => label.as_str(),
            };
            if is_code {
                let tw = measure(ui.font_set(), raw, style);
                let pill_w = tw + 10.0;
                if cx > 0.0 && cx + pill_w > max_w {
                    cx = 0.0;
                    cy += line_h;
                }
                if paint {
                    let pill = RectF::new(
                        origin.x + cx,
                        origin.y + cy + 1.0,
                        pill_w.min(max_w),
                        line_h - 3.0,
                    );
                    let mut p = ui.painter();
                    p.fill_round_rect(pill, 4.0, colors.surface2);
                    p.stroke_round_rect(pill, 4.0, 1.0, colors.line);
                    p.text(
                        Point::new(origin.x + cx + 5.0, origin.y + cy + 1.0),
                        raw,
                        style,
                    );
                }
                cx += pill_w + 2.0;
                any_drawn = true;
                continue;
            }

            // Compute explicit space width because measure() strips trailing whitespace
            let space_w = (measure(ui.font_set(), "M M", style)
                - measure(ui.font_set(), "MM", style))
            .max(style.size * 0.28);

            // Split into word/whitespace tokens preserving single-space separation
            let mut pos = 0usize;
            let bytes = raw.as_bytes();
            while pos < bytes.len() {
                let is_ws = bytes[pos].is_ascii_whitespace();
                let start = pos;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() == is_ws {
                    pos += 1;
                }
                let tok = &raw[start..pos];
                if is_ws {
                    if cx > 0.0 {
                        cx += space_w;
                    }
                    continue;
                }
                let tw = measure(ui.font_set(), tok, style);
                if cx > 0.0 && cx + tw > max_w {
                    cx = 0.0;
                    cy += line_h;
                }
                if paint {
                    let mut p = ui.painter();
                    p.text(Point::new(origin.x + cx, origin.y + cy), tok, style);
                    if is_link {
                        p.line(
                            Point::new(origin.x + cx, origin.y + cy + line_h - 3.0),
                            Point::new(origin.x + cx + tw, origin.y + cy + line_h - 3.0),
                            1.0,
                            colors.accent_text,
                        );
                    }
                }
                cx += tw;
                any_drawn = true;
            }
        }

        if any_drawn { cy + line_h } else { line_h }
    }

    fn draw_aligned_text(
        ui: &mut Ui<'_>,
        rect: RectF,
        text: &str,
        base_style: TextStyle,
        color: Color,
        align: Align,
    ) {
        let style = base_style.color(color.premultiplied());
        let opts = single_line_opts(rect.w, align);
        let y = rect.y + ((rect.h - base_style.size * 1.2) * 0.5).max(0.0);
        ui.painter()
            .text_layout(Point::new(rect.x, y), text, style, &opts);
    }

    fn draw_pill_button(
        ui: &mut Ui<'_>,
        id_src: impl core::hash::Hash,
        rect: RectF,
        label: &str,
        primary: bool,
        disabled: bool,
    ) -> bool {
        let colors = *ui.colors();
        let id = ui.make_id(id_src);
        let resp = ui.interact(id, rect, !disabled);
        ui.record_widget(id, "button", label, rect);
        let (bg, fg, border) = if disabled {
            (colors.surface2, colors.text3, colors.line)
        } else if primary {
            let bg = if resp.pressed {
                colors.accent_pressed
            } else if resp.hovered {
                colors.accent_hover
            } else {
                colors.accent
            };
            (bg, colors.on_accent, colors.accent)
        } else {
            let bg = if resp.pressed {
                colors.surface3
            } else if resp.hovered {
                colors.surface2
            } else {
                colors.surface
            };
            (bg, colors.text, colors.line_strong)
        };
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, 6.0, bg);
            p.stroke_round_rect(rect, 6.0, 1.0, border);
        }
        Self::draw_aligned_text(
            ui,
            inset_xy(rect, 8.0, 0.0),
            label,
            ui.fonts().strong,
            fg,
            Align::Center,
        );
        !disabled && resp.clicked
    }

    fn draw_toolbar(&mut self, ui: &mut Ui<'_>) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let bar = ui.allocate_sized(Length::Fill(1.0), Length::Fixed(48.0), Size::new(0.0, 48.0));
        {
            let mut p = ui.painter();
            p.fill_rect(bar, colors.surface2);
            p.line(
                Point::new(bar.x, bar.bottom() - 1.0),
                Point::new(bar.right(), bar.bottom() - 1.0),
                1.0,
                colors.line,
            );
        }

        let inner = inset_xy(bar, metrics.space_3, 7.0);
        let mut search_focused = false;

        // Segmented mode switcher on left: Welcome Tour | Help Browser
        let seg_w = 248.0_f32;
        let seg = RectF::new(inner.x, inner.y, seg_w, inner.h);
        {
            let mut p = ui.painter();
            p.fill_round_rect(seg, 7.0, colors.surface);
            p.stroke_round_rect(seg, 7.0, 1.0, colors.line);
        }
        let half = (seg_w - 4.0) * 0.5;
        for (idx, (mode, label)) in [
            (HelpMode::Tour, "Welcome Tour"),
            (HelpMode::Browser, "Help Browser"),
        ]
        .iter()
        .enumerate()
        {
            let r = RectF::new(
                seg.x + 2.0 + idx as f32 * half,
                seg.y + 2.0,
                half,
                seg.h - 4.0,
            );
            let id = ui.make_id(("mode_tab", idx as u32));
            let resp = ui.interact(id, r, true);
            ui.record_widget(id, "tab", *label, r);
            let active = self.mode == *mode;
            if active || resp.hovered {
                ui.painter().fill_round_rect(
                    r,
                    5.0,
                    if active {
                        colors.accent
                    } else {
                        colors.surface2
                    },
                );
            }
            Self::draw_aligned_text(
                ui,
                r,
                label,
                ui.fonts().strong,
                if active {
                    colors.on_accent
                } else {
                    colors.text
                },
                Align::Center,
            );
            if resp.clicked {
                self.mode = *mode;
            }
        }

        if self.mode == HelpMode::Browser {
            let mut x = seg.right() + 12.0;
            // Sidebar toggle button
            let sb_r = RectF::new(x, inner.y + 1.0, 74.0, inner.h - 2.0);
            if Self::draw_pill_button(
                ui,
                ("toggle_sidebar", 0u32),
                sb_r,
                if self.config.sidebar_visible {
                    "Topics"
                } else {
                    "Show All"
                },
                false,
                false,
            ) {
                self.config.sidebar_visible = !self.config.sidebar_visible;
                self.config_dirty = true;
            }
            x += 80.0;

            // Back / Forward buttons
            let can_back = self.history_pos > 0;
            let can_fwd = self.history_pos + 1 < self.history.len();
            if Self::draw_pill_button(
                ui,
                ("nav_back", 0u32),
                RectF::new(x, inner.y + 1.0, 34.0, inner.h - 2.0),
                "<",
                false,
                !can_back,
            ) {
                self.go_back();
            }
            x += 38.0;
            if Self::draw_pill_button(
                ui,
                ("nav_fwd", 0u32),
                RectF::new(x, inner.y + 1.0, 34.0, inner.h - 2.0),
                ">",
                false,
                !can_fwd,
            ) {
                self.go_forward();
            }

            // Right-aligned search box (min >= 120px, max 276px so text_field_with fits cleanly)
            let clear_w = if self.search_query.is_empty() {
                0.0
            } else {
                62.0
            };
            let search_w = (inner.right() - (x + 48.0) - clear_w).clamp(150.0, 276.0);
            let search_x = inner.right() - search_w - clear_w;
            if search_x > x + 40.0 {
                let srect = RectF::new(search_x, inner.y, search_w, inner.h);
                ui.with_rect(srect, StackLayout::row(0.0), |ui| {
                    let resp = ui.text_field_with(
                        "Search Help",
                        &mut self.search_query,
                        &TextFieldOptions::default().placeholder("Search help (/)..."),
                    );
                    if self.focus_search_next {
                        ui.request_focus(resp.id);
                        self.focus_search_next = false;
                    }
                    search_focused = ui.is_focused(resp.id);
                });
                if !self.search_query.is_empty() {
                    let cr = RectF::new(inner.right() - 56.0, inner.y + 1.0, 56.0, inner.h - 2.0);
                    if Self::draw_pill_button(ui, ("clear_search", 0u32), cr, "Clear", false, false)
                    {
                        self.search_query.clear();
                        self.last_searched_query.clear();
                        self.search_hits.clear();
                    }
                }
            }
        } else {
            // In Welcome Tour mode: compact progress pill on the right
            let label = format!("Page {} of {}", self.tour_page + 1, TOUR_PAGE_COUNT);
            let pr = RectF::new(inner.right() - 120.0, inner.y + 4.0, 120.0, inner.h - 8.0);
            {
                ui.painter().fill_round_rect(pr, 12.0, colors.accent_soft);
            }
            Self::draw_aligned_text(
                ui,
                pr,
                &label,
                ui.fonts().caption,
                colors.accent_text,
                Align::Center,
            );
        }

        search_focused
    }

    fn draw_tour_view(&mut self, ui: &mut Ui<'_>, body: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let meta = TOUR_PAGES[self.tour_page.min(TOUR_PAGE_COUNT - 1)];

        let card_w = (body.w - 32.0).clamp(620.0, 880.0).min(body.w - 16.0);
        let card_h = (body.h - 24.0).max(360.0);
        let card_x = body.x + ((body.w - card_w) * 0.5).max(8.0);
        let card_y = body.y + ((body.h - card_h) * 0.5).max(8.0);
        let card = RectF::new(card_x, card_y, card_w, card_h);

        {
            let mut p = ui.painter();
            p.fill_round_rect(card, metrics.radius_window, colors.surface);
            p.stroke_round_rect(card, metrics.radius_window, 1.0, colors.line);
        }

        let compact = card.h < 500.0;
        let inner = inset_xy(
            card,
            if compact { 18.0 } else { 22.0 },
            if compact { 12.0 } else { 16.0 },
        );
        let footer_h = 40.0_f32;
        let bullet_step = if compact { 19.0_f32 } else { 21.0_f32 };
        let bullets_h = bullet_step * 3.0 + 30.0;
        let header_h = if compact { 78.0_f32 } else { 86.0_f32 };
        let gap_top = if compact { 6.0_f32 } else { 10.0_f32 };
        let gap_bot = if compact { 6.0_f32 } else { 8.0_f32 };
        let max_illust =
            (inner.h - header_h - bullets_h - footer_h - gap_top - gap_bot - 10.0).max(116.0);
        let illust_h = max_illust.min(310.0);

        // 1. Header: badge + title + lead
        let badge_r = RectF::new(inner.x, inner.y, 210.0, 22.0);
        {
            ui.painter()
                .fill_round_rect(badge_r, 11.0, colors.accent_soft);
        }
        Self::draw_aligned_text(
            ui,
            badge_r,
            meta.badge,
            ui.fonts().caption,
            colors.accent_text,
            Align::Center,
        );

        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, inner.y + 24.0, inner.w, 32.0),
            meta.title,
            ui.fonts().page_title,
            colors.text,
            Align::Left,
        );

        let lead_style = ui.fonts().body.color(colors.text2.premultiplied());
        ui.painter().text_layout(
            Point::new(inner.x, inner.y + 58.0),
            meta.lead,
            lead_style,
            &wrapped_opts(inner.w),
        );

        // 2. Miniature desktop illustration
        let illust_y = inner.y + header_h + gap_top;
        let illust_rect = RectF::new(inner.x, illust_y, inner.w, illust_h);
        draw_tour_illustration(ui, meta.index, illust_rect);

        // 3. Key takeaways + deep-link pill
        let mut by = illust_rect.bottom() + gap_bot;
        for &b in meta.bullets {
            let dot_y = by + 8.0;
            ui.painter()
                .fill_circle(Point::new(inner.x + 6.0, dot_y), 3.0, colors.accent);
            let bstyle = ui.fonts().body.color(colors.text.premultiplied());
            ui.painter().text_layout(
                Point::new(inner.x + 18.0, by),
                b,
                bstyle,
                &single_line_opts(inner.w - 20.0, Align::Left),
            );
            by += bullet_step;
        }
        let rel_r = RectF::new(inner.x, by + 2.0, 198.0, 24.0);
        if Self::draw_pill_button(
            ui,
            ("tour_related", meta.index as u32),
            rel_r,
            meta.related_label,
            false,
            false,
        ) {
            self.open_page(meta.related_slug);
        }

        // 4. Footer: Back | 5 clickable dots | Skip to Help | Next / Finish
        let fy = inner.bottom() - footer_h + 4.0;
        {
            ui.painter().line(
                Point::new(inner.x, fy - 6.0),
                Point::new(inner.right(), fy - 6.0),
                1.0,
                colors.line,
            );
        }

        let back_r = RectF::new(inner.x, fy, 86.0, 32.0);
        if Self::draw_pill_button(
            ui,
            ("tour_back", 0u32),
            back_r,
            "Back",
            false,
            self.tour_page == 0,
        ) {
            self.tour_page = self.tour_page.saturating_sub(1);
        }

        // Clickable 5-dot progress indicator centered in footer
        let dots_w = (TOUR_PAGE_COUNT as f32) * 24.0;
        let dx0 = inner.x + (inner.w - dots_w) * 0.5;
        for i in 0..TOUR_PAGE_COUNT {
            let dr = RectF::new(dx0 + i as f32 * 24.0, fy + 6.0, 20.0, 20.0);
            let id = ui.make_id(("tour_dot", i as u32));
            let resp = ui.interact(id, dr, true);
            ui.record_widget(id, "button", format!("Tour Page {}", i + 1), dr);
            let active = i == self.tour_page;
            ui.painter().fill_circle(
                Point::new(dr.x + 10.0, dr.y + 10.0),
                if active { 5.5 } else { 4.0 },
                if active {
                    colors.accent
                } else if resp.hovered {
                    colors.text2
                } else {
                    colors.line_strong
                },
            );
            if resp.clicked {
                self.tour_page = i;
            }
        }

        let is_last = self.tour_page + 1 >= TOUR_PAGE_COUNT;
        let next_w = if is_last { 148.0 } else { 96.0 };
        let next_r = RectF::new(inner.right() - next_w, fy, next_w, 32.0);
        if Self::draw_pill_button(
            ui,
            ("tour_next", 0u32),
            next_r,
            if is_last { "Finish & Browse" } else { "Next" },
            true,
            false,
        ) {
            if is_last {
                self.config.tour_completed = true;
                self.config_dirty = true;
                self.mode = HelpMode::Browser;
                self.show_toast("Welcome tour completed", ToastKind::Ok);
            } else {
                self.tour_page += 1;
            }
        }

        if !is_last {
            let skip_r = RectF::new(next_r.x - 108.0, fy, 100.0, 32.0);
            if Self::draw_pill_button(
                ui,
                ("tour_skip", 0u32),
                skip_r,
                "Skip to Help",
                false,
                false,
            ) {
                self.config.tour_completed = true;
                self.config_dirty = true;
                self.mode = HelpMode::Browser;
            }
        }
    }

    fn draw_browser_view(&mut self, ui: &mut Ui<'_>, body: RectF) {
        let colors = *ui.colors();
        let show_sidebar = self.config.sidebar_visible && body.w >= 640.0;
        let sb_w = if show_sidebar {
            if body.w >= 1100.0 { 268.0 } else { 228.0 }
        } else {
            0.0
        };

        let mut pending_nav: Option<String> = None;
        let mut pending_copy: Option<String> = None;

        if show_sidebar {
            let sb_rect = RectF::new(body.x, body.y, sb_w, body.h);
            {
                let mut p = ui.painter();
                p.fill_rect(sb_rect, colors.surface2);
                p.line(
                    Point::new(sb_rect.right() - 1.0, sb_rect.y),
                    Point::new(sb_rect.right() - 1.0, sb_rect.bottom()),
                    1.0,
                    colors.line,
                );
            }
            let sb_inner = inset_xy(sb_rect, 10.0, 10.0);
            ui.with_rect(sb_inner, StackLayout::column(6.0), |ui| {
                let searching = !self.search_query.trim().is_empty();
                let hdr_text = if searching {
                    format!("Search Results ({})", self.search_hits.len())
                } else {
                    format!("Help Topics ({})", self.corpus.pages().len())
                };
                let hdr =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(20.0), Size::new(0.0, 20.0));
                Self::draw_aligned_text(
                    ui,
                    hdr,
                    &hdr_text,
                    ui.fonts().caption,
                    colors.text3,
                    Align::Left,
                );

                let scroll_sz = ui.available_size();
                let sid = ui.make_id("help_sidebar_scroll");
                let sb_opts = fe_ui::ScrollOptions {
                    gap: Some(3.0),
                    ..fe_ui::ScrollOptions::default()
                };
                ui.scroll_area_with(sid, scroll_sz, sb_opts, |ui| {
                    if searching {
                        if self.search_hits.is_empty() {
                            let empty = ui.allocate_sized(
                                Length::Fill(1.0),
                                Length::Fixed(112.0),
                                Size::new(0.0, 112.0),
                            );
                            {
                                let mut p = ui.painter();
                                p.fill_round_rect(empty, 8.0, colors.surface);
                                p.stroke_round_rect(empty, 8.0, 1.0, colors.line);
                            }
                            let ei = inset_xy(empty, 10.0, 12.0);
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(ei.x, ei.y, ei.w, 20.0),
                                "No matching help pages",
                                ui.fonts().strong,
                                colors.text,
                                Align::Left,
                            );
                            let tip_style = ui.fonts().caption.color(colors.text2.premultiplied());
                            ui.painter().text_layout(
                                Point::new(ei.x, ei.y + 26.0),
                                "Try shorter keywords such as ssh, vnc, sudo, mount, or shortcuts.",
                                tip_style,
                                &wrapped_opts(ei.w),
                            );
                        } else {
                            for (idx, hit) in self.search_hits.iter().enumerate() {
                                let row = ui.allocate_sized(
                                    Length::Fill(1.0),
                                    Length::Fixed(58.0),
                                    Size::new(0.0, 58.0),
                                );
                                let id = ui.make_id(("search_hit", idx as u32));
                                let resp = ui.interact(id, row, true);
                                ui.record_widget(id, "list_item", &hit.title, row);
                                let active = hit.slug == self.current_slug;
                                let bg = if active {
                                    colors.accent_soft
                                } else if resp.hovered {
                                    colors.surface
                                } else {
                                    Color::TRANSPARENT
                                };
                                if bg.a > 0 {
                                    ui.painter().fill_round_rect(row, 6.0, bg);
                                }
                                let ri = inset_xy(row, 8.0, 5.0);
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(ri.x, ri.y, ri.w, 18.0),
                                    &hit.title,
                                    ui.fonts().strong,
                                    if active {
                                        colors.accent_text
                                    } else {
                                        colors.text
                                    },
                                    Align::Left,
                                );
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(ri.x, ri.y + 19.0, ri.w, 14.0),
                                    hit.category.label(),
                                    ui.fonts().caption,
                                    colors.text3,
                                    Align::Left,
                                );
                                Self::draw_aligned_text(
                                    ui,
                                    RectF::new(ri.x, ri.y + 34.0, ri.w, 15.0),
                                    &hit.snippet,
                                    ui.fonts().caption,
                                    colors.text2,
                                    Align::Left,
                                );
                                if resp.clicked {
                                    pending_nav = Some(hit.slug.clone());
                                }
                            }
                        }
                    } else {
                        for cat in HelpCategory::ALL {
                            let cat_pages: Vec<_> = self
                                .corpus
                                .pages()
                                .iter()
                                .filter(|p| p.category == cat)
                                .collect();
                            if cat_pages.is_empty() {
                                continue;
                            }
                            let cat_r = ui.allocate_sized(
                                Length::Fill(1.0),
                                Length::Fixed(24.0),
                                Size::new(0.0, 24.0),
                            );
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(cat_r.x + 6.0, cat_r.y + 4.0, cat_r.w - 8.0, 18.0),
                                cat.label(),
                                TextStyle {
                                    weight: Weight::MEDIUM,
                                    ..ui.fonts().caption
                                },
                                colors.text3,
                                Align::Left,
                            );

                            for page in cat_pages {
                                let row = ui.allocate_sized(
                                    Length::Fill(1.0),
                                    Length::Fixed(30.0),
                                    Size::new(0.0, 30.0),
                                );
                                let id = ui.make_id(("topic_row", page.slug.as_str()));
                                let resp = ui.interact(id, row, true);
                                ui.record_widget(id, "list_item", page.title(), row);
                                let active = page.slug == self.current_slug;
                                if active || resp.hovered {
                                    ui.painter().fill_round_rect(
                                        row,
                                        6.0,
                                        if active {
                                            colors.accent_soft
                                        } else {
                                            colors.surface
                                        },
                                    );
                                }
                                Self::draw_aligned_text(
                                    ui,
                                    inset_xy(row, 10.0, 0.0),
                                    page.title(),
                                    if active {
                                        ui.fonts().strong
                                    } else {
                                        ui.fonts().body
                                    },
                                    if active {
                                        colors.accent_text
                                    } else {
                                        colors.text
                                    },
                                    Align::Left,
                                );
                                if resp.clicked {
                                    pending_nav = Some(page.slug.clone());
                                }
                            }
                        }
                    }
                });
            });
        }

        // Right reading pane
        let pane_rect = RectF::new(body.x + sb_w, body.y, (body.w - sb_w).max(200.0), body.h);
        {
            ui.painter().fill_rect(pane_rect, colors.surface);
        }
        let pane_inner = inset_xy(pane_rect, 22.0, 14.0);
        let mut dismiss_banner = false;

        ui.with_rect(pane_inner, StackLayout::column(10.0), |ui| {
            // Optional plain-word error/warning banner (wraps cleanly on narrow windows)
            if let Some(ref msg) = self.error_banner {
                let msg_w = (pane_inner.w - 104.0).max(80.0);
                let err_style = ui.fonts().body.color(colors.danger_text.premultiplied());
                let err_lay = layout_text(ui.font_set(), msg, err_style, &wrapped_opts(msg_w));
                let banner_h = (err_lay.height() as f32 + 20.0).max(42.0);
                let banner = ui.allocate_sized(
                    Length::Fill(1.0),
                    Length::Fixed(banner_h),
                    Size::new(0.0, banner_h),
                );
                {
                    let mut p = ui.painter();
                    p.fill_round_rect(banner, 7.0, colors.surface2);
                    p.stroke_round_rect(banner, 7.0, 1.0, colors.danger);
                }
                ui.painter().text_layout(
                    Point::new(banner.x + 12.0, banner.y + 10.0),
                    msg,
                    err_style,
                    &wrapped_opts(msg_w),
                );
                let dr = RectF::new(
                    banner.right() - 80.0,
                    banner.y + (banner.h - 30.0) * 0.5,
                    72.0,
                    30.0,
                );
                if Self::draw_pill_button(ui, ("dismiss_err", 0u32), dr, "Dismiss", false, false) {
                    dismiss_banner = true;
                }
            }

            let scroll_sz = ui.available_size();
            let content_w = (scroll_sz.w - 18.0).clamp(300.0, 780.0);
            let sid = ui.make_id(("help_doc_scroll", self.current_slug.as_str()));
            let page_opt = self.corpus.by_slug(&self.current_slug).cloned();
            let page_idx = self.corpus.index_of(&self.current_slug);
            let prev_page = page_idx
                .and_then(|i| i.checked_sub(1))
                .and_then(|i| self.corpus.pages().get(i))
                .map(|p| (p.slug.clone(), p.title().to_string()));
            let next_page = page_idx
                .and_then(|i| self.corpus.pages().get(i + 1))
                .map(|p| (p.slug.clone(), p.title().to_string()));

            ui.scroll_area(sid, scroll_sz, |ui| {
                if let Some(page) = page_opt {
                    // Category badge
                    let badge_row = ui.allocate_sized(
                        Length::Fixed(content_w),
                        Length::Fixed(22.0),
                        Size::new(content_w, 22.0),
                    );
                    let br = RectF::new(badge_row.x, badge_row.y, 168.0, 20.0);
                    ui.painter().fill_round_rect(br, 10.0, colors.accent_soft);
                    Self::draw_aligned_text(
                        ui,
                        br,
                        page.category.label(),
                        ui.fonts().caption,
                        colors.accent_text,
                        Align::Center,
                    );

                    // Render Markdown blocks
                    for (bidx, block) in page.doc.blocks.iter().enumerate() {
                        match block {
                            Block::Heading { level, text } => {
                                let (style, top_pad, bot_pad) = match *level {
                                    1 => (
                                        TextStyle {
                                            weight: Weight::BOLD,
                                            size: ui.fonts().page_title.size + 4.0,
                                            ..ui.fonts().page_title
                                        },
                                        4.0_f32,
                                        8.0_f32,
                                    ),
                                    2 => (
                                        TextStyle {
                                            weight: Weight::BOLD,
                                            size: ui.fonts().section_title.size + 2.0,
                                            ..ui.fonts().section_title
                                        },
                                        12.0_f32,
                                        4.0_f32,
                                    ),
                                    _ => (ui.fonts().strong, 8.0_f32, 2.0_f32),
                                };
                                let clean_heading = text.replace('`', "");
                                let lay = layout_text(
                                    ui.font_set(),
                                    &clean_heading,
                                    style,
                                    &wrapped_opts(content_w),
                                );
                                let h = top_pad + lay.height() as f32 + bot_pad;
                                let r = ui.allocate_sized(
                                    Length::Fixed(content_w),
                                    Length::Fixed(h),
                                    Size::new(content_w, h),
                                );
                                ui.painter().text_layout(
                                    Point::new(r.x, r.y + top_pad),
                                    &clean_heading,
                                    style.color(colors.text.premultiplied()),
                                    &wrapped_opts(content_w),
                                );
                                if *level == 1 {
                                    ui.painter().line(
                                        Point::new(r.x, r.bottom() - 1.0),
                                        Point::new(r.right(), r.bottom() - 1.0),
                                        1.0,
                                        colors.line,
                                    );
                                }
                            }
                            Block::Paragraph(inlines) => {
                                let text_h = Self::layout_styled_inlines(
                                    ui,
                                    Point::new(0.0, 0.0),
                                    content_w,
                                    inlines,
                                    colors.text,
                                    false,
                                );
                                let h = text_h + 4.0;
                                let r = ui.allocate_sized(
                                    Length::Fixed(content_w),
                                    Length::Fixed(h),
                                    Size::new(content_w, h),
                                );
                                Self::layout_styled_inlines(
                                    ui,
                                    Point::new(r.x, r.y),
                                    content_w,
                                    inlines,
                                    colors.text,
                                    true,
                                );
                                let links = extract_links(inlines);
                                if !links.is_empty() {
                                    let lrow = ui.allocate_sized(
                                        Length::Fixed(content_w),
                                        Length::Fixed(28.0),
                                        Size::new(content_w, 28.0),
                                    );
                                    let mut lx = lrow.x;
                                    for (li, (lbl, target)) in links.iter().enumerate() {
                                        let pill_lbl = format!("Open: {lbl}");
                                        let bw = (pill_lbl.len() as f32 * 7.4 + 24.0)
                                            .clamp(112.0, 260.0);
                                        if lx + bw > lrow.right() {
                                            break;
                                        }
                                        let br = RectF::new(lx, lrow.y, bw, 26.0);
                                        if Self::draw_pill_button(
                                            ui,
                                            ("doc_link", bidx as u32, li as u32),
                                            br,
                                            &pill_lbl,
                                            false,
                                            false,
                                        ) {
                                            pending_nav = Some(target.clone());
                                        }
                                        lx += bw + 8.0;
                                    }
                                }
                            }
                            Block::Blockquote(inlines) => {
                                let inner_w = (content_w - 28.0).max(120.0);
                                let text_h = Self::layout_styled_inlines(
                                    ui,
                                    Point::new(0.0, 0.0),
                                    inner_w,
                                    inlines,
                                    colors.text2,
                                    false,
                                );
                                let h = text_h + 16.0;
                                let r = ui.allocate_sized(
                                    Length::Fixed(content_w),
                                    Length::Fixed(h),
                                    Size::new(content_w, h),
                                );
                                {
                                    let mut p = ui.painter();
                                    p.fill_round_rect(r, 6.0, colors.surface2);
                                    p.fill_round_rect(
                                        RectF::new(r.x, r.y, 4.0, r.h),
                                        2.0,
                                        colors.accent,
                                    );
                                }
                                Self::layout_styled_inlines(
                                    ui,
                                    Point::new(r.x + 14.0, r.y + 8.0),
                                    inner_w,
                                    inlines,
                                    colors.text2,
                                    true,
                                );
                            }
                            Block::BulletList(items) => {
                                for (ii, item) in items.iter().enumerate() {
                                    let text_w = (content_w - 22.0).max(120.0);
                                    let text_h = Self::layout_styled_inlines(
                                        ui,
                                        Point::new(0.0, 0.0),
                                        text_w,
                                        item,
                                        colors.text,
                                        false,
                                    );
                                    let h = text_h + 3.0;
                                    let r = ui.allocate_sized(
                                        Length::Fixed(content_w),
                                        Length::Fixed(h),
                                        Size::new(content_w, h),
                                    );
                                    ui.painter().fill_circle(
                                        Point::new(r.x + 8.0, r.y + 9.0),
                                        2.5,
                                        colors.accent,
                                    );
                                    Self::layout_styled_inlines(
                                        ui,
                                        Point::new(r.x + 20.0, r.y),
                                        text_w,
                                        item,
                                        colors.text,
                                        true,
                                    );
                                    let links = extract_links(item);
                                    if !links.is_empty() {
                                        let lrow = ui.allocate_sized(
                                            Length::Fixed(content_w),
                                            Length::Fixed(26.0),
                                            Size::new(content_w, 26.0),
                                        );
                                        let mut lx = lrow.x + 20.0;
                                        for (li, (lbl, target)) in links.iter().enumerate() {
                                            let pill_lbl = format!("Open: {lbl}");
                                            let bw = (pill_lbl.len() as f32 * 7.3 + 22.0)
                                                .clamp(112.0, 250.0);
                                            if lx + bw > lrow.right() {
                                                break;
                                            }
                                            let br = RectF::new(lx, lrow.y, bw, 24.0);
                                            if Self::draw_pill_button(
                                                ui,
                                                ("bul_link", bidx as u32, ii as u32, li as u32),
                                                br,
                                                &pill_lbl,
                                                false,
                                                false,
                                            ) {
                                                pending_nav = Some(target.clone());
                                            }
                                            lx += bw + 8.0;
                                        }
                                    }
                                }
                            }
                            Block::NumberedList(items) => {
                                for (num, item) in items {
                                    let text_w = (content_w - 28.0).max(120.0);
                                    let text_h = Self::layout_styled_inlines(
                                        ui,
                                        Point::new(0.0, 0.0),
                                        text_w,
                                        item,
                                        colors.text,
                                        false,
                                    );
                                    let h = text_h + 4.0;
                                    let r = ui.allocate_sized(
                                        Length::Fixed(content_w),
                                        Length::Fixed(h),
                                        Size::new(content_w, h),
                                    );
                                    let num_lbl = format!("{num}.");
                                    let num_style =
                                        ui.fonts().strong.color(colors.accent_text.premultiplied());
                                    ui.painter().text_layout(
                                        Point::new(r.x + 2.0, r.y),
                                        &num_lbl,
                                        num_style,
                                        &single_line_opts(22.0, Align::Left),
                                    );
                                    Self::layout_styled_inlines(
                                        ui,
                                        Point::new(r.x + 26.0, r.y),
                                        text_w,
                                        item,
                                        colors.text,
                                        true,
                                    );
                                }
                            }
                            Block::CodeBlock { code, .. } => {
                                let mono = TextStyle {
                                    family: Family::Mono,
                                    size: (ui.fonts().body.size - 0.5).max(11.0),
                                    color: colors.text.premultiplied(),
                                    ..ui.fonts().mono
                                };
                                let code_w = (content_w - 86.0).max(140.0);
                                let lay =
                                    layout_text(ui.font_set(), code, mono, &wrapped_opts(code_w));
                                let h = (lay.height() as f32 + 20.0).max(40.0);
                                let r = ui.allocate_sized(
                                    Length::Fixed(content_w),
                                    Length::Fixed(h),
                                    Size::new(content_w, h),
                                );
                                {
                                    let mut p = ui.painter();
                                    p.fill_round_rect(r, 7.0, colors.surface2);
                                    p.stroke_round_rect(r, 7.0, 1.0, colors.line);
                                }
                                ui.painter().text_layout(
                                    Point::new(r.x + 12.0, r.y + 10.0),
                                    code,
                                    mono,
                                    &wrapped_opts(code_w),
                                );
                                let copy_r = RectF::new(r.right() - 62.0, r.y + 8.0, 54.0, 24.0);
                                if Self::draw_pill_button(
                                    ui,
                                    ("copy_code", bidx as u32),
                                    copy_r,
                                    "Copy",
                                    false,
                                    false,
                                ) {
                                    pending_copy = Some(code.clone());
                                }
                            }
                            Block::Table { headers, rows } => {
                                let ncols = headers.len().max(1);
                                let col_widths: Vec<f32> = if ncols == 2 {
                                    alloc::vec![content_w * 0.34, content_w * 0.66]
                                } else if ncols == 3 {
                                    alloc::vec![
                                        content_w * 0.22,
                                        content_w * 0.26,
                                        content_w * 0.52
                                    ]
                                } else {
                                    alloc::vec![content_w / ncols as f32; ncols]
                                };

                                // Table header row
                                let hdr_r = ui.allocate_sized(
                                    Length::Fixed(content_w),
                                    Length::Fixed(28.0),
                                    Size::new(content_w, 28.0),
                                );
                                {
                                    let mut p = ui.painter();
                                    p.fill_round_rect(hdr_r, 5.0, colors.surface2);
                                    p.stroke_round_rect(hdr_r, 5.0, 1.0, colors.line);
                                }
                                let mut cx = hdr_r.x;
                                for (ci, htext) in headers.iter().enumerate() {
                                    let cw = col_widths[ci];
                                    Self::draw_aligned_text(
                                        ui,
                                        RectF::new(
                                            cx + 8.0,
                                            hdr_r.y,
                                            (cw - 14.0).max(16.0),
                                            hdr_r.h,
                                        ),
                                        htext,
                                        ui.fonts().strong,
                                        colors.text,
                                        Align::Left,
                                    );
                                    cx += cw;
                                }

                                // Table body rows
                                for (ri, row) in rows.iter().enumerate() {
                                    let mut max_h = 22.0_f32;
                                    for (ci, cell) in row.iter().enumerate() {
                                        let cw = (col_widths[ci] - 16.0).max(20.0);
                                        let st = if ci == 0 {
                                            TextStyle {
                                                family: Family::Mono,
                                                size: (ui.fonts().body.size - 0.5).max(11.0),
                                                ..ui.fonts().mono
                                            }
                                        } else {
                                            ui.fonts().body
                                        };
                                        let clean = inlines_to_plain(&parse_inlines(cell));
                                        let lay = layout_text(
                                            ui.font_set(),
                                            &clean,
                                            st,
                                            &wrapped_opts(cw),
                                        );
                                        max_h = max_h.max(lay.height() as f32 + 10.0);
                                    }
                                    let rr = ui.allocate_sized(
                                        Length::Fixed(content_w),
                                        Length::Fixed(max_h),
                                        Size::new(content_w, max_h),
                                    );
                                    {
                                        let mut p = ui.painter();
                                        if ri % 2 == 1 {
                                            p.fill_rect(rr, colors.surface2);
                                        }
                                        p.line(
                                            Point::new(rr.x, rr.bottom() - 1.0),
                                            Point::new(rr.right(), rr.bottom() - 1.0),
                                            1.0,
                                            colors.line,
                                        );
                                    }
                                    let mut cx = rr.x;
                                    for (ci, cell) in row.iter().enumerate() {
                                        let cw = (col_widths[ci] - 16.0).max(20.0);
                                        let clean = inlines_to_plain(&parse_inlines(cell));
                                        let st = if ci == 0 {
                                            TextStyle {
                                                family: Family::Mono,
                                                size: (ui.fonts().body.size - 0.5).max(11.0),
                                                color: colors.accent_text.premultiplied(),
                                                ..ui.fonts().mono
                                            }
                                        } else {
                                            ui.fonts().body.color(colors.text.premultiplied())
                                        };
                                        ui.painter().text_layout(
                                            Point::new(cx + 8.0, rr.y + 5.0),
                                            &clean,
                                            st,
                                            &wrapped_opts(cw),
                                        );
                                        cx += col_widths[ci];
                                    }
                                }
                            }
                        }
                    }

                    // Footer: Previous / Next Topic navigation
                    let spacer = ui.allocate_sized(
                        Length::Fixed(content_w),
                        Length::Fixed(10.0),
                        Size::new(content_w, 10.0),
                    );
                    ui.painter().line(
                        Point::new(spacer.x, spacer.y + 5.0),
                        Point::new(spacer.right(), spacer.y + 5.0),
                        1.0,
                        colors.line,
                    );
                    let frow = ui.allocate_sized(
                        Length::Fixed(content_w),
                        Length::Fixed(34.0),
                        Size::new(content_w, 34.0),
                    );
                    if let Some((pslug, ptitle)) = prev_page {
                        let lbl = format!("< {ptitle}");
                        let bw = (content_w * 0.46).clamp(140.0, 260.0);
                        if Self::draw_pill_button(
                            ui,
                            ("footer_prev", pslug.as_str()),
                            RectF::new(frow.x, frow.y, bw, 32.0),
                            &lbl,
                            false,
                            false,
                        ) {
                            pending_nav = Some(pslug);
                        }
                    }
                    if let Some((nslug, ntitle)) = next_page {
                        let lbl = format!("{ntitle} >");
                        let bw = (content_w * 0.46).clamp(140.0, 260.0);
                        if Self::draw_pill_button(
                            ui,
                            ("footer_next", nslug.as_str()),
                            RectF::new(frow.right() - bw, frow.y, bw, 32.0),
                            &lbl,
                            false,
                            false,
                        ) {
                            pending_nav = Some(nslug);
                        }
                    }
                }
            });
        });

        if dismiss_banner {
            self.error_banner = None;
            ui.request_repaint();
        }
        if let Some(code) = pending_copy {
            ui.set_clipboard(code);
            self.show_toast("Copied command to clipboard", ToastKind::Ok);
            ui.request_repaint();
        }
        if let Some(slug) = pending_nav {
            self.open_page(&slug);
            ui.request_repaint();
        }
    }

    fn draw_status_bar(&self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let bar = ui.allocate_sized(Length::Fill(1.0), Length::Fixed(26.0), Size::new(0.0, 26.0));
        {
            let mut p = ui.painter();
            p.fill_rect(bar, colors.surface2);
            p.line(
                Point::new(bar.x, bar.y),
                Point::new(bar.right(), bar.y),
                1.0,
                colors.line,
            );
        }
        let inner = inset_xy(bar, 12.0, 0.0);
        let left_text = match self.mode {
            HelpMode::Tour => format!(
                "Welcome Tour  |  Page {} of {}",
                self.tour_page + 1,
                TOUR_PAGE_COUNT
            ),
            HelpMode::Browser => {
                let page_title = self
                    .corpus
                    .by_slug(&self.current_slug)
                    .map(|p| p.title())
                    .unwrap_or("Help");
                format!(
                    "{page_title}  |  {} help pages indexed",
                    self.corpus.pages().len()
                )
            }
        };
        let right_text = match self.mode {
            HelpMode::Tour => "Left/Right: Turn pages  |  Esc: Help Browser",
            HelpMode::Browser => "/ or Ctrl+F: Search  |  Alt+Left/Right: History  |  F1: Tour",
        };
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, inner.y, inner.w * 0.55, inner.h),
            &left_text,
            ui.fonts().caption,
            colors.text2,
            Align::Left,
        );
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x + inner.w * 0.55, inner.y, inner.w * 0.45, inner.h),
            right_text,
            ui.fonts().caption,
            colors.text3,
            Align::Right,
        );
    }
}

impl App for HelpApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        self.poll_worker(ui);

        let win_sz = ui.window_size();
        let w_u32 = (win_sz.w as u32).clamp(760, 3840);
        let h_u32 = (win_sz.h as u32).clamp(480, 2160);
        if (w_u32, h_u32) != self.last_window_size {
            self.last_window_size = (w_u32, h_u32);
            self.config.window_width = w_u32;
            self.config.window_height = h_u32;
            self.config_dirty = true;
        }

        if let Some((_, _, ref mut ttl)) = self.toast_msg {
            *ttl -= ui.input().dt.as_secs_f32();
            if *ttl <= 0.0 {
                self.toast_msg = None;
            }
        }

        let full = RectF::new(0.0, 0.0, win_sz.w, win_sz.h);
        let mut search_focused = false;

        ui.with_rect(full, StackLayout::column(0.0), |ui| {
            search_focused = self.draw_toolbar(ui);
            let body_h = (full.h - 48.0 - 26.0).max(160.0);
            let body = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(body_h),
                Size::new(0.0, body_h),
            );
            {
                let bg = ui.colors().desktop;
                ui.painter().fill_rect(body, bg);
            }
            match self.mode {
                HelpMode::Tour => self.draw_tour_view(ui, body),
                HelpMode::Browser => self.draw_browser_view(ui, body),
            }
            self.draw_status_bar(ui);
        });

        self.sync_search_query();

        // Keyboard shortcuts
        let mods = ui.input().modifiers;
        if ui.key_pressed(KEY_F1) {
            self.mode = if self.mode == HelpMode::Tour {
                HelpMode::Browser
            } else {
                HelpMode::Tour
            };
            ui.request_repaint();
        }
        if mods.ctrl && ui.key_pressed(KEY_F) {
            self.mode = HelpMode::Browser;
            self.focus_search_next = true;
            ui.request_repaint();
        }
        if self.mode == HelpMode::Browser && mods.alt {
            if ui.key_pressed(KEY_LEFT) {
                self.go_back();
                ui.request_repaint();
            } else if ui.key_pressed(KEY_RIGHT) {
                self.go_forward();
                ui.request_repaint();
            }
        }

        if self.mode == HelpMode::Browser && search_focused {
            if ui.key_pressed(KEY_ENTER) || ui.key_pressed(KEY_KPENTER) {
                if self.search_pending {
                    self.refresh_search_sync();
                    self.search_pending = false;
                }
                if let Some(first) = self.search_hits.first().cloned() {
                    self.open_page(&first.slug);
                    ui.request_repaint();
                }
            } else if ui.key_pressed(KEY_ESC) {
                self.search_query.clear();
                self.last_searched_query.clear();
                self.search_pending = false;
                self.search_hits.clear();
                ui.request_repaint();
            }
        } else if !search_focused {
            match self.mode {
                HelpMode::Tour => {
                    if ui.key_pressed(KEY_RIGHT)
                        || ui.key_pressed(KEY_ENTER)
                        || ui.key_pressed(KEY_KPENTER)
                    {
                        if self.tour_page + 1 < TOUR_PAGE_COUNT {
                            self.tour_page += 1;
                        } else {
                            self.config.tour_completed = true;
                            self.config_dirty = true;
                            self.mode = HelpMode::Browser;
                        }
                        ui.request_repaint();
                    } else if ui.key_pressed(KEY_LEFT) {
                        self.tour_page = self.tour_page.saturating_sub(1);
                        ui.request_repaint();
                    } else if ui.key_pressed(KEY_ESC) {
                        self.mode = HelpMode::Browser;
                        ui.request_repaint();
                    }
                }
                HelpMode::Browser => {
                    if !mods.ctrl && !mods.alt && ui.key_pressed(KEY_SLASH) {
                        self.focus_search_next = true;
                        ui.request_repaint();
                    } else if ui.key_pressed(KEY_ESC) && !self.search_query.is_empty() {
                        self.search_query.clear();
                        self.last_searched_query.clear();
                        self.search_hits.clear();
                        ui.request_repaint();
                    }
                }
            }
        }

        if let Some((ref msg, kind, _)) = self.toast_msg {
            let tw = 248.0_f32.min(full.w - 24.0);
            let tr = RectF::new(full.right() - tw - 14.0, full.bottom() - 70.0, tw, 36.0);
            ui.with_rect(tr, StackLayout::column(0.0), |ui| {
                ui.toast(msg, kind);
            });
            ui.request_repaint_after(Duration::from_millis(250));
        } else if self.disk_load_pending || self.search_pending {
            ui.request_repaint_after(Duration::from_millis(30));
        }

        self.save_config_if_dirty();
    }
}

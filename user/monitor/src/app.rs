//! Graphical UI for the Ferrite OS System Monitor (`monitor`).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::time::Duration;

use fe_abi::input::{KEY_DOWN, KEY_ESC, KEY_UP};
use fe_font::{Align, Ellipsis, LayoutOptions, TextStyle, Wrap, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_ui::{
    App, ChartSeries, DialogSpec, Length, ScrollOptions, Size, SortOrder, StackLayout, TableColumn,
    TextFieldOptions, Ui,
};

use crate::config::{MonitorConfig, MonitorTab, SortColumn};
use crate::metrics::{
    MonitorHistory, ProcessRow, build_process_rows, format_bytes, format_cpu_time, format_rate_kbs,
    format_uptime, smooth_series,
};
use crate::sampler::{LiveBackend, SIGKILL, SIGTERM, SampleWorker, SystemBackend};

/// Pending process-termination confirmation state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSignal {
    pub pid: i32,
    pub name: String,
    pub signal: i32,
}

impl PendingSignal {
    pub fn is_force(&self) -> bool {
        self.signal == SIGKILL
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum NetFilter {
    #[default]
    All,
    Tcp,
    Udp,
    Listening,
}

/// Top-level Ferrite OS System Monitor application.
pub struct MonitorApp {
    config: MonitorConfig,
    persist_config: bool,
    config_dirty: bool,
    last_window_size: (u32, u32),

    // Background worker (live mode) OR synchronous backend (deterministic tests)
    worker: Option<SampleWorker>,
    sync_backend: Option<Box<dyn SystemBackend>>,
    last_worker_seq: u64,
    active_interval_ms: u32,
    paused: bool,

    history: MonitorHistory,
    last_error: Option<String>,
    status_msg: Option<(String, bool)>,

    // Processes tab state
    proc_search: String,
    selected_pid: Option<i32>,
    pending_signal: Option<PendingSignal>,

    // Network tab state
    net_filter: NetFilter,
    net_search: String,
}

impl MonitorApp {
    /// Creates a live System Monitor backed by a background sampling thread.
    pub fn new(config: MonitorConfig) -> MonitorApp {
        let interval = config.interval_ms;
        let worker = SampleWorker::spawn(Box::new(LiveBackend::new()), interval);
        let last_window_size = (config.window_width, config.window_height);
        MonitorApp {
            config,
            persist_config: true,
            config_dirty: false,
            last_window_size,
            worker: Some(worker),
            sync_backend: None,
            last_worker_seq: 0,
            active_interval_ms: interval,
            paused: false,
            history: MonitorHistory::default(),
            last_error: None,
            status_msg: None,
            proc_search: String::new(),
            selected_pid: None,
            pending_signal: None,
            net_filter: NetFilter::All,
            net_search: String::new(),
        }
    }

    /// Creates a deterministic synchronous MonitorApp for repeatable headless UI tests.
    pub fn new_with_sync_backend(
        config: MonitorConfig,
        mut backend: Box<dyn SystemBackend>,
        persist_config: bool,
    ) -> MonitorApp {
        let interval = config.interval_ms;
        let last_window_size = (config.window_width, config.window_height);
        let mut history = MonitorHistory::default();
        let mut last_error = None;
        match backend.sample() {
            Ok(s) => history.push_sample(s),
            Err(e) => last_error = Some(e),
        }
        MonitorApp {
            config,
            persist_config,
            config_dirty: false,
            last_window_size,
            worker: None,
            sync_backend: Some(backend),
            last_worker_seq: 0,
            active_interval_ms: interval,
            paused: false,
            history,
            last_error,
            status_msg: None,
            proc_search: String::new(),
            selected_pid: None,
            pending_signal: None,
            net_filter: NetFilter::All,
            net_search: String::new(),
        }
    }

    /// Collects one synchronous sample in test mode.
    pub fn step_sync_sample(&mut self) {
        if let Some(ref mut backend) = self.sync_backend {
            match backend.sample() {
                Ok(s) => {
                    self.history.push_sample(s);
                    self.last_error = None;
                }
                Err(e) => {
                    self.last_error = Some(e);
                }
            }
        }
    }

    pub fn tab(&self) -> MonitorTab {
        self.config.tab
    }

    pub fn history(&self) -> &MonitorHistory {
        &self.history
    }

    pub fn selected_pid(&self) -> Option<i32> {
        self.selected_pid
    }

    pub fn pending_signal(&self) -> Option<&PendingSignal> {
        self.pending_signal.as_ref()
    }

    pub fn active_interval_ms(&self) -> u32 {
        self.active_interval_ms
    }

    pub fn tree_view(&self) -> bool {
        self.config.tree_view
    }

    pub fn sort_column(&self) -> SortColumn {
        self.config.sort_column
    }

    pub fn status_message(&self) -> Option<&str> {
        self.status_msg.as_ref().map(|(s, _)| s.as_str())
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    fn set_tab(&mut self, tab: MonitorTab) {
        if self.config.tab != tab {
            self.config.tab = tab;
            self.config_dirty = true;
        }
    }

    fn save_config_if_dirty(&mut self) {
        if self.config_dirty && self.persist_config {
            let _ = self.config.save_default();
        }
        self.config_dirty = false;
    }

    fn dispatch_signal(&mut self, pid: i32, sig: i32) {
        if let Some(ref worker) = self.worker {
            worker.request_signal(pid, sig);
            self.status_msg = Some((
                format!(
                    "Sending {} to process {pid}...",
                    if sig == SIGKILL { "SIGKILL" } else { "SIGTERM" }
                ),
                false,
            ));
        } else if let Some(ref mut backend) = self.sync_backend {
            match backend.send_signal(pid, sig) {
                Ok(()) => {
                    self.status_msg = Some((
                        format!(
                            "Sent {} to process {pid}.",
                            if sig == SIGKILL {
                                "Force End (SIGKILL)"
                            } else {
                                "End (SIGTERM)"
                            }
                        ),
                        false,
                    ));
                    if let Ok(s) = backend.sample() {
                        self.history.push_sample(s);
                    }
                }
                Err(msg) => {
                    self.status_msg = Some((msg, true));
                }
            }
        }
    }

    fn draw_aligned_text(
        ui: &mut Ui<'_>,
        rect: RectF,
        text: &str,
        style: TextStyle,
        color: Color,
        align: Align,
    ) {
        let style = style.color(color.premultiplied());
        let opts = LayoutOptions {
            max_width: Some(rect.w.max(1.0)),
            align,
            wrap: Wrap::None,
            ellipsis: Ellipsis::End,
            ..LayoutOptions::default()
        };
        let measured = layout_text(ui.font_set(), text, style, &opts);
        let ty = rect.y + ((rect.h - measured.height() as f32) * 0.5).max(0.0);
        ui.painter()
            .text_layout(Point::new(rect.x, ty), text, style, &opts);
    }

    fn draw_pill_button(
        ui: &mut Ui<'_>,
        id_salt: (&str, u32),
        rect: RectF,
        label: &str,
        active: bool,
        danger: bool,
        disabled: bool,
    ) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let id = ui.make_id(id_salt);
        let resp = ui.interact(id, rect, !disabled);
        ui.record_widget(id, "button", label, rect);

        let (bg, fg, border) = if disabled {
            (colors.surface2, colors.text3, colors.line)
        } else if danger {
            if resp.pressed {
                (colors.danger, colors.on_danger, colors.danger)
            } else if resp.hovered {
                (colors.danger_soft, colors.danger_text, colors.danger)
            } else {
                (colors.surface, colors.danger_text, colors.line)
            }
        } else if active {
            if resp.pressed {
                (
                    colors.accent_pressed,
                    colors.on_accent,
                    colors.accent_pressed,
                )
            } else if resp.hovered {
                (colors.accent_hover, colors.on_accent, colors.accent_hover)
            } else {
                (colors.accent, colors.on_accent, colors.accent)
            }
        } else if resp.pressed || resp.hovered {
            (colors.surface3, colors.text, colors.line_strong)
        } else {
            (colors.surface, colors.text, colors.line)
        };

        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, 1.0, border);
            if resp.keyboard_focused {
                p.focus_ring(
                    rect,
                    metrics.radius_control,
                    metrics.focus_width,
                    metrics.focus_gap,
                    colors.accent,
                );
            }
        }
        Self::draw_aligned_text(
            ui,
            RectF::new(rect.x + 6.0, rect.y, (rect.w - 12.0).max(8.0), rect.h),
            label,
            ui.fonts().strong,
            fg,
            Align::Center,
        );
        if resp.clicked && !disabled {
            ui.request_repaint();
            true
        } else {
            false
        }
    }

    fn draw_toolbar(&mut self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let rect = ui.allocate_sized(Length::Fill(1.0), Length::Fixed(48.0), Size::new(0.0, 48.0));
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.bottom() - 1.0, rect.w, colors.line);
        }

        let inner = inset_xy(rect, metrics.space_3, metrics.space_2);
        let seg_w = 310.0_f32.min(inner.w * 0.5);
        let mut tab_idx = self.config.tab.index();
        ui.with_rect(
            RectF::new(inner.x, inner.y, seg_w, inner.h),
            StackLayout::row(0.0),
            |ui| {
                ui.segmented_control(&["Overview", "Processes", "Network"], &mut tab_idx);
            },
        );
        let chosen = MonitorTab::from_index(tab_idx);
        if chosen != self.config.tab {
            self.set_tab(chosen);
            ui.request_repaint();
        }

        // Right controls: Uptime badge, Pause/Live, Refresh
        let ref_w = 78.0_f32;
        let pause_w = 74.0_f32;
        let ref_r = RectF::new(inner.right() - ref_w, inner.y + 1.0, ref_w, inner.h - 2.0);
        let pause_r = RectF::new(
            ref_r.x - 8.0 - pause_w,
            inner.y + 1.0,
            pause_w,
            inner.h - 2.0,
        );

        if Self::draw_pill_button(
            ui,
            ("tb_pause", 0),
            pause_r,
            if self.paused { "Paused" } else { "Live" },
            !self.paused,
            false,
            false,
        ) {
            self.paused = !self.paused;
            if let Some(ref w) = self.worker {
                w.set_paused(self.paused);
            }
        }
        if Self::draw_pill_button(ui, ("tb_ref", 1), ref_r, "Refresh", false, false, false) {
            if let Some(ref w) = self.worker {
                w.request_refresh();
            } else {
                self.step_sync_sample();
            }
        }

        let up_text = match self.history.latest() {
            Some(s) => format!("Uptime {}", format_uptime(s.uptime_secs)),
            None => String::from("Sampling..."),
        };
        let up_x = inner.x + seg_w + 12.0;
        let up_w = (pause_r.x - up_x - 12.0).max(60.0);
        Self::draw_aligned_text(
            ui,
            RectF::new(up_x, inner.y, up_w, inner.h),
            &up_text,
            ui.fonts().mono,
            colors.text2,
            Align::Right,
        );
    }

    fn draw_overview_tab(&mut self, ui: &mut Ui<'_>, body: RectF) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let padded = inset_xy(body, metrics.space_3, metrics.space_3);

        let Some(latest) = self.history.latest().cloned() else {
            Self::draw_aligned_text(
                ui,
                RectF::new(padded.x, padded.y + 32.0, padded.w, 28.0),
                self.last_error
                    .as_deref()
                    .unwrap_or("Collecting initial system metrics..."),
                ui.fonts().section_title,
                if self.last_error.is_some() {
                    colors.danger_text
                } else {
                    colors.text2
                },
                Align::Center,
            );
            return;
        };

        // 1. Top 4 KPI summary cards
        let kpi_h = 84.0_f32;
        let gap = 10.0_f32;
        let card_w = ((padded.w - gap * 3.0) / 4.0).max(120.0);

        let total_cpu = self.history.last_cpu_total();
        let ghz = if latest.cpu_hz > 0 {
            format!("{:.2} GHz", latest.cpu_hz as f64 / 1_000_000_000.0)
        } else {
            String::from("ARM64")
        };
        let load_txt = format!(
            "Load {:.2}  {:.2}  {:.2}",
            latest.load_avg[0], latest.load_avg[1], latest.load_avg[2]
        );
        self.draw_kpi_card(
            ui,
            RectF::new(padded.x, padded.y, card_w, kpi_h),
            "Processor",
            &format!("{total_cpu:.1}%"),
            &format!("{} cores @ {ghz}  |  {load_txt}", latest.cpus),
            (total_cpu / 100.0).clamp(0.0, 1.0),
            colors.accent,
        );

        let mem_pct = latest.mem_pct();
        self.draw_kpi_card(
            ui,
            RectF::new(padded.x + (card_w + gap), padded.y, card_w, kpi_h),
            "Memory",
            &format!("{mem_pct:.1}%"),
            &format!(
                "{} / {}  (Kernel {})",
                format_bytes(latest.mem_used()),
                format_bytes(latest.mem_total),
                format_bytes(latest.mem_kernel)
            ),
            (mem_pct / 100.0).clamp(0.0, 1.0),
            colors.info,
        );

        let (temp_val, temp_sub, temp_frac, temp_col) = match latest.temp_c {
            Some(c) => {
                let col = if c >= 75.0 {
                    colors.danger
                } else if c >= 62.0 {
                    colors.warn
                } else {
                    colors.ok
                };
                let status = if latest.throttled != 0 {
                    "Thermal or voltage throttle active"
                } else if c >= 75.0 {
                    "Hot - check cooling"
                } else {
                    "Normal operating temperature"
                };
                (
                    format!("{c:.1} C"),
                    status.to_string(),
                    ((c - 20.0) / 70.0).clamp(0.0, 1.0),
                    col,
                )
            }
            None => (
                String::from("N/A"),
                if latest.is_emulator {
                    String::from("No thermal sensor in QEMU")
                } else {
                    String::from("Thermal sensor unavailable")
                },
                0.0,
                colors.text3,
            ),
        };
        self.draw_kpi_card(
            ui,
            RectF::new(padded.x + (card_w + gap) * 2.0, padded.y, card_w, kpi_h),
            "Temperature",
            &temp_val,
            &temp_sub,
            temp_frac,
            temp_col,
        );

        self.draw_kpi_card(
            ui,
            RectF::new(padded.x + (card_w + gap) * 3.0, padded.y, card_w, kpi_h),
            "System",
            &format!("{} procs", latest.processes.len()),
            &format!(
                "{} threads  |  {}",
                latest.total_threads.max(latest.processes.len() as u32),
                latest.hostname
            ),
            0.0,
            colors.accent,
        );

        // 2. 2x2 Smooth Charts Grid
        let charts_y = padded.y + kpi_h + gap;
        let charts_h = (padded.bottom() - charts_y).max(200.0);
        let half_w = ((padded.w - gap) * 0.5).max(200.0);
        let half_h = ((charts_h - gap) * 0.5).max(110.0);

        // Palette for multi-series charts
        let c_core = [
            colors.info,
            colors.warn,
            colors.danger,
            Color::rgb(138, 100, 214),
        ];

        // Chart 1 (Top-Left): CPU Load (Total + Per-Core)
        let cpu_rect = RectF::new(padded.x, charts_y, half_w, half_h);
        let total_smooth = smooth_series(&self.history.cpu_total);
        let core_smooths: Vec<Vec<f32>> = self
            .history
            .cpu_cores
            .iter()
            .map(|v| smooth_series(v))
            .collect();
        let mut cpu_series: Vec<ChartSeries<'_>> = Vec::with_capacity(1 + core_smooths.len());
        cpu_series.push(ChartSeries {
            label: "Total",
            values: &total_smooth,
            color: colors.accent,
        });
        let core_labels = ["CPU 0", "CPU 1", "CPU 2", "CPU 3"];
        for (i, vals) in core_smooths.iter().enumerate() {
            cpu_series.push(ChartSeries {
                label: core_labels.get(i).copied().unwrap_or("Core"),
                values: vals,
                color: c_core[i % c_core.len()],
            });
        }
        let mut core_summary = String::new();
        for i in 0..core_smooths.len() {
            if i > 0 {
                core_summary.push_str("  ");
            }
            core_summary.push_str(&format!("C{i}:{:.0}%", self.history.last_cpu_core(i)));
        }
        self.draw_chart_card(
            ui,
            cpu_rect,
            "CPU Load (Total & Per Core, %)",
            &core_summary,
            &cpu_series,
        );

        // Chart 2 (Top-Right): Memory & Temperature
        let mem_rect = RectF::new(padded.x + half_w + gap, charts_y, half_w, half_h);
        let mem_smooth = smooth_series(&self.history.mem_pct);
        let temp_smooth = smooth_series(&self.history.temp_c);
        let mut mem_series: Vec<ChartSeries<'_>> = Vec::new();
        mem_series.push(ChartSeries {
            label: "Memory %",
            values: &mem_smooth,
            color: colors.info,
        });
        if latest.temp_c.is_some() {
            mem_series.push(ChartSeries {
                label: "Temp C",
                values: &temp_smooth,
                color: colors.warn,
            });
        }
        let mem_hdr = match latest.temp_c {
            Some(c) => format!("Mem {:.1}%  |  Temp {:.1} C", mem_pct, c),
            None => format!("Mem {:.1}% ({})", mem_pct, format_bytes(latest.mem_used())),
        };
        self.draw_chart_card(ui, mem_rect, "Memory & Temperature", &mem_hdr, &mem_series);

        // Chart 3 (Bottom-Left): Network Throughput
        let net_rect = RectF::new(padded.x, charts_y + half_h + gap, half_w, half_h);
        let rx_smooth = smooth_series(&self.history.net_rx_kbs);
        let tx_smooth = smooth_series(&self.history.net_tx_kbs);
        let net_series = [
            ChartSeries {
                label: "RX KB/s",
                values: &rx_smooth,
                color: colors.ok,
            },
            ChartSeries {
                label: "TX KB/s",
                values: &tx_smooth,
                color: colors.info,
            },
        ];
        let net_hdr = format!(
            "RX {}  |  TX {}",
            format_rate_kbs(self.history.last_net_rx()),
            format_rate_kbs(self.history.last_net_tx())
        );
        self.draw_chart_card(ui, net_rect, "Network Throughput", &net_hdr, &net_series);

        // Chart 4 (Bottom-Right): Disk Throughput
        let disk_rect = RectF::new(
            padded.x + half_w + gap,
            charts_y + half_h + gap,
            half_w,
            half_h,
        );
        let dr_smooth = smooth_series(&self.history.disk_read_kbs);
        let dw_smooth = smooth_series(&self.history.disk_write_kbs);
        let disk_series = [
            ChartSeries {
                label: "Read KB/s",
                values: &dr_smooth,
                color: colors.info,
            },
            ChartSeries {
                label: "Write KB/s",
                values: &dw_smooth,
                color: colors.warn,
            },
        ];
        let disk_hdr = format!(
            "Read {}  |  Write {}",
            format_rate_kbs(self.history.last_disk_read()),
            format_rate_kbs(self.history.last_disk_write())
        );
        self.draw_chart_card(ui, disk_rect, "Disk Throughput", &disk_hdr, &disk_series);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_kpi_card(
        &self,
        ui: &mut Ui<'_>,
        rect: RectF,
        title: &str,
        value: &str,
        subtitle: &str,
        bar_frac: f32,
        bar_col: Color,
    ) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(rect, metrics.radius_window, 1.0, colors.line);
        }
        let inner = inset_xy(rect, 12.0, 8.0);
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, inner.y, inner.w, 16.0),
            title,
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, inner.y + 18.0, inner.w, 26.0),
            value,
            ui.fonts().section_title,
            colors.text,
            Align::Left,
        );
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x, inner.y + 44.0, inner.w, 16.0),
            subtitle,
            ui.fonts().caption,
            colors.text2,
            Align::Left,
        );
        if bar_frac > 0.0 {
            let br = RectF::new(inner.x, rect.bottom() - 9.0, inner.w, 4.0);
            let mut p = ui.painter();
            p.fill_round_rect(br, 2.0, colors.surface3);
            let fw = (br.w * bar_frac.clamp(0.0, 1.0)).max(2.0);
            p.fill_round_rect(RectF::new(br.x, br.y, fw, br.h), 2.0, bar_col);
        }
    }

    fn draw_chart_card(
        &self,
        ui: &mut Ui<'_>,
        rect: RectF,
        title: &str,
        right_label: &str,
        series: &[ChartSeries<'_>],
    ) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(rect, metrics.radius_window, 1.0, colors.line);
        }
        let inner = inset_xy(rect, 10.0, 8.0);
        let hdr_h = 20.0_f32;
        let title_w = inner.w * 0.52;
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x + 2.0, inner.y, title_w, hdr_h),
            title,
            ui.fonts().strong,
            colors.text,
            Align::Left,
        );
        Self::draw_aligned_text(
            ui,
            RectF::new(inner.x + title_w, inner.y, inner.w - title_w - 2.0, hdr_h),
            right_label,
            ui.fonts().mono,
            colors.text2,
            Align::Right,
        );
        let chart_r = RectF::new(
            inner.x,
            inner.y + hdr_h + 4.0,
            inner.w,
            (inner.h - hdr_h - 4.0).max(60.0),
        );
        ui.with_rect(chart_r, StackLayout::column(0.0), |ui| {
            ui.line_chart(series, Size::new(chart_r.w, chart_r.h));
        });
    }

    fn draw_processes_tab(&mut self, ui: &mut Ui<'_>, body: RectF) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let padded = inset_xy(body, metrics.space_3, metrics.space_3);
        let mut search_focused = false;

        let top_h = 36.0_f32;
        let top_r = RectF::new(padded.x, padded.y, padded.w, top_h);
        let search_w = (top_r.w - 390.0).clamp(160.0, 340.0);

        ui.with_rect(
            RectF::new(top_r.x, top_r.y, search_w, top_h),
            StackLayout::row(0.0),
            |ui| {
                let r = ui.text_field_with(
                    "Search Processes",
                    &mut self.proc_search,
                    &TextFieldOptions::default()
                        .placeholder("Search name, user, or PID...")
                        .clear_button(true),
                );
                search_focused = ui.is_focused(r.id);
            },
        );

        let tree_x = top_r.x + search_w + 10.0;
        if Self::draw_pill_button(
            ui,
            ("proc_tree", 0),
            RectF::new(tree_x, top_r.y + 2.0, 96.0, 32.0),
            if self.config.tree_view {
                "Tree: On"
            } else {
                "Tree: Off"
            },
            self.config.tree_view,
            false,
            false,
        ) {
            self.config.tree_view = !self.config.tree_view;
            self.config_dirty = true;
            ui.request_repaint();
        }

        let rows: Vec<ProcessRow> = match self.history.latest() {
            Some(s) => build_process_rows(
                &s.processes,
                &self.history.proc_cpu_pct,
                self.config.sort_column,
                self.config.sort_desc,
                &self.proc_search,
                self.config.tree_view,
            ),
            None => Vec::new(),
        };

        // Keep selected PID valid if still present
        let selected_row = self
            .selected_pid
            .and_then(|pid| rows.iter().find(|r| r.pid == pid).cloned());

        let count_x = tree_x + 106.0;
        let force_w = 104.0_f32;
        let end_w = 78.0_f32;
        let force_r = RectF::new(top_r.right() - force_w, top_r.y + 2.0, force_w, 32.0);
        let end_r = RectF::new(force_r.x - 8.0 - end_w, top_r.y + 2.0, end_w, 32.0);

        let count_w = (end_r.x - count_x - 8.0).max(40.0);
        Self::draw_aligned_text(
            ui,
            RectF::new(count_x, top_r.y, count_w, top_h),
            &format!("{} processes", rows.len()),
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );

        let has_sel = selected_row.is_some();
        if Self::draw_pill_button(ui, ("proc_end", 1), end_r, "End", false, true, !has_sel)
            && let Some(ref sel) = selected_row
        {
            self.pending_signal = Some(PendingSignal {
                pid: sel.pid,
                name: sel.name.clone(),
                signal: SIGTERM,
            });
            ui.request_repaint();
        }
        if Self::draw_pill_button(
            ui,
            ("proc_kill", 2),
            force_r,
            "Force End",
            false,
            true,
            !has_sel,
        ) && let Some(ref sel) = selected_row
        {
            self.pending_signal = Some(PendingSignal {
                pid: sel.pid,
                name: sel.name.clone(),
                signal: SIGKILL,
            });
            ui.request_repaint();
        }

        // Split main area: Process Table (left) + Process Details (right on wide screens)
        let main_y = top_r.bottom() + 10.0;
        let main_h = (padded.bottom() - main_y).max(160.0);
        let wide = padded.w >= 860.0;
        let (table_rect, detail_rect) = if wide {
            let det_w = 270.0_f32;
            let gap = 10.0_f32;
            (
                RectF::new(
                    padded.x,
                    main_y,
                    (padded.w - det_w - gap).max(400.0),
                    main_h,
                ),
                RectF::new(padded.right() - det_w, main_y, det_w, main_h),
            )
        } else {
            let det_h = 136.0_f32;
            let gap = 8.0_f32;
            (
                RectF::new(
                    padded.x,
                    main_y,
                    padded.w,
                    (main_h - det_h - gap).max(120.0),
                ),
                RectF::new(padded.x, padded.bottom() - det_h, padded.w, det_h),
            )
        };

        // Process Table Card
        {
            let mut p = ui.painter();
            p.fill_round_rect(table_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(table_rect, metrics.radius_window, 1.0, colors.line);
        }
        let t_inner = inset_xy(table_rect, 2.0, 2.0);
        let tw = t_inner.w;
        let col_user = 88.0_f32;
        let col_cpu = 74.0_f32;
        let col_mem = 94.0_f32;
        let col_thr = 70.0_f32;
        let col_time = 82.0_f32;
        let col_name = (tw - col_user - col_cpu - col_mem - col_thr - col_time).max(130.0);

        let columns = [
            TableColumn {
                title: "Name",
                width: col_name,
                sortable: true,
                resizable: false,
            },
            TableColumn {
                title: "User",
                width: col_user,
                sortable: true,
                resizable: false,
            },
            TableColumn {
                title: "CPU %",
                width: col_cpu,
                sortable: true,
                resizable: false,
            },
            TableColumn {
                title: "Memory",
                width: col_mem,
                sortable: true,
                resizable: false,
            },
            TableColumn {
                title: "Threads",
                width: col_thr,
                sortable: true,
                resizable: false,
            },
            TableColumn {
                title: "Time",
                width: col_time,
                sortable: true,
                resizable: false,
            },
        ];

        ui.with_rect(t_inner, StackLayout::column(0.0), |ui| {
            let order = if self.config.sort_desc {
                SortOrder::Descending
            } else {
                SortOrder::Ascending
            };
            if let Some(clicked_col) =
                ui.table_header(&columns, Some(self.config.sort_column.index()), order)
            {
                let sc = SortColumn::from_index(clicked_col);
                if sc == self.config.sort_column {
                    self.config.sort_desc = !self.config.sort_desc;
                } else {
                    self.config.sort_column = sc;
                    self.config.sort_desc = !matches!(sc, SortColumn::Name | SortColumn::User);
                }
                self.config_dirty = true;
                ui.request_repaint();
            }

            let list_avail = ui.available_rect();
            if rows.is_empty() {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(list_avail.x, list_avail.y + 28.0, list_avail.w, 24.0),
                    "No matching processes found.",
                    ui.fonts().body,
                    colors.text3,
                    Align::Center,
                );
            } else {
                let row_h = 28.0_f32;
                let mut clicked_pid = None;
                ui.scroll_area_with(
                    ui.make_id("proc_scroll"),
                    Size::new(list_avail.w, list_avail.h.max(60.0)),
                    ScrollOptions {
                        gap: Some(0.0),
                        ..ScrollOptions::default()
                    },
                    |ui| {
                        for (idx, row) in rows.iter().enumerate() {
                            let rr = ui.allocate_sized(
                                Length::Fill(1.0),
                                Length::Fixed(row_h),
                                Size::new(0.0, row_h),
                            );
                            let id = ui.make_id(("proc_row", row.pid));
                            let resp = ui.interact(id, rr, true);
                            ui.record_widget(id, "row", format!("{} ({})", row.name, row.pid), rr);
                            if resp.clicked {
                                clicked_pid = Some(row.pid);
                            }

                            let is_sel = self.selected_pid == Some(row.pid);
                            let bg = if is_sel {
                                colors.accent_soft
                            } else if resp.hovered {
                                colors.surface3
                            } else if idx % 2 == 1 {
                                colors.surface2
                            } else {
                                Color::TRANSPARENT
                            };
                            if bg.a > 0 {
                                ui.painter().fill_rect(rr, bg);
                            }
                            if is_sel {
                                ui.painter()
                                    .fill_rect(RectF::new(rr.x, rr.y, 3.0, rr.h), colors.accent);
                            }

                            let fg = if is_sel {
                                colors.accent_text
                            } else {
                                colors.text
                            };
                            let mut x = rr.x;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 8.0, rr.y, col_name - 12.0, rr.h),
                                &row.display_name,
                                if self.config.tree_view {
                                    ui.fonts().mono
                                } else {
                                    ui.fonts().body
                                },
                                fg,
                                Align::Left,
                            );
                            x += col_name;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 6.0, rr.y, col_user - 10.0, rr.h),
                                &row.user,
                                ui.fonts().body,
                                colors.text2,
                                Align::Left,
                            );
                            x += col_user;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 4.0, rr.y, col_cpu - 10.0, rr.h),
                                &format!("{:.1}%", row.cpu_pct),
                                ui.fonts().mono,
                                if row.cpu_pct >= 50.0 {
                                    colors.warn
                                } else {
                                    colors.text
                                },
                                Align::Right,
                            );
                            x += col_cpu;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 4.0, rr.y, col_mem - 10.0, rr.h),
                                &format_bytes(row.mem_bytes),
                                ui.fonts().mono,
                                colors.text2,
                                Align::Right,
                            );
                            x += col_mem;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 4.0, rr.y, col_thr - 10.0, rr.h),
                                &format!("{}", row.threads),
                                ui.fonts().mono,
                                colors.text2,
                                Align::Right,
                            );
                            x += col_thr;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 4.0, rr.y, col_time - 12.0, rr.h),
                                &format_cpu_time(row.cpu_ns),
                                ui.fonts().mono,
                                colors.text2,
                                Align::Right,
                            );
                        }
                    },
                );
                if let Some(pid) = clicked_pid {
                    self.selected_pid = Some(pid);
                    ui.request_repaint();
                }
            }
        });

        // Keyboard up/down row navigation when search is unfocused and no modal dialog is open
        if !search_focused && self.pending_signal.is_none() && !rows.is_empty() {
            if ui.key_pressed(KEY_DOWN) {
                let next_idx = match self
                    .selected_pid
                    .and_then(|p| rows.iter().position(|r| r.pid == p))
                {
                    Some(i) => (i + 1).min(rows.len() - 1),
                    None => 0,
                };
                self.selected_pid = Some(rows[next_idx].pid);
                ui.request_repaint();
            } else if ui.key_pressed(KEY_UP) {
                let prev_idx = match self
                    .selected_pid
                    .and_then(|p| rows.iter().position(|r| r.pid == p))
                {
                    Some(i) => i.saturating_sub(1),
                    None => 0,
                };
                self.selected_pid = Some(rows[prev_idx].pid);
                ui.request_repaint();
            }
        }

        // Process Details Inspector Card
        {
            let mut p = ui.painter();
            p.fill_round_rect(detail_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(detail_rect, metrics.radius_window, 1.0, colors.line);
        }
        let d_inner = inset_xy(detail_rect, 12.0, 10.0);
        if let Some(sel) = selected_row {
            let open_socks = self
                .history
                .latest()
                .map(|s| s.connections.iter().filter(|c| c.pid == sel.pid).count())
                .unwrap_or(0);
            ui.with_rect(d_inner, StackLayout::column(5.0), |ui| {
                let hdr =
                    ui.allocate_sized(Length::Fill(1.0), Length::Fixed(24.0), Size::new(0.0, 24.0));
                Self::draw_aligned_text(
                    ui,
                    hdr,
                    &sel.name,
                    ui.fonts().section_title,
                    colors.text,
                    Align::Left,
                );
                let items: [(&str, String); 9] = [
                    ("PID / PPID", format!("{} / {}", sel.pid, sel.ppid)),
                    ("User", format!("{} ({}:{})", sel.user, sel.uid, sel.gid)),
                    ("State", sel.state.clone()),
                    (
                        "CPU Load",
                        format!("{:.1}%  (Core {})", sel.cpu_pct, sel.cpu_core),
                    ),
                    ("Memory", format_bytes(sel.mem_bytes)),
                    ("Threads", format!("{}", sel.threads)),
                    ("Nice / PGID", format!("{} / {}", sel.nice, sel.pgid)),
                    ("CPU Time", format_cpu_time(sel.cpu_ns)),
                    ("Sockets", format!("{open_socks}")),
                ];
                let max_rows = if wide { items.len() } else { 4 };
                for (k, v) in items.iter().take(max_rows) {
                    let rr = ui.allocate_sized(
                        Length::Fill(1.0),
                        Length::Fixed(20.0),
                        Size::new(0.0, 20.0),
                    );
                    Self::draw_aligned_text(
                        ui,
                        RectF::new(rr.x, rr.y, 92.0, rr.h),
                        k,
                        ui.fonts().caption,
                        colors.text3,
                        Align::Left,
                    );
                    Self::draw_aligned_text(
                        ui,
                        RectF::new(rr.x + 94.0, rr.y, (rr.w - 94.0).max(40.0), rr.h),
                        v,
                        ui.fonts().mono,
                        colors.text,
                        Align::Right,
                    );
                }
            });
        } else {
            Self::draw_aligned_text(
                ui,
                RectF::new(d_inner.x, d_inner.y + 20.0, d_inner.w, 24.0),
                "Select a process to view details.",
                ui.fonts().body,
                colors.text3,
                Align::Center,
            );
        }

        search_focused
    }

    fn draw_network_tab(&mut self, ui: &mut Ui<'_>, body: RectF) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let padded = inset_xy(body, metrics.space_3, metrics.space_3);
        let mut search_focused = false;

        let latest = self.history.latest().cloned();
        let interfaces = latest
            .as_ref()
            .map(|s| s.net_interfaces.clone())
            .unwrap_or_default();
        let all_conns = latest
            .as_ref()
            .map(|s| s.connections.clone())
            .unwrap_or_default();

        // 1. Interfaces summary strip
        let if_h = 74.0_f32;
        let if_rect = RectF::new(padded.x, padded.y, padded.w, if_h);
        {
            let mut p = ui.painter();
            p.fill_round_rect(if_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(if_rect, metrics.radius_window, 1.0, colors.line);
        }
        let if_inner = inset_xy(if_rect, 12.0, 8.0);
        if interfaces.is_empty() {
            Self::draw_aligned_text(
                ui,
                if_inner,
                "No active network interfaces reported.",
                ui.fonts().body,
                colors.text3,
                Align::Center,
            );
        } else {
            let shown = interfaces.len().min(3);
            let gap = 12.0_f32;
            let cw = ((if_inner.w - gap * (shown as f32 - 1.0)) / shown as f32).max(160.0);
            for (i, ni) in interfaces.iter().take(shown).enumerate() {
                let cr = RectF::new(
                    if_inner.x + i as f32 * (cw + gap),
                    if_inner.y,
                    cw,
                    if_inner.h,
                );
                {
                    let mut p = ui.painter();
                    p.fill_round_rect(cr, metrics.radius_control, colors.surface2);
                }
                let ci = inset_xy(cr, 10.0, 4.0);
                let link = if ni.link_mbps > 0 {
                    format!("{} Mbps", ni.link_mbps)
                } else if ni.up {
                    String::from("UP")
                } else {
                    String::from("DOWN")
                };
                Self::draw_aligned_text(
                    ui,
                    RectF::new(ci.x, ci.y, ci.w, 22.0),
                    &format!("{}  ({})  |  {link}", ni.name, ni.ip),
                    ui.fonts().strong,
                    colors.text,
                    Align::Left,
                );
                Self::draw_aligned_text(
                    ui,
                    RectF::new(ci.x, ci.y + 24.0, ci.w, 20.0),
                    &format!(
                        "RX {}  |  TX {}  |  Err {}/{}",
                        format_bytes(ni.rx_bytes),
                        format_bytes(ni.tx_bytes),
                        ni.rx_errors,
                        ni.tx_errors
                    ),
                    ui.fonts().mono,
                    colors.text2,
                    Align::Left,
                );
            }
        }

        // 2. Filter bar
        let bar_y = if_rect.bottom() + 10.0;
        let bar_h = 34.0_f32;
        let seg_w = 290.0_f32;
        let mut f_idx = match self.net_filter {
            NetFilter::All => 0,
            NetFilter::Tcp => 1,
            NetFilter::Udp => 2,
            NetFilter::Listening => 3,
        };
        ui.with_rect(
            RectF::new(padded.x, bar_y, seg_w, bar_h),
            StackLayout::row(0.0),
            |ui| {
                ui.segmented_control(&["All", "TCP", "UDP", "Listening"], &mut f_idx);
            },
        );
        self.net_filter = match f_idx {
            1 => NetFilter::Tcp,
            2 => NetFilter::Udp,
            3 => NetFilter::Listening,
            _ => NetFilter::All,
        };

        let search_x = padded.x + seg_w + 12.0;
        let search_w = (padded.right() - search_x).max(120.0);
        ui.with_rect(
            RectF::new(search_x, bar_y, search_w, bar_h),
            StackLayout::row(0.0),
            |ui| {
                let r = ui.text_field_with(
                    "Filter Connections",
                    &mut self.net_search,
                    &TextFieldOptions::default()
                        .placeholder("Filter address, port, state, or program...")
                        .clear_button(true),
                );
                search_focused = ui.is_focused(r.id);
            },
        );

        let q = self.net_search.trim().to_ascii_lowercase();
        let filtered: Vec<_> = all_conns
            .into_iter()
            .filter(|c| match self.net_filter {
                NetFilter::All => true,
                NetFilter::Tcp => c.proto == "TCP",
                NetFilter::Udp => c.proto == "UDP",
                NetFilter::Listening => c.listening,
            })
            .filter(|c| {
                if q.is_empty() {
                    return true;
                }
                c.local.to_ascii_lowercase().contains(&q)
                    || c.remote.to_ascii_lowercase().contains(&q)
                    || c.state.to_ascii_lowercase().contains(&q)
                    || c.program.to_ascii_lowercase().contains(&q)
                    || format!("{}", c.pid).contains(&q)
            })
            .collect();

        // 3. Connections table
        let tbl_y = bar_y + bar_h + 10.0;
        let tbl_rect = RectF::new(
            padded.x,
            tbl_y,
            padded.w,
            (padded.bottom() - tbl_y).max(140.0),
        );
        {
            let mut p = ui.painter();
            p.fill_round_rect(tbl_rect, metrics.radius_window, colors.surface);
            p.stroke_round_rect(tbl_rect, metrics.radius_window, 1.0, colors.line);
        }
        let t_inner = inset_xy(tbl_rect, 2.0, 2.0);
        let tw = t_inner.w;
        let c_proto = 68.0_f32;
        let c_state = 124.0_f32;
        let c_pid = 68.0_f32;
        let c_prog = 140.0_f32;
        let addr_w = ((tw - c_proto - c_state - c_pid - c_prog) * 0.5).max(110.0);

        let cols = [
            TableColumn {
                title: "Proto",
                width: c_proto,
                sortable: false,
                resizable: false,
            },
            TableColumn {
                title: "Local Address",
                width: addr_w,
                sortable: false,
                resizable: false,
            },
            TableColumn {
                title: "Remote Address",
                width: addr_w,
                sortable: false,
                resizable: false,
            },
            TableColumn {
                title: "State",
                width: c_state,
                sortable: false,
                resizable: false,
            },
            TableColumn {
                title: "PID",
                width: c_pid,
                sortable: false,
                resizable: false,
            },
            TableColumn {
                title: "Program",
                width: c_prog,
                sortable: false,
                resizable: false,
            },
        ];

        ui.with_rect(t_inner, StackLayout::column(0.0), |ui| {
            let _ = ui.table_header(&cols, None, SortOrder::Ascending);
            let avail = ui.available_rect();
            if filtered.is_empty() {
                Self::draw_aligned_text(
                    ui,
                    RectF::new(avail.x, avail.y + 28.0, avail.w, 24.0),
                    "No network connections match the current filter.",
                    ui.fonts().body,
                    colors.text3,
                    Align::Center,
                );
            } else {
                let row_h = 28.0_f32;
                ui.scroll_area_with(
                    ui.make_id("net_scroll"),
                    Size::new(avail.w, avail.h.max(60.0)),
                    ScrollOptions {
                        gap: Some(0.0),
                        ..ScrollOptions::default()
                    },
                    |ui| {
                        for (idx, c) in filtered.iter().enumerate() {
                            let rr = ui.allocate_sized(
                                Length::Fill(1.0),
                                Length::Fixed(row_h),
                                Size::new(0.0, row_h),
                            );
                            if idx % 2 == 1 {
                                ui.painter().fill_rect(rr, colors.surface2);
                            }
                            let mut x = rr.x;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 8.0, rr.y, c_proto - 10.0, rr.h),
                                &c.proto,
                                ui.fonts().strong,
                                colors.accent_text,
                                Align::Left,
                            );
                            x += c_proto;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 6.0, rr.y, addr_w - 10.0, rr.h),
                                &c.local,
                                ui.fonts().mono,
                                colors.text,
                                Align::Left,
                            );
                            x += addr_w;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 6.0, rr.y, addr_w - 10.0, rr.h),
                                &c.remote,
                                ui.fonts().mono,
                                colors.text2,
                                Align::Left,
                            );
                            x += addr_w;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 6.0, rr.y, c_state - 10.0, rr.h),
                                &c.state,
                                ui.fonts().mono,
                                if c.listening { colors.ok } else { colors.text },
                                Align::Left,
                            );
                            x += c_state;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 4.0, rr.y, c_pid - 10.0, rr.h),
                                &format!("{}", c.pid),
                                ui.fonts().mono,
                                colors.text2,
                                Align::Right,
                            );
                            x += c_pid;
                            Self::draw_aligned_text(
                                ui,
                                RectF::new(x + 6.0, rr.y, c_prog - 10.0, rr.h),
                                &c.program,
                                ui.fonts().body,
                                colors.text,
                                Align::Left,
                            );
                        }
                    },
                );
            }
        });

        search_focused
    }

    fn draw_confirm_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(pending) = self.pending_signal.clone() else {
            return;
        };
        let colors = *ui.colors();
        let is_force = pending.is_force();
        let title = if is_force {
            format!("Force end '{}'?", pending.name)
        } else {
            format!("End '{}'?", pending.name)
        };
        let spec = DialogSpec {
            id: ui.make_id("confirm_kill_dialog"),
            title,
            size: Size::new(440.0, 196.0),
            modal: true,
            native_window: false,
        };
        let mut decision: Option<bool> = None;
        ui.dialog(spec, |ui| {
            let area = ui.available_rect();
            let inner = inset_xy(area, 16.0, 12.0);
            let msg = if pending.pid <= 1 {
                format!(
                    "Process {} (PID {}) is a critical system process. Ending it may shut down the system.",
                    pending.name, pending.pid
                )
            } else if is_force {
                format!(
                    "Send SIGKILL to '{}' (PID {})? The process will stop immediately and any unsaved work will be lost.",
                    pending.name, pending.pid
                )
            } else {
                format!(
                    "Send SIGTERM to '{}' (PID {})? This asks the process to save its state and exit cleanly.",
                    pending.name, pending.pid
                )
            };
            let style = ui.fonts().body.color(colors.text.premultiplied());
            let opts = LayoutOptions {
                max_width: Some(inner.w),
                align: Align::Left,
                wrap: Wrap::Word,
                ellipsis: Ellipsis::None,
                ..LayoutOptions::default()
            };
            ui.painter()
                .text_layout(Point::new(inner.x, inner.y), &msg, style, &opts);

            let btn_y = inner.bottom() - 34.0;
            let confirm_w = if is_force { 122.0 } else { 116.0 };
            let cancel_w = 88.0;
            let confirm_r = RectF::new(inner.right() - confirm_w, btn_y, confirm_w, 32.0);
            let cancel_r = RectF::new(confirm_r.x - 10.0 - cancel_w, btn_y, cancel_w, 32.0);
            if Self::draw_pill_button(ui, ("dlg_cancel", 0), cancel_r, "Cancel", false, false, false) {
                decision = Some(false);
            }
            if Self::draw_pill_button(
                ui,
                ("dlg_confirm", 1),
                confirm_r,
                if is_force { "Confirm Force End" } else { "Confirm End" },
                false,
                true,
                false,
            ) {
                decision = Some(true);
            }
        });

        if ui.key_pressed(KEY_ESC) {
            decision = Some(false);
        }
        if let Some(go) = decision {
            self.pending_signal = None;
            if go {
                self.dispatch_signal(pending.pid, pending.signal);
            }
            ui.request_repaint();
        }
    }

    fn draw_status_bar(&self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let rect = ui.allocate_sized(Length::Fill(1.0), Length::Fixed(26.0), Size::new(0.0, 26.0));
        {
            let mut p = ui.painter();
            p.fill_rect(rect, colors.surface2);
            p.hline(rect.x, rect.y, rect.w, colors.line);
        }
        let cadence = if self.paused {
            String::from("Paused")
        } else {
            format!(
                "Sampling every {:.1}s",
                self.active_interval_ms as f32 / 1000.0
            )
        };
        let left = format!(
            "System Monitor  |  {cadence}  |  {} samples  |  Ctrl+1..3 tabs",
            self.history.sample_count
        );
        Self::draw_aligned_text(
            ui,
            RectF::new(rect.x + metrics.space_3, rect.y, rect.w * 0.58, rect.h),
            &left,
            ui.fonts().caption,
            colors.text3,
            Align::Left,
        );
        if let Some((msg, is_err)) = &self.status_msg {
            Self::draw_aligned_text(
                ui,
                RectF::new(
                    rect.x + rect.w * 0.58,
                    rect.y,
                    rect.w * 0.42 - metrics.space_3,
                    rect.h,
                ),
                msg,
                ui.fonts().caption,
                if *is_err {
                    colors.danger_text
                } else {
                    colors.accent_text
                },
                Align::Right,
            );
        }
    }
}

impl App for MonitorApp {
    fn update(&mut self, ui: &mut Ui<'_>) {
        let win_sz = ui.window_size();
        let w_u32 = (win_sz.w as u32).clamp(640, 3840);
        let h_u32 = (win_sz.h as u32).clamp(460, 2160);
        if (w_u32, h_u32) != self.last_window_size {
            self.last_window_size = (w_u32, h_u32);
            self.config.window_width = w_u32;
            self.config.window_height = h_u32;
            self.config_dirty = true;
        }

        // Adaptive low-load cadence: 1s when focused, 5s when unfocused/hidden
        let desired_interval = if ui.input().window_focused {
            self.config.interval_ms
        } else {
            self.config.hidden_interval_ms
        };
        if desired_interval != self.active_interval_ms {
            self.active_interval_ms = desired_interval;
            if let Some(ref w) = self.worker {
                w.set_interval_ms(desired_interval);
            }
        }

        // Drain asynchronous background worker results without blocking
        if let Some(ref w) = self.worker {
            if let Some(sample_res) = w.poll_sample(&mut self.last_worker_seq) {
                match sample_res {
                    Ok(s) => {
                        self.history.push_sample(s);
                        self.last_error = None;
                    }
                    Err(e) => {
                        self.last_error = Some(e);
                    }
                }
            }
            if let Some((pid, sig, res)) = w.poll_signal_result() {
                match res {
                    Ok(()) => {
                        self.status_msg = Some((
                            format!(
                                "Sent {} to process {pid}.",
                                if sig == SIGKILL { "SIGKILL" } else { "SIGTERM" }
                            ),
                            false,
                        ));
                    }
                    Err(msg) => {
                        self.status_msg = Some((msg, true));
                    }
                }
            }
        }

        // Tab shortcuts
        if ui.input().shortcut_pressed("Ctrl+1") || ui.input().shortcut_pressed("Alt+1") {
            self.set_tab(MonitorTab::Overview);
        } else if ui.input().shortcut_pressed("Ctrl+2") || ui.input().shortcut_pressed("Alt+2") {
            self.set_tab(MonitorTab::Processes);
        } else if ui.input().shortcut_pressed("Ctrl+3") || ui.input().shortcut_pressed("Alt+3") {
            self.set_tab(MonitorTab::Network);
        }

        let full = ui.available_rect();
        ui.with_rect(full, StackLayout::column(0.0), |ui| {
            self.draw_toolbar(ui);
            let body_h = (full.h - 48.0 - 26.0).max(180.0);
            let body = ui.allocate_sized(
                Length::Fill(1.0),
                Length::Fixed(body_h),
                Size::new(0.0, body_h),
            );
            {
                let bg = ui.colors().surface;
                ui.painter().fill_rect(body, bg);
            }
            match self.config.tab {
                MonitorTab::Overview => self.draw_overview_tab(ui, body),
                MonitorTab::Processes => {
                    let _ = self.draw_processes_tab(ui, body);
                }
                MonitorTab::Network => {
                    let _ = self.draw_network_tab(ui, body);
                }
            }
            self.draw_status_bar(ui);
        });

        self.draw_confirm_dialog(ui);

        let repaint_ms = if self.paused {
            2_000
        } else {
            self.active_interval_ms
        };
        ui.request_repaint_after(Duration::from_millis(repaint_ms as u64));
        self.save_config_if_dirty();
    }
}

fn inset_xy(r: RectF, dx: f32, dy: f32) -> RectF {
    RectF::new(
        r.x + dx,
        r.y + dy,
        (r.w - dx * 2.0).max(0.0),
        (r.h - dy * 2.0).max(0.0),
    )
}

//! Modal message boxes and real filesystem file chooser dialogs.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_abi::input::{KEY_ENTER, KEY_ESC, KEY_KPENTER};
use fe_gfx::{Point, RectF};
use fe_theme::icon_for_file;

use crate::context::{DialogSpec, Ui};
use crate::geom::Size;
use crate::layout::StackLayout;

use super::{
    FileChooserMode, FileChooserResult, LabelStyle, MessageBoxButtons, MessageBoxResult,
    TextFieldOptions,
};

#[derive(Clone, Debug)]
struct DirRow {
    name: String,
    full_path: String,
    is_dir: bool,
    size: u64,
}

#[derive(Clone, Debug)]
struct FileChooserState {
    current_dir: String,
    selected_entry: Option<usize>,
    show_hidden: bool,
    entries: Vec<DirRow>,
    error: Option<String>,
    loaded_dir: String,
    loaded_hidden: bool,
}

impl FileChooserState {
    fn new(initial_path: &str) -> FileChooserState {
        let dir = initial_directory(initial_path);
        let mut st = FileChooserState {
            current_dir: dir,
            selected_entry: None,
            show_hidden: false,
            entries: Vec::new(),
            error: None,
            loaded_dir: String::new(),
            loaded_hidden: false,
        };
        st.reload();
        st
    }

    fn reload(&mut self) {
        self.entries.clear();
        self.error = None;
        self.selected_entry = None;
        self.loaded_dir = self.current_dir.clone();
        self.loaded_hidden = self.show_hidden;

        match fe_ulib::fs::read_dir(&self.current_dir) {
            Ok(iter) => {
                for item in iter {
                    let Ok(entry) = item else {
                        continue;
                    };
                    let name = entry.file_name();
                    if name == "." || name == ".." {
                        continue;
                    }
                    if !self.show_hidden && name.starts_with('.') {
                        continue;
                    }
                    let full_path = join_path(&self.current_dir, &name);
                    let (is_dir, size) = match entry.metadata() {
                        Ok(meta) => (meta.is_dir(), meta.len()),
                        Err(_) => (entry.file_type().is_ok_and(|ft| ft.is_dir()), 0),
                    };
                    self.entries.push(DirRow {
                        name,
                        full_path,
                        is_dir,
                        size,
                    });
                }
                self.entries.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| {
                            a.name
                                .to_ascii_lowercase()
                                .cmp(&b.name.to_ascii_lowercase())
                        })
                        .then_with(|| a.name.cmp(&b.name))
                });
            }
            Err(_) => {
                self.error = Some(format!("Cannot read directory {}", self.current_dir));
            }
        }
    }
}

impl Ui<'_> {
    /// Draws a modal message box dialog and returns which button was pressed.
    pub fn message_box(
        &mut self,
        title: &str,
        body: &str,
        buttons: MessageBoxButtons,
    ) -> MessageBoxResult {
        let id = self.make_id(("message_box", title));
        let win = self.window_size();
        let w = (win.w - 40.0).clamp(240.0, 400.0);
        let h = (win.h - 40.0).clamp(150.0, 210.0);
        let mut result = MessageBoxResult::None;

        if self.input().key_pressed(KEY_ESC) {
            result = match buttons {
                MessageBoxButtons::Ok => MessageBoxResult::Ok,
                MessageBoxButtons::OkCancel | MessageBoxButtons::YesNoCancel => {
                    MessageBoxResult::Cancel
                }
                MessageBoxButtons::YesNo => MessageBoxResult::No,
            };
        }

        self.dialog(
            DialogSpec {
                id,
                title: title.to_string(),
                size: Size::new(w, h),
                modal: true,
                native_window: false,
            },
            |ui| {
                ui.label_wrapped(body, LabelStyle::Body);
                ui.space(ui.metrics().space_3);
                ui.row(|row| match buttons {
                    MessageBoxButtons::Ok => {
                        if row.primary_button("OK").clicked {
                            result = MessageBoxResult::Ok;
                        }
                    }
                    MessageBoxButtons::OkCancel => {
                        if row.button("Cancel").clicked {
                            result = MessageBoxResult::Cancel;
                        }
                        if row.primary_button("OK").clicked {
                            result = MessageBoxResult::Ok;
                        }
                    }
                    MessageBoxButtons::YesNo => {
                        if row.button("No").clicked {
                            result = MessageBoxResult::No;
                        }
                        if row.primary_button("Yes").clicked {
                            result = MessageBoxResult::Yes;
                        }
                    }
                    MessageBoxButtons::YesNoCancel => {
                        if row.button("Cancel").clicked {
                            result = MessageBoxResult::Cancel;
                        }
                        if row.button("No").clicked {
                            result = MessageBoxResult::No;
                        }
                        if row.primary_button("Yes").clicked {
                            result = MessageBoxResult::Yes;
                        }
                    }
                });
            },
        );
        result
    }

    /// Draws a modal filesystem file chooser dialog supporting open, save, and directory selection.
    pub fn file_chooser(
        &mut self,
        mode: FileChooserMode,
        path_input: &mut String,
    ) -> FileChooserResult {
        let title = match mode {
            FileChooserMode::OpenFile => "Open file",
            FileChooserMode::SaveFile => "Save file",
            FileChooserMode::ChooseDirectory => "Choose folder",
        };
        let confirm_label = match mode {
            FileChooserMode::OpenFile => "Open",
            FileChooserMode::SaveFile => "Save",
            FileChooserMode::ChooseDirectory => "Select",
        };
        let id = self.make_id(("file_chooser", title));
        let win = self.window_size();
        let dlg_w = (win.w - 32.0).clamp(280.0, 520.0);
        let dlg_h = (win.h - 32.0).clamp(240.0, 390.0);

        let mut st = self
            .state_mut()
            .get_or_insert_with(id, || FileChooserState::new(path_input))
            .clone();

        if st.loaded_dir != st.current_dir || st.loaded_hidden != st.show_hidden {
            st.reload();
        }

        let mut result = FileChooserResult::Pending;
        if self.input().key_pressed(KEY_ESC) {
            result = FileChooserResult::Cancelled;
        }

        let list_id = id.with_str("entries");
        let mut navigate_to: Option<String> = None;

        self.dialog(
            DialogSpec {
                id,
                title: title.to_string(),
                size: Size::new(dlg_w, dlg_h),
                modal: true,
                native_window: false,
            },
            |ui| {
                // Navigation bar: Up, Home, Refresh, Hidden toggle, current directory caption.
                ui.row_with(StackLayout::row(ui.metrics().space_1), |row| {
                    if row.icon_button("arrow-up", "Parent folder").clicked {
                        navigate_to = Some(parent_dir(&st.current_dir));
                    }
                    if row.icon_button("home", "Home folder").clicked {
                        let home = fe_ulib::env::var("HOME").unwrap_or_else(|_| String::from("/"));
                        navigate_to = Some(home);
                    }
                    if row.icon_button("refresh", "Refresh").clicked {
                        st.loaded_dir.clear();
                    }
                    row.checkbox("Hidden", &mut st.show_hidden);
                });
                if st.loaded_dir != st.current_dir || st.loaded_hidden != st.show_hidden {
                    st.reload();
                }

                // Clickable breadcrumbs for the current directory.
                let segments = path_segments(&st.current_dir);
                let seg_refs: Vec<&str> = segments.iter().map(String::as_str).collect();
                if let Some(clicked_seg) = ui.breadcrumbs(&seg_refs) {
                    navigate_to = Some(join_segments(&segments[..=clicked_seg]));
                }

                // Directory listing inside a virtual list.
                let row_h = ui.metrics().row_height;
                let list_h = (dlg_h - 210.0).clamp(80.0, 176.0);
                if let Some(ref err) = st.error {
                    ui.empty_state("folder", "Folder unavailable", err);
                } else if st.entries.is_empty() {
                    ui.empty_state("folder", "Empty folder", "No files or folders here.");
                } else {
                    let count = st.entries.len();
                    let colors = *ui.colors();
                    let metrics = *ui.metrics();
                    let size_style = ui.fonts().caption.color(colors.text2.premultiplied());
                    ui.virtual_list(list_id, count, row_h, list_h, |vui, idx, row_rect| {
                        let entry = &st.entries[idx];
                        let icon = icon_for_file(&entry.name, entry.is_dir);
                        let is_sel = st.selected_entry == Some(idx);
                        let r = vui.list_item(&entry.name, Some(icon), is_sel);
                        if !entry.is_dir {
                            let sz = format_size(entry.size);
                            let sm = vui.measure_text(&sz, size_style);
                            vui.painter().text(
                                Point::new(
                                    (row_rect.right() - sm.w - metrics.space_2).max(row_rect.x),
                                    row_rect.y + (row_rect.h - sm.h) * 0.5,
                                ),
                                sz,
                                size_style,
                            );
                        }
                        if r.double_clicked {
                            if entry.is_dir {
                                navigate_to = Some(entry.full_path.clone());
                            } else if mode == FileChooserMode::OpenFile {
                                *path_input = entry.full_path.clone();
                                result = FileChooserResult::Selected(entry.full_path.clone());
                            }
                        } else if r.clicked {
                            st.selected_entry = Some(idx);
                            if entry.is_dir {
                                if mode == FileChooserMode::ChooseDirectory {
                                    *path_input = entry.full_path.clone();
                                } else {
                                    navigate_to = Some(entry.full_path.clone());
                                }
                            } else if mode != FileChooserMode::ChooseDirectory {
                                *path_input = entry.full_path.clone();
                            }
                        }
                    });
                }

                // Editable path input.
                let path_opts = TextFieldOptions::default()
                    .placeholder("Enter file path")
                    .clear_button(true);
                let field_resp = ui.text_field_with("Path", path_input, &path_opts);
                let enter_confirm = field_resp.focused
                    && (ui.input().key_pressed(KEY_ENTER) || ui.input().key_pressed(KEY_KPENTER));

                // Action buttons.
                ui.row(|row| {
                    if row.button("Cancel").clicked {
                        result = FileChooserResult::Cancelled;
                    }
                    let confirm_clicked =
                        row.primary_button(confirm_label).clicked || enter_confirm;
                    if confirm_clicked {
                        let trimmed = path_input.trim();
                        if !trimmed.is_empty() {
                            let resolved = if trimmed.starts_with('/') {
                                trimmed.to_string()
                            } else {
                                join_path(&st.current_dir, trimmed)
                            };
                            *path_input = resolved.clone();
                            result = FileChooserResult::Selected(resolved);
                        } else if mode == FileChooserMode::ChooseDirectory {
                            *path_input = st.current_dir.clone();
                            result = FileChooserResult::Selected(st.current_dir.clone());
                        }
                    }
                });
            },
        );

        if let Some(next_dir) = navigate_to {
            st.current_dir = next_dir;
            st.reload();
            if mode == FileChooserMode::ChooseDirectory {
                *path_input = st.current_dir.clone();
            }
            self.request_repaint();
        }

        let _ = RectF::new(0.0, 0.0, 0.0, 0.0);
        if let Some(slot) = self.state_mut().get_mut::<FileChooserState>(id) {
            *slot = st;
        }
        result
    }
}

fn initial_directory(path_input: &str) -> String {
    let trimmed = path_input.trim();
    if !trimmed.is_empty() {
        if let Ok(meta) = fe_ulib::fs::metadata(trimmed)
            && meta.is_dir()
        {
            return normalize_dir(trimmed);
        }
        let parent = parent_dir(trimmed);
        if fe_ulib::fs::metadata(&parent).is_ok_and(|m| m.is_dir()) {
            return parent;
        }
    }
    if let Ok(home) = fe_ulib::env::var("HOME")
        && fe_ulib::fs::metadata(&home).is_ok_and(|m| m.is_dir())
    {
        return normalize_dir(&home);
    }
    String::from("/")
}

fn normalize_dir(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        String::from("/")
    } else {
        trimmed.to_string()
    }
}

fn parent_dir(path: &str) -> String {
    let norm = normalize_dir(path);
    if norm == "/" {
        return String::from("/");
    }
    match norm.rfind('/') {
        Some(0) | None => String::from("/"),
        Some(idx) => norm[..idx].to_string(),
    }
}

fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{}/{name}", dir.trim_end_matches('/'))
    }
}

fn path_segments(dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    out.push(String::from("/"));
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        out.push(part.to_string());
    }
    out
}

fn join_segments(segs: &[String]) -> String {
    if segs.len() <= 1 {
        return String::from("/");
    }
    let mut out = String::new();
    for part in &segs[1..] {
        out.push('/');
        out.push_str(part);
    }
    out
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        let kib = bytes / 1024;
        let frac = ((bytes % 1024) * 10) / 1024;
        format!("{kib}.{frac} KiB")
    } else {
        let mib = bytes / (1024 * 1024);
        let frac = ((bytes % (1024 * 1024)) * 10) / (1024 * 1024);
        format!("{mib}.{frac} MiB")
    }
}

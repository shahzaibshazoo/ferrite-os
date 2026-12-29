//! Standard widget library for Ferrite OS.
//!
//! Ownership boundary: Track 19 owns `crates/fe-ui/src/widgets` and expands all
//! widget implementations, visual states, popups, and polish here while keeping
//! these public types and method signatures compatible with Track 18 and
//! application Tracks 32 to 39.

mod basic;
mod data;
mod dialogs;
mod menus;
mod text_edit;
mod visual;

#[cfg(test)]
mod tests;

use alloc::string::String;
use alloc::vec::Vec;

use fe_font::TextStyle;
use fe_gfx::{Color, RectF};

use crate::context::Ui;

/// Visual emphasis variant for [`Ui::button_styled`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ButtonStyle {
    /// Standard bordered surface button.
    #[default]
    Normal,
    /// Accent-filled primary action button.
    Primary,
    /// Destructive action button using the theme danger role.
    Danger,
    /// Borderless button that reveals a surface on hover.
    Flat,
    /// Compact icon-only button.
    Icon,
}

/// Typographic and semantic role for [`Ui::label_styled`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LabelStyle {
    /// 13 px body text.
    #[default]
    Body,
    /// 11 px caption or hint text.
    Caption,
    /// 13 px semibold emphasis text.
    Strong,
    /// 15 px emphasized body text.
    Emphasis,
    /// 15 px semibold dialog title.
    DialogTitle,
    /// 20 px semibold section title.
    SectionTitle,
    /// 28 px semibold page title.
    PageTitle,
    /// 13 px monospaced text.
    Mono,
    /// Secondary muted body text.
    Secondary,
    /// Accent-colored text.
    Accent,
    /// Success-colored text.
    Ok,
    /// Warning-colored text.
    Warn,
    /// Error-colored text.
    Danger,
}

/// Semantic color tone for [`Ui::badge`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BadgeTone {
    /// Neutral surface badge.
    #[default]
    Neutral,
    /// Theme accent badge.
    Accent,
    /// Secondary copper highlight badge.
    Copper,
    /// Success status badge.
    Ok,
    /// Warning status badge.
    Warn,
    /// Error status badge.
    Danger,
    /// Informational status badge.
    Info,
}

/// Semantic severity for [`Ui::toast`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToastKind {
    /// Informational toast.
    #[default]
    Info,
    /// Success toast.
    Ok,
    /// Warning toast.
    Warn,
    /// Error toast.
    Danger,
}

/// Configuration for [`Ui::text_field_with`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextFieldOptions<'a> {
    /// Placeholder text shown when empty.
    pub placeholder: &'a str,
    /// Optional leading icon name from `fe-theme`.
    pub icon: Option<&'a str>,
    /// Show a clear button when text is non-empty.
    pub clear_button: bool,
    /// Mask characters for password entry.
    pub password: bool,
}

impl<'a> TextFieldOptions<'a> {
    /// Sets placeholder text shown when the field is empty.
    pub const fn placeholder(mut self, placeholder: &'a str) -> TextFieldOptions<'a> {
        self.placeholder = placeholder;
        self
    }

    /// Sets an optional leading icon name from `fe-theme`.
    pub const fn icon(mut self, icon: &'a str) -> TextFieldOptions<'a> {
        self.icon = Some(icon);
        self
    }

    /// Enables or disables the trailing clear button.
    pub const fn clear_button(mut self, clear_button: bool) -> TextFieldOptions<'a> {
        self.clear_button = clear_button;
        self
    }

    /// Enables or disables password masking.
    pub const fn password(mut self, password: bool) -> TextFieldOptions<'a> {
        self.password = password;
        self
    }
}

/// Column definition for [`Ui::table_header`].
#[derive(Clone, Debug, PartialEq)]
pub struct TableColumn<'a> {
    /// Column heading text.
    pub title: &'a str,
    /// Column width in logical pixels.
    pub width: f32,
    /// Whether clicking the header toggles sort order.
    pub sortable: bool,
    /// Whether the column divider can be dragged.
    pub resizable: bool,
}

/// Sort direction for table columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortOrder {
    /// Smallest or earliest first.
    #[default]
    Ascending,
    /// Largest or latest first.
    Descending,
}

/// Menu entry for menu bars and context menus.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    /// Display label.
    pub label: String,
    /// Optional icon name from `fe-theme`.
    pub icon: Option<String>,
    /// Optional shortcut hint such as `"Ctrl+S"`.
    pub shortcut: Option<String>,
    /// Optional check mark state.
    pub checked: Option<bool>,
    /// True when the entry can be activated.
    pub enabled: bool,
    /// Nested submenu items.
    pub submenu: Vec<MenuItem>,
}

impl MenuItem {
    /// Creates an enabled plain menu item.
    pub fn new(label: impl Into<String>) -> MenuItem {
        MenuItem {
            label: label.into(),
            icon: None,
            shortcut: None,
            checked: None,
            enabled: true,
            submenu: Vec::new(),
        }
    }

    /// Creates a visual menu separator row.
    pub fn separator() -> MenuItem {
        MenuItem {
            label: String::from("-"),
            icon: None,
            shortcut: None,
            checked: None,
            enabled: false,
            submenu: Vec::new(),
        }
    }

    /// Attaches a shortcut hint string.
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> MenuItem {
        self.shortcut = Some(shortcut.into());
        self
    }

    /// Attaches a line icon name.
    pub fn icon(mut self, icon: impl Into<String>) -> MenuItem {
        self.icon = Some(icon.into());
        self
    }

    /// Sets an optional check mark state on this item.
    pub fn checked(mut self, checked: bool) -> MenuItem {
        self.checked = Some(checked);
        self
    }

    /// Enables or disables this menu item.
    pub fn enabled(mut self, enabled: bool) -> MenuItem {
        self.enabled = enabled;
        self
    }

    /// Attaches nested submenu items.
    pub fn submenu(mut self, submenu: Vec<MenuItem>) -> MenuItem {
        self.submenu = submenu;
        self
    }

    /// Returns true when this entry acts as a visual separator.
    pub(crate) fn is_separator(&self) -> bool {
        !self.enabled
            && self.submenu.is_empty()
            && self.icon.is_none()
            && self.shortcut.is_none()
            && self.checked.is_none()
            && (self.label.is_empty() || self.label == "-")
    }
}

/// One data series for [`Ui::line_chart`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartSeries<'a> {
    /// Series legend label.
    pub label: &'a str,
    /// Sample values ordered oldest to newest.
    pub values: &'a [f32],
    /// Stroke color.
    pub color: Color,
}

/// Mode for the standard file chooser dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FileChooserMode {
    /// Select an existing file to open.
    #[default]
    OpenFile,
    /// Choose a path to save a file.
    SaveFile,
    /// Choose an existing directory.
    ChooseDirectory,
}

/// Outcome returned by [`Ui::file_chooser`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FileChooserResult {
    /// Dialog is still open.
    #[default]
    Pending,
    /// User confirmed a path.
    Selected(String),
    /// User cancelled the dialog.
    Cancelled,
}

/// Button set for [`Ui::message_box`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageBoxButtons {
    /// Single OK button.
    #[default]
    Ok,
    /// OK and Cancel buttons.
    OkCancel,
    /// Yes and No buttons.
    YesNo,
    /// Yes, No, and Cancel buttons.
    YesNoCancel,
}

/// Outcome returned by [`Ui::message_box`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MessageBoxResult {
    /// Still waiting for user response.
    #[default]
    None,
    /// OK pressed.
    Ok,
    /// Cancel pressed.
    Cancel,
    /// Yes pressed.
    Yes,
    /// No pressed.
    No,
}

pub(crate) fn resolve_label_style(ui: &Ui<'_>, kind: LabelStyle) -> TextStyle {
    let f = ui.fonts();
    let c = ui.colors();
    let base = match kind {
        LabelStyle::Body => f.body,
        LabelStyle::Caption => f.caption,
        LabelStyle::Strong => f.strong,
        LabelStyle::Emphasis => f.emphasis,
        LabelStyle::DialogTitle => f.dialog_title,
        LabelStyle::SectionTitle => f.section_title,
        LabelStyle::PageTitle => f.page_title,
        LabelStyle::Mono => f.mono,
        LabelStyle::Secondary => f.body.color(c.text2.premultiplied()),
        LabelStyle::Accent => f.body.color(c.accent_text.premultiplied()),
        LabelStyle::Ok => f.body.color(c.ok_text.premultiplied()),
        LabelStyle::Warn => f.body.color(c.warn_text.premultiplied()),
        LabelStyle::Danger => f.body.color(c.danger_text.premultiplied()),
    };
    if ui.is_enabled() {
        base
    } else {
        base.color(c.text3.premultiplied())
    }
}

pub(crate) fn draw_focus_ring(ui: &mut Ui<'_>, rect: RectF, radius: f32) {
    let m = *ui.metrics();
    let color = ui.colors().focus_ring;
    ui.painter()
        .focus_ring(rect, radius, m.focus_width, m.focus_gap, color);
}

pub(crate) fn tint_color(base: Color, toward: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let mix = |a: u8, b: u8| -> u8 {
        let v = a as f32 + (b as f32 - a as f32) * t;
        v.clamp(0.0, 255.0) as u8
    };
    Color::rgba(
        mix(base.r, toward.r),
        mix(base.g, toward.g),
        mix(base.b, toward.b),
        base.a,
    )
}

//! A theme: every colour, size and text style the interface uses.

use crate::contrast::{readable_on, text_on};
use crate::metrics::Metrics;
use crate::palette::{self, AccentColors, Base, Status, hex};
use core::fmt;
use fe_font::{TextStyle, Weight};
use fe_gfx::{Color, Shadow};

/// The themes that can be chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeId {
    /// The default light theme.
    #[default]
    CoreLight,
    /// The default dark theme.
    CoreDark,
    /// Dark blue grey.
    Basalt,
    /// Light neutral white.
    Paper,
    /// Dark green.
    Moss,
    /// White on black with strong lines and no shadows.
    HighContrast,
}

/// The accent colours that can be chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Accent {
    /// Enamel green, the default.
    #[default]
    Enamel,
    /// Bare copper.
    Copper,
    /// Cobalt blue.
    Cobalt,
    /// Plum violet.
    Plum,
    /// Amber.
    Amber,
    /// Steel grey blue.
    Steel,
}

/// Compares a name from a configuration file with an id such as `core-light`.
/// Case is ignored, and spaces and underscores count as hyphens.
fn same_name(given: &str, id: &str) -> bool {
    let norm = |c: char| match c {
        ' ' | '_' => '-',
        c => c.to_ascii_lowercase(),
    };
    given.trim().chars().map(norm).eq(id.chars().map(norm))
}

impl ThemeId {
    /// All themes in the order settings show them.
    pub const ALL: [ThemeId; 6] = [
        ThemeId::CoreLight,
        ThemeId::CoreDark,
        ThemeId::Basalt,
        ThemeId::Paper,
        ThemeId::Moss,
        ThemeId::HighContrast,
    ];

    /// The name to show to people.
    pub const fn name(self) -> &'static str {
        match self {
            ThemeId::CoreLight => "Core Light",
            ThemeId::CoreDark => "Core Dark",
            ThemeId::Basalt => "Basalt",
            ThemeId::Paper => "Paper",
            ThemeId::Moss => "Moss",
            ThemeId::HighContrast => "High contrast",
        }
    }

    /// The name to write into `appearance.conf`.
    pub const fn id(self) -> &'static str {
        match self {
            ThemeId::CoreLight => "core-light",
            ThemeId::CoreDark => "core-dark",
            ThemeId::Basalt => "basalt",
            ThemeId::Paper => "paper",
            ThemeId::Moss => "moss",
            ThemeId::HighContrast => "high-contrast",
        }
    }

    /// Looks a theme up by its id or its name.
    pub fn from_name(name: &str) -> Option<ThemeId> {
        ThemeId::ALL.into_iter().find(|t| same_name(name, t.id()))
    }

    /// True for themes with light text on dark surfaces.
    pub const fn is_dark(self) -> bool {
        !matches!(self, ThemeId::CoreLight | ThemeId::Paper)
    }

    fn base(self) -> &'static Base {
        match self {
            ThemeId::CoreLight => &palette::CORE_LIGHT,
            ThemeId::CoreDark => &palette::CORE_DARK,
            ThemeId::Basalt => &palette::BASALT,
            ThemeId::Paper => &palette::PAPER,
            ThemeId::Moss => &palette::MOSS,
            ThemeId::HighContrast => &palette::HIGH_CONTRAST,
        }
    }
}

impl Accent {
    /// All accents in the order settings show them.
    pub const ALL: [Accent; 6] = [
        Accent::Enamel,
        Accent::Copper,
        Accent::Cobalt,
        Accent::Plum,
        Accent::Amber,
        Accent::Steel,
    ];

    /// The name to show to people.
    pub const fn name(self) -> &'static str {
        match self {
            Accent::Enamel => "Enamel",
            Accent::Copper => "Copper",
            Accent::Cobalt => "Cobalt",
            Accent::Plum => "Plum",
            Accent::Amber => "Amber",
            Accent::Steel => "Steel",
        }
    }

    /// The name to write into `appearance.conf`.
    pub const fn id(self) -> &'static str {
        match self {
            Accent::Enamel => "enamel",
            Accent::Copper => "copper",
            Accent::Cobalt => "cobalt",
            Accent::Plum => "plum",
            Accent::Amber => "amber",
            Accent::Steel => "steel",
        }
    }

    /// Looks an accent up by its id or its name.
    pub fn from_name(name: &str) -> Option<Accent> {
        Accent::ALL.into_iter().find(|a| same_name(name, a.id()))
    }

    /// The accent colour as it appears in a theme, for colour choosers.
    pub fn color_in(self, theme: ThemeId) -> Color {
        let c: &AccentColors = match self {
            Accent::Enamel => &palette::ENAMEL,
            Accent::Copper => &palette::COPPER,
            Accent::Cobalt => &palette::COBALT,
            Accent::Plum => &palette::PLUM,
            Accent::Amber => &palette::AMBER,
            Accent::Steel => &palette::STEEL,
        };
        hex(match theme {
            ThemeId::HighContrast => c.high,
            t if t.is_dark() => c.dark,
            _ => c.light,
        })
    }
}

/// Every colour role. All are opaque except [`Colors::scrim`] and
/// [`Colors::scrollbar_track`].
///
/// Which colour reads on which background:
///
/// * `text` and `text2` read on every background here, including the soft ones.
/// * `accent_text`, `copper_text`, `ok_text`, `warn_text`, `danger_text` and
///   `info_text` are for small coloured text on any surface and on their own
///   soft colour.
/// * `accent`, `copper`, `ok`, `warn`, `danger` and `info` are for fills,
///   borders, icons and large text. They also reach small text contrast on
///   `surface`.
/// * `on_accent`, `on_copper`, `on_ok`, `on_warn`, `on_danger` and `on_info`
///   are for text on a fill of that colour.
/// * `text3` is for placeholders and disabled things only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    /// Behind all windows.
    pub desktop: Color,
    /// Window body.
    pub surface: Color,
    /// Side bars and the bottom bar.
    pub surface2: Color,
    /// Inputs and hovered things.
    pub surface3: Color,
    /// Separators and borders.
    pub line: Color,
    /// Borders that must stand out, such as inputs and check boxes.
    pub line_strong: Color,
    /// Main text.
    pub text: Color,
    /// Secondary text.
    pub text2: Color,
    /// Placeholders and disabled text.
    pub text3: Color,

    /// The accent colour.
    pub accent: Color,
    /// An accent fill under the pointer.
    pub accent_hover: Color,
    /// A pressed accent fill.
    pub accent_pressed: Color,
    /// Links and other small text in the accent colour.
    pub accent_text: Color,
    /// Text on accent fills.
    pub on_accent: Color,
    /// Pale accent, the background of selected rows.
    pub accent_soft: Color,

    /// Second colour, for badges and highlights.
    pub copper: Color,
    /// Small text in copper.
    pub copper_text: Color,
    /// Text on copper fills.
    pub on_copper: Color,
    /// Pale copper.
    pub copper_soft: Color,

    /// Success.
    pub ok: Color,
    /// Small text for success.
    pub ok_text: Color,
    /// Text on a success fill.
    pub on_ok: Color,
    /// Background of a success notice.
    pub ok_soft: Color,
    /// Warning.
    pub warn: Color,
    /// Small text for a warning.
    pub warn_text: Color,
    /// Text on a warning fill.
    pub on_warn: Color,
    /// Background of a warning notice.
    pub warn_soft: Color,
    /// Errors and destructive actions.
    pub danger: Color,
    /// Small text for an error.
    pub danger_text: Color,
    /// Text on a danger fill.
    pub on_danger: Color,
    /// Background of an error notice.
    pub danger_soft: Color,
    /// Information.
    pub info: Color,
    /// Small text for information.
    pub info_text: Color,
    /// Text on an information fill.
    pub on_info: Color,
    /// Background of an information notice.
    pub info_soft: Color,

    /// A neutral control or row under the pointer.
    pub hover: Color,
    /// A pressed neutral control.
    pub pressed: Color,
    /// Selected rows in the focused view. Text on it is `text`.
    pub selection: Color,
    /// Selected rows when the view does not have the focus.
    pub selection_inactive: Color,
    /// Background of selected text.
    pub text_selection: Color,
    /// Every second row of long tables.
    pub row_alt: Color,
    /// The 2 pixel ring around the focused control.
    pub focus_ring: Color,

    /// Scroll bar thumb.
    pub scrollbar_thumb: Color,
    /// Scroll bar thumb under the pointer or being dragged.
    pub scrollbar_thumb_hover: Color,
    /// Behind the thumb, transparent in most themes.
    pub scrollbar_track: Color,

    /// Title bar of the active window.
    pub title_active: Color,
    /// Title of the active window.
    pub title_active_text: Color,
    /// Title bar of other windows.
    pub title_inactive: Color,
    /// Title of other windows.
    pub title_inactive_text: Color,
    /// Border of the active window.
    pub window_border: Color,
    /// Border of other windows.
    pub window_border_inactive: Color,

    /// Tool tip background.
    pub tooltip: Color,
    /// Tool tip text.
    pub tooltip_text: Color,
    /// Tool tip border.
    pub tooltip_border: Color,
    /// Dims what is behind a dialog. Translucent.
    pub scrim: Color,
}

/// Shadows of things that float. In the high contrast theme they are
/// invisible, borders separate things there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadows {
    /// The active window.
    pub window: Shadow,
    /// Other windows.
    pub window_inactive: Shadow,
    /// Menus, tool tips and notifications.
    pub popup: Shadow,
    /// Dialogs and the launcher.
    pub dialog: Shadow,
}

/// Colours of the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalColors {
    /// Default text.
    pub foreground: Color,
    /// Default background.
    pub background: Color,
    /// Cursor block.
    pub cursor: Color,
    /// Character under the cursor block.
    pub cursor_text: Color,
    /// Background of selected text.
    pub selection: Color,
    /// Black, red, green, yellow, blue, magenta, cyan, white and their bright
    /// forms, in the order of the ANSI escape codes.
    pub ansi: [Color; 16],
}

/// Colours of source code in the editors. All read on the editor background,
/// which is `surface`, and on `surface2` for the current line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxColors {
    /// Plain code.
    pub text: Color,
    /// Language keywords.
    pub keyword: Color,
    /// String and character literals.
    pub string: Color,
    /// Number literals.
    pub number: Color,
    /// Comments.
    pub comment: Color,
    /// Function and method names.
    pub function: Color,
    /// Type names.
    pub type_name: Color,
    /// Named constants and built in values.
    pub constant: Color,
    /// Macros, attributes and preprocessor lines.
    pub attribute: Color,
    /// Operators and punctuation.
    pub punctuation: Color,
    /// Headings and tags in markup.
    pub heading: Color,
    /// Text that cannot be parsed.
    pub invalid: Color,
}

/// The type ramp. Sizes are logical pixels and follow the chosen font size.
///
/// Colours are already set: `caption` is `text2`, the others are `text`.
/// Use [`scaled`] to get the style for device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fonts {
    /// 11, captions and hints.
    pub caption: TextStyle,
    /// 13, body text.
    pub body: TextStyle,
    /// 13 medium, button and tab labels.
    pub label: TextStyle,
    /// 13 semibold, column headings and emphasis.
    pub strong: TextStyle,
    /// 15, emphasised body.
    pub emphasis: TextStyle,
    /// 15 semibold, dialog and window titles.
    pub dialog_title: TextStyle,
    /// 20 semibold, section titles.
    pub section_title: TextStyle,
    /// 28 semibold, page titles.
    pub page_title: TextStyle,
    /// 13 monospaced, code and terminals.
    pub mono: TextStyle,
    /// 13 monospaced semibold, bold terminal text.
    pub mono_bold: TextStyle,
}

/// A text style for a display scale: size and letter spacing multiplied.
pub fn scaled(style: TextStyle, scale: f32) -> TextStyle {
    TextStyle {
        size: style.size * scale,
        letter_spacing: style.letter_spacing * scale,
        ..style
    }
}

/// The body font size of the design.
pub const DEFAULT_FONT_SIZE: u32 = 13;
/// Smallest body font size a user can choose.
pub const MIN_FONT_SIZE: u32 = 11;
/// Largest body font size a user can choose.
pub const MAX_FONT_SIZE: u32 = 20;

/// A name that no theme or accent has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// There is no theme of that name.
    UnknownTheme,
    /// There is no accent of that name.
    UnknownAccent,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LoadError::UnknownTheme => "unknown theme",
            LoadError::UnknownAccent => "unknown accent",
        })
    }
}

impl core::error::Error for LoadError {}

/// Everything a program needs to draw itself.
///
/// ```
/// use fe_theme::Theme;
///
/// let theme = Theme::load("core-dark", "copper", 13)?;
/// assert!(theme.is_dark());
/// assert_eq!(theme.metrics.control_height, 30.0);
/// # Ok::<(), fe_theme::LoadError>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// Which theme this is.
    pub id: ThemeId,
    /// The chosen accent.
    pub accent: Accent,
    /// The body font size after clamping.
    pub font_size: u32,
    /// Colour roles.
    pub colors: Colors,
    /// Sizes.
    pub metrics: Metrics,
    /// Text styles.
    pub fonts: Fonts,
    /// Shadows.
    pub shadows: Shadows,
    /// Terminal colours.
    pub terminal: TerminalColors,
    /// Editor colours.
    pub syntax: SyntaxColors,
}

impl Default for Theme {
    /// Core Light with the enamel accent.
    fn default() -> Theme {
        Theme::new(ThemeId::default(), Accent::default(), DEFAULT_FONT_SIZE)
    }
}

/// The names of all themes, for a chooser.
pub fn theme_names() -> [&'static str; 6] {
    ThemeId::ALL.map(ThemeId::name)
}

/// The names of all accents, for a chooser.
pub fn accent_names() -> [&'static str; 6] {
    Accent::ALL.map(Accent::name)
}

impl Theme {
    /// Builds a theme. A font size outside [`MIN_FONT_SIZE`] to
    /// [`MAX_FONT_SIZE`] is clamped.
    pub fn new(id: ThemeId, accent: Accent, font_size: u32) -> Theme {
        let font_size = font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        let factor = font_size as f32 / DEFAULT_FONT_SIZE as f32;
        let colors = colors(id, accent);
        Theme {
            id,
            accent,
            font_size,
            metrics: Metrics::scaled(factor),
            fonts: fonts(&colors, factor),
            shadows: shadows(id),
            terminal: terminal(id, &colors),
            syntax: syntax(id, &colors),
            colors,
        }
    }

    /// Builds a theme from the names in `appearance.conf`. Ids such as
    /// `core-light` and display names such as `Core Light` both work.
    pub fn load(name: &str, accent: &str, font_size: u32) -> Result<Theme, LoadError> {
        let id = ThemeId::from_name(name).ok_or(LoadError::UnknownTheme)?;
        let accent = Accent::from_name(accent).ok_or(LoadError::UnknownAccent)?;
        Ok(Theme::new(id, accent, font_size))
    }

    /// Like [`Theme::load`], but an unknown name falls back to the default, so
    /// that a damaged configuration file still gives a usable screen.
    pub fn load_or_default(name: &str, accent: &str, font_size: u32) -> Theme {
        Theme::new(
            ThemeId::from_name(name).unwrap_or_default(),
            Accent::from_name(accent).unwrap_or_default(),
            font_size,
        )
    }

    /// True for themes with light text on dark surfaces.
    pub fn is_dark(&self) -> bool {
        self.id.is_dark()
    }
}

fn status(id: ThemeId) -> &'static Status {
    match id {
        ThemeId::HighContrast => &palette::STATUS_HIGH,
        t if t.is_dark() => &palette::STATUS_DARK,
        _ => &palette::STATUS_LIGHT,
    }
}

fn colors(id: ThemeId, accent_id: Accent) -> Colors {
    let b = id.base();
    let dark = b.dark;
    let high = id == ThemeId::HighContrast;
    let (desktop, surface, surface2, surface3) = (
        hex(b.desktop),
        hex(b.surface),
        hex(b.surface2),
        hex(b.surface3),
    );
    let (line, line_strong) = (hex(b.line), hex(b.line_strong));
    let (text, text2, text3) = (hex(b.text), hex(b.text2), hex(b.text3));
    let s = status(id);

    // Steps away from the surface, towards the text colour.
    let hover = surface3;
    let pressed = surface3.mix(text, if dark { 0.07 } else { 0.06 });
    let row_alt = surface.mix(surface2, 0.55);

    let soft_amount = if high {
        0.38
    } else if dark {
        0.20
    } else {
        0.14
    };
    let soft = |c: Color| surface.mix(c, soft_amount);

    let accent = accent_id.color_in(id);
    // The design gives these two values for the default themes.
    let accent_soft = match (id, accent_id) {
        (ThemeId::CoreLight, Accent::Enamel) => hex(0xD6ECE4),
        (ThemeId::CoreDark, Accent::Enamel) => hex(0x15362C),
        _ => soft(accent),
    };
    let on_accent = match (id, accent_id) {
        (ThemeId::CoreLight, Accent::Enamel) => Color::WHITE,
        (ThemeId::CoreDark, Accent::Enamel) => hex(0x06130E),
        _ => text_on(accent),
    };
    // Hover and pressed move away from the text on them.
    let away = if on_accent.luminance() > accent.luminance() {
        Color::BLACK
    } else {
        Color::WHITE
    };
    let accent_hover = accent.mix(away, 0.10);
    let accent_pressed = accent.mix(away, 0.20);

    let selection = accent_soft;
    let selection_inactive = surface3.mix(surface2, 0.3);
    let text_selection = surface.mix(accent, if dark { 0.30 } else { 0.22 });

    let surfaces = [desktop, surface, surface2, surface3, pressed, selection];
    let on_surfaces = |c: Color, own_soft: Color| {
        let bg = [
            surfaces[0],
            surfaces[1],
            surfaces[2],
            surfaces[3],
            surfaces[4],
            surfaces[5],
            own_soft,
        ];
        readable_on(c, &bg, 4.5)
    };

    let copper = hex(s.copper);
    let (ok, warn, danger, info) = (hex(s.ok), hex(s.warn), hex(s.danger), hex(s.info));
    let (copper_soft, ok_soft, warn_soft, danger_soft, info_soft) =
        (soft(copper), soft(ok), soft(warn), soft(danger), soft(info));

    Colors {
        desktop,
        surface,
        surface2,
        surface3,
        line,
        line_strong,
        text,
        text2,
        text3,
        accent,
        accent_hover,
        accent_pressed,
        accent_text: on_surfaces(accent, accent_soft),
        on_accent,
        accent_soft,
        copper,
        copper_text: on_surfaces(copper, copper_soft),
        on_copper: text_on(copper),
        copper_soft,
        ok,
        ok_text: on_surfaces(ok, ok_soft),
        on_ok: text_on(ok),
        ok_soft,
        warn,
        warn_text: on_surfaces(warn, warn_soft),
        on_warn: text_on(warn),
        warn_soft,
        danger,
        danger_text: on_surfaces(danger, danger_soft),
        on_danger: text_on(danger),
        danger_soft,
        info,
        info_text: on_surfaces(info, info_soft),
        on_info: text_on(info),
        info_soft,
        hover,
        pressed,
        selection,
        selection_inactive,
        text_selection,
        row_alt,
        focus_ring: accent,
        scrollbar_thumb: surface.mix(text, if high { 0.62 } else { 0.26 }),
        scrollbar_thumb_hover: surface.mix(text, if high { 0.85 } else { 0.44 }),
        scrollbar_track: if high { surface3 } else { Color::TRANSPARENT },
        title_active: if dark { surface2 } else { surface },
        title_active_text: text,
        title_inactive: if dark { surface } else { surface2 },
        title_inactive_text: text2,
        window_border: if high { accent } else { line_strong },
        window_border_inactive: line,
        tooltip: if dark { surface3 } else { hex(0x1E232B) },
        tooltip_text: if dark { text } else { hex(0xEEF2F6) },
        tooltip_border: if dark { line_strong } else { hex(0x1E232B) },
        scrim: Color::rgba(0, 0, 0, if dark { 140 } else { 82 }),
    }
}

fn fonts(c: &Colors, factor: f32) -> Fonts {
    let color = c.text.premultiplied();
    let size = |design: f32| libm::roundf(design * factor);
    let sans =
        |design: f32, weight: Weight| TextStyle::new(size(design)).weight(weight).color(color);
    Fonts {
        caption: sans(11.0, Weight::REGULAR).color(c.text2.premultiplied()),
        body: sans(13.0, Weight::REGULAR),
        label: sans(13.0, Weight::MEDIUM),
        strong: sans(13.0, Weight::SEMIBOLD),
        emphasis: sans(15.0, Weight::REGULAR),
        dialog_title: sans(15.0, Weight::SEMIBOLD),
        section_title: sans(20.0, Weight::SEMIBOLD),
        page_title: sans(28.0, Weight::SEMIBOLD),
        mono: sans(13.0, Weight::REGULAR).mono(),
        mono_bold: sans(13.0, Weight::SEMIBOLD).mono(),
    }
}

fn shadows(id: ThemeId) -> Shadows {
    // Dark surfaces need a stronger shadow to show any.
    let strength: f32 = match id {
        ThemeId::HighContrast => 0.0,
        t if t.is_dark() => 1.9,
        _ => 1.0,
    };
    let shadow = |alpha: f32, dy: f32, blur: f32| {
        let a = libm::roundf(alpha * strength).min(255.0) as u8;
        Shadow::new(Color::rgba(4, 8, 14, a), 0.0, dy, blur, 0.0)
    };
    Shadows {
        window: shadow(72.0, 10.0, 28.0),
        window_inactive: shadow(40.0, 4.0, 14.0),
        popup: shadow(58.0, 4.0, 14.0),
        dialog: shadow(86.0, 14.0, 36.0),
    }
}

fn terminal(id: ThemeId, c: &Colors) -> TerminalColors {
    let table = match id {
        ThemeId::HighContrast => &palette::TERMINAL_HIGH,
        t if t.is_dark() => &palette::TERMINAL_DARK,
        _ => &palette::TERMINAL_LIGHT,
    };
    let background = c.surface;
    let mut ansi = table.map(hex);
    for (index, color) in ansi.iter_mut().enumerate() {
        // On a dark background black is meant to be invisible as text.
        if id.is_dark() && index == 0 {
            *color = c.surface3.mix(c.line_strong, 0.4);
            continue;
        }
        let min = match index {
            8 => 3.0,
            7 if !id.is_dark() => 4.5,
            15 if !id.is_dark() => 3.0,
            _ => 4.5,
        };
        *color = readable_on(*color, &[background], min);
    }
    TerminalColors {
        foreground: c.text,
        background,
        cursor: c.accent,
        cursor_text: c.on_accent,
        selection: c.text_selection,
        ansi,
    }
}

fn syntax(id: ThemeId, c: &Colors) -> SyntaxColors {
    let dark = id.is_dark();
    let body = if id == ThemeId::HighContrast {
        7.0
    } else {
        4.5
    };
    // Readable on the editor and the current line, and still legible while
    // selected.
    let fit = |color: Color, min: f32| {
        let color = readable_on(color, &[c.surface, c.surface2], min);
        readable_on(color, &[c.text_selection], 3.0)
    };
    let pick = |light: u32, on_dark: u32| fit(hex(if dark { on_dark } else { light }), body);
    SyntaxColors {
        text: c.text,
        keyword: pick(0x813C8E, 0xD0A0E0),
        string: pick(0x1D7239, 0x8FD19E),
        number: pick(0xA8481F, 0xEFA27C),
        comment: fit(c.text2.mix(c.text3, 0.6), 4.5),
        function: pick(0x1F5AA0, 0x86B8F5),
        type_name: pick(0x0A6670, 0x6FD0C8),
        constant: pick(0x835300, 0xE5BC66),
        attribute: pick(0x6A5A00, 0xCDC27A),
        punctuation: fit(c.text2, 4.5),
        heading: pick(0x0B5F4A, 0x5FD3AC),
        invalid: fit(c.danger_text, 4.5),
    }
}

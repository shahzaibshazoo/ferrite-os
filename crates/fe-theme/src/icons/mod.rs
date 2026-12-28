//! Line icons.
//!
//! Icons are paths on a 24 pixel grid with 1.75 pixel strokes and round ends.
//! When drawn small, straight edges are moved onto the pixel grid so that
//! lines stay crisp at 16, 20 and 24 pixels and at fractional display scales.

mod data;
pub(crate) mod hint;

use data::{ALIASES, Entry, ICONS};
use fe_gfx::{Canvas, Color, FillRule, Path, RectF, Stroke};

/// The side of the design grid.
const GRID: f32 = 24.0;
/// Icons are never drawn larger than this many pixels.
const MAX_SIDE: f32 = 4096.0;
/// Above this many pixels nothing needs snapping.
const HINT_LIMIT: f32 = 72.0;

fn find(name: &str) -> Option<&'static Entry> {
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name, |(_, real)| real);
    ICONS.iter().find(|e| e.name == name)
}

/// True when [`draw_icon`] knows the name.
pub fn has_icon(name: &str) -> bool {
    find(name).is_some()
}

/// The names of all icons, without aliases.
pub fn icon_names() -> impl ExactSizeIterator<Item = &'static str> {
    ICONS.iter().map(|e| e.name)
}

/// The width of the strokes of an icon drawn `side` pixels large. Small icons
/// get slightly heavier lines than the grid says, or they would fade.
fn stroke_width(side: f32) -> f32 {
    (side * 1.75 / GRID).max((side / 12.0).min(1.25))
}

/// Draws an icon in one colour, as large as fits in the middle of `rect`.
///
/// The usual sizes are 16, 20 and 24 logical pixels. Returns false for a name
/// that no icon has and draws a plain placeholder, so that the mistake shows
/// and the button does not look empty.
pub fn draw_icon(
    canvas: &mut Canvas<'_>,
    name: &str,
    rect: impl Into<RectF>,
    color: Color,
) -> bool {
    let entry = find(name);
    let known = entry.is_some();
    let (stroke, fill) = match entry {
        Some(e) => (e.stroke, e.fill),
        None => (
            "M6 4h12a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2z",
            "M10 12a2 2 0 1 0 4 0a2 2 0 1 0-4 0z",
        ),
    };

    let rect: RectF = rect.into();
    let scale = canvas.scale_factor();
    let Some(side) = crate::pixel_side(rect, scale, 1.0, MAX_SIDE) else {
        return known;
    };
    // The square the icon covers, starting on a whole pixel.
    let centre = canvas.to_device(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    let left = libm::floorf(centre.x - side * 0.5 + 0.5);
    let top = libm::floorf(centre.y - side * 0.5 + 0.5);
    let width = stroke_width(side);

    // The path data is constant and checked by a test, so errors cannot occur.
    let stroke = Path::from_svg(stroke).unwrap_or_default();
    let fill = Path::from_svg(fill).unwrap_or_default();

    let guide = if stroke.is_empty() { &fill } else { &stroke };
    let placement = if side <= HINT_LIMIT {
        hint::Placement::snapped(guide, left, top, side / GRID, width, GRID)
    } else {
        hint::Placement::plain(left, top, side / GRID)
    };
    // The placement gives surface pixels, the canvas wants logical units.
    let origin = canvas.to_device(0.0, 0.0);
    let to_logical = |path: &Path| {
        placement.apply(path, |x, y| {
            ((x - origin.x) / scale, (y - origin.y) / scale)
        })
    };

    if !fill.is_empty() {
        canvas.fill_path(&to_logical(&fill), FillRule::NonZero, color);
    }
    if !stroke.is_empty() {
        canvas.stroke_path(&to_logical(&stroke), &Stroke::round(width / scale), color);
    }
    known
}

/// The icon that stands for a file in a list, chosen from its name.
pub fn icon_for_file(name: &str, is_directory: bool) -> &'static str {
    if is_directory {
        return "folder";
    }
    let extension = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext,
        _ => return "file",
    };
    const KINDS: &[(&str, &[&str])] = &[
        ("file-text", &["txt", "md", "log", "csv", "readme"]),
        (
            "file-code",
            &[
                "rs", "s", "asm", "c", "h", "py", "js", "ts", "json", "toml", "yaml", "yml",
                "html", "css", "xml", "sh",
            ],
        ),
        (
            "file-image",
            &[
                "png", "jpg", "jpeg", "gif", "bmp", "qoi", "ppm", "pgm", "pbm", "pnm",
            ],
        ),
        ("file-audio", &["wav", "mp3", "flac", "ogg"]),
        ("file-video", &["mp4", "mkv", "avi", "webm", "mov"]),
        (
            "file-archive",
            &["zip", "tar", "gz", "xz", "bz2", "zst", "7z", "img"],
        ),
        ("file-pdf", &["pdf"]),
        ("file-program", &["elf", "bin"]),
        ("file-config", &["conf", "cfg", "ini"]),
        ("file-font", &["ttf", "otf"]),
    ];
    KINDS
        .iter()
        .find(|(_, list)| list.iter().any(|e| e.eq_ignore_ascii_case(extension)))
        .map_or("file", |(icon, _)| icon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_path_data_parses_and_stays_on_the_grid() {
        for e in ICONS {
            assert!(
                !(e.stroke.is_empty() && e.fill.is_empty()),
                "{} is blank",
                e.name
            );
            for data in [e.stroke, e.fill] {
                let path = Path::from_svg(data).unwrap_or_else(|err| panic!("{}: {err}", e.name));
                if let Some(b) = path.bounds() {
                    assert!(
                        b.x >= 2.0 && b.y >= 2.0 && b.right() <= 22.0 && b.bottom() <= 22.0,
                        "{} leaves the live area: {b:?}",
                        e.name
                    );
                }
            }
        }
    }

    #[test]
    fn names_are_unique_and_aliases_point_somewhere() {
        for (i, e) in ICONS.iter().enumerate() {
            assert!(
                ICONS[i + 1..].iter().all(|o| o.name != e.name),
                "{} twice",
                e.name
            );
        }
        for (alias, real) in ALIASES {
            assert!(ICONS.iter().any(|e| e.name == *real), "{alias} -> {real}");
            assert!(ICONS.iter().all(|e| e.name != *alias), "{alias} hidden");
        }
        assert!(ICONS.len() >= 90);
    }

    #[test]
    fn files_get_fitting_icons() {
        assert_eq!(icon_for_file("notes.TXT", false), "file-text");
        assert_eq!(icon_for_file("photo.jpeg", false), "file-image");
        assert_eq!(icon_for_file(".profile", false), "file");
        assert_eq!(icon_for_file("Makefile", false), "file");
        assert_eq!(icon_for_file("src.rs", true), "folder");
        for name in [
            "a.conf", "a.ttf", "a.zip", "a.pdf", "a.elf", "a.mp4", "a.wav", "a.rs",
        ] {
            assert!(has_icon(icon_for_file(name, false)), "{name}");
        }
    }
}

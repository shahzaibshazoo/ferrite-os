//! Operating system commands: title, colours, working directory, hyperlinks
//! and the clipboard.

use crate::palette::Rgb;
use crate::terminal::{Event, Terminal};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Longest window title, in characters.
const MAX_TITLE: usize = 1024;
/// Longest working directory that is remembered, in bytes.
const MAX_CWD: usize = 4096;

impl Terminal {
    pub(crate) fn osc(&mut self, data: &str, bell: bool) {
        let (code, rest) = data.split_once(';').unwrap_or((data, ""));
        let Ok(code) = code.parse::<u16>() else {
            return;
        };
        match code {
            0 | 2 => {
                self.title = rest
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_TITLE)
                    .collect();
                self.event(Event::Title(self.title.clone()));
            }
            4 => self.indexed_colors(rest, bell),
            7 => {
                if let Some(path) = file_path(rest) {
                    self.event(Event::WorkingDirectory(path.clone()));
                    self.cwd = Some(path);
                }
            }
            8 => {
                let Some((params, uri)) = rest.split_once(';') else {
                    return;
                };
                let id = params
                    .split(':')
                    .find_map(|kv| kv.strip_prefix("id="))
                    .unwrap_or("");
                self.pen.link = self.links.add(id, uri);
            }
            10..=12 => self.dynamic_colors(code, rest, bell),
            52 => self.clipboard(rest),
            104 => {
                if rest.is_empty() {
                    self.palette.indexed = self.base_palette.indexed;
                } else {
                    for i in rest.split(';').filter_map(|s| s.parse::<u8>().ok()) {
                        self.palette.indexed[usize::from(i)] =
                            self.base_palette.indexed[usize::from(i)];
                    }
                }
                self.colors_changed();
            }
            110..=112 => {
                let base = self.base_palette.clone();
                match code {
                    110 => self.palette.foreground = base.foreground,
                    111 => self.palette.background = base.background,
                    _ => self.palette.cursor = base.cursor,
                }
                self.colors_changed();
            }
            _ => {}
        }
    }

    fn colors_changed(&mut self) {
        self.damage.mark_all();
        self.event(Event::ColorsChanged);
    }

    /// Answer a colour question, ending the answer the way the question ended.
    fn report_color(&mut self, prefix: &str, c: Rgb, bell: bool) {
        let end = if bell { "\x07" } else { "\x1b\\" };
        let (r, g, b) = (
            u16::from(c.r) * 0x101,
            u16::from(c.g) * 0x101,
            u16::from(c.b) * 0x101,
        );
        self.reply(format!("\x1b]{prefix};rgb:{r:04x}/{g:04x}/{b:04x}{end}").as_bytes());
    }

    /// OSC 4: pairs of colour number and colour or `?`.
    fn indexed_colors(&mut self, rest: &str, bell: bool) {
        let mut parts = rest.split(';');
        let mut changed = false;
        while let (Some(index), Some(spec)) = (parts.next(), parts.next()) {
            let Ok(index) = index.parse::<u8>() else {
                continue;
            };
            if spec == "?" {
                let color = self.palette.indexed[usize::from(index)];
                self.report_color(&format!("4;{index}"), color, bell);
            } else if let Some(color) = Rgb::parse(spec) {
                self.palette.indexed[usize::from(index)] = color;
                changed = true;
            }
        }
        if changed {
            self.colors_changed();
        }
    }

    /// OSC 10, 11 and 12: foreground, background and cursor. Each further
    /// part is for the next number.
    fn dynamic_colors(&mut self, first: u16, rest: &str, bell: bool) {
        let mut changed = false;
        for (code, spec) in (first..=12).zip(rest.split(';')) {
            let slot = match code {
                10 => &mut self.palette.foreground,
                11 => &mut self.palette.background,
                _ => &mut self.palette.cursor,
            };
            if spec == "?" {
                let color = *slot;
                self.report_color(&format!("{code}"), color, bell);
            } else if let Some(color) = Rgb::parse(spec) {
                *slot = color;
                changed = true;
            }
        }
        if changed {
            self.colors_changed();
        }
    }

    /// OSC 52. Programs may only write. Reading would let anything that can
    /// print to the terminal take what the user copied.
    fn clipboard(&mut self, rest: &str) {
        if !self.config.allow_clipboard_write {
            return;
        }
        let Some((targets, data)) = rest.split_once(';') else {
            return;
        };
        let Some(bytes) = base64_decode(data) else {
            return;
        };
        let primary = !targets.is_empty() && !targets.contains('c');
        self.event(Event::ClipboardWrite {
            primary,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let data = s.trim_end_matches('=');
    if data.len() % 4 == 1 || s.len() - data.len() > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() / 4 * 3 + 2);
    let (mut acc, mut bits) = (0u32, 0u8);
    for b in data.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// The path of a `file://host/path` address, with percent escapes decoded.
/// A plain absolute path is accepted too.
fn file_path(uri: &str) -> Option<String> {
    let path = match uri.strip_prefix("file://") {
        Some(rest) => &rest[rest.find('/')?..],
        None => uri,
    };
    if !path.starts_with('/') || path.len() > MAX_CWD {
        return None;
    }
    let mut out = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            out.push(b);
            continue;
        }
        let digit = |b: Option<u8>| char::from(b?).to_digit(16);
        let (hi, lo) = (digit(bytes.next())?, digit(bytes.next())?);
        out.push((hi * 16 + lo) as u8);
    }
    if out.contains(&0) {
        return None;
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64() {
        assert_eq!(base64_decode("").unwrap(), b"");
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode("aGk").unwrap(), b"hi");
        assert_eq!(base64_decode("aGVsbG8gd29ybGQ=").unwrap(), b"hello world");
        assert_eq!(base64_decode("+/8=").unwrap(), [0xFB, 0xFF]);
        for bad in ["a", "a===", "a b=", "?", "abcde"] {
            assert_eq!(base64_decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn paths() {
        assert_eq!(file_path("file://host/a%20b").unwrap(), "/a b");
        assert_eq!(file_path("file:///home/x").unwrap(), "/home/x");
        assert_eq!(file_path("/tmp").unwrap(), "/tmp");
        for bad in ["http://x/y", "file://host", "rel", "/a%2", "/a%zz", "/a%00"] {
            assert_eq!(file_path(bad), None, "{bad}");
        }
    }

    #[test]
    fn colour_words() {
        let c = |r, g, b| Some(Rgb { r, g, b });
        assert_eq!(Rgb::parse("rgb:ff/80/00"), c(255, 128, 0));
        assert_eq!(Rgb::parse("rgb:ffff/8080/0000"), c(255, 128, 0));
        assert_eq!(Rgb::parse("rgb:f/0/8"), c(255, 0, 136));
        assert_eq!(Rgb::parse("#102030"), c(16, 32, 48));
        assert_eq!(Rgb::parse("#123"), c(16, 32, 48));
        assert_eq!(Rgb::parse("#111122223333"), c(0x11, 0x22, 0x33));
        for bad in [
            "",
            "red",
            "#12",
            "#gggggg",
            "rgb:1/2",
            "rgb:1/2/3/4",
            "rgb:12345/0/0",
            "#ééé",
        ] {
            assert_eq!(Rgb::parse(bad), None, "{bad}");
        }
    }
}

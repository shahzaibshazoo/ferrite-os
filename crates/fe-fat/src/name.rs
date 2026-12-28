//! Long and short file names.

use alloc::string::String;
use alloc::vec::Vec;

use fe_abi::fs::NAME_MAX;
use fe_abi::{Errno, Result};

/// UTF-16 units in the longest name.
pub(crate) const MAX_UNITS: usize = 255;

/// Flags in a short entry that show a part of the name in lower case.
pub(crate) const LOWER_BASE: u8 = 0x08;
pub(crate) const LOWER_EXT: u8 = 0x10;

/// Code page 437 from 0x80 to 0xFF, used for bytes in short names.
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";

/// Upper case form used to compare names. Only characters whose two forms
/// map onto each other are folded, so that no two different letters meet.
fn fold_char(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) if u != c => {
            let mut lower = u.to_lowercase();
            if lower.next() == Some(c) && lower.next().is_none() {
                u
            } else {
                c
            }
        }
        _ => c,
    }
}

pub(crate) fn fold(name: &str) -> String {
    name.chars().map(fold_char).collect()
}

/// Checks a name that is about to be created and returns it in UTF-16.
pub(crate) fn validate(name: &str) -> Result<Vec<u16>> {
    if name.len() > NAME_MAX {
        return Err(Errno::ENAMETOOLONG);
    }
    let illegal = |c: char| c < ' ' || "\"*/:<>?\\|".contains(c);
    // A trailing dot or space is dropped by other systems, "." and ".." end in a dot.
    if name.is_empty() || name.ends_with(['.', ' ']) || name.contains(illegal) {
        return Err(Errno::EINVAL);
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() > MAX_UNITS {
        return Err(Errno::ENAMETOOLONG);
    }
    Ok(units)
}

/// Whether a long name read from disk can be shown to callers.
pub(crate) fn presentable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name != "."
        && name != ".."
        && !name.contains(['/', '\0'])
}

/// The checksum that ties long name entries to their short entry.
pub(crate) fn checksum(short: &[u8; 11]) -> u8 {
    short
        .iter()
        .fold(0u8, |sum, &b| sum.rotate_right(1).wrapping_add(b))
}

fn decode_byte(b: u8) -> char {
    match b {
        // Never part of a proper name, shown so that the file can still be reached.
        0..0x20 | b'/' => '_',
        0x20..0x80 => char::from(b),
        _ => CP437.chars().nth(usize::from(b - 0x80)).unwrap_or('_'),
    }
}

/// The text of a volume label field, empty for "no label".
pub(crate) fn label_text(raw: &[u8; 11]) -> String {
    if raw == b"NO NAME    " {
        return String::new();
    }
    let text: String = raw
        .iter()
        .map(|&b| {
            if b < 0x20 {
                '_'
            } else if b == b'/' {
                '/'
            } else {
                decode_byte(b)
            }
        })
        .collect();
    text.trim_end().into()
}

/// The label field for `label`, `None` when it has characters a label cannot hold.
pub(crate) fn label_field(label: &str) -> Option<[u8; 11]> {
    let mut raw = [b' '; 11];
    if label.len() > raw.len() || label.starts_with(' ') {
        return None;
    }
    for (to, c) in raw.iter_mut().zip(label.chars()) {
        *to = if c == ' ' { b' ' } else { short_char(c)? };
    }
    Some(raw)
}

/// The readable form of a short name.
pub(crate) fn short_display(short: &[u8; 11], case: u8) -> String {
    let mut out = String::new();
    let part = |out: &mut String, bytes: &[u8], lower: bool| {
        let len = bytes.iter().rposition(|&b| b != b' ').map_or(0, |i| i + 1);
        for &b in &bytes[..len] {
            let c = decode_byte(b);
            out.push(if lower { c.to_ascii_lowercase() } else { c });
        }
    };
    let mut base = [0; 8];
    base.copy_from_slice(&short[..8]);
    // 0x05 stands for a first byte of 0xE5, which would mean "deleted".
    if base[0] == 0x05 {
        base[0] = 0xE5;
    }
    part(&mut out, &base, case & LOWER_BASE != 0);
    if short[8..] != [b' '; 3] {
        out.push('.');
        part(&mut out, &short[8..], case & LOWER_EXT != 0);
    }
    out
}

/// How a new name is stored.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ShortName {
    pub raw: [u8; 11],
    /// Lower case flags of the short entry.
    pub case: u8,
    pub needs_long: bool,
}

/// Characters a short name may hold, besides letters and digits.
fn short_char(c: char) -> Option<u8> {
    (c.is_ascii_alphanumeric() || "!#$%&'()-@^_`{}~".contains(c))
        .then(|| c.to_ascii_uppercase() as u8)
}

/// Converts a part of a long name. Sets `lossy` when information is lost.
fn convert(part: &str, max: usize, lossy: &mut bool) -> Vec<u8> {
    let mut out = Vec::new();
    for c in part.chars() {
        if c == ' ' || c == '.' {
            *lossy = true;
        } else if out.len() == max {
            *lossy = true;
            break;
        } else if let Some(b) = short_char(c) {
            out.push(b);
        } else {
            *lossy = true;
            out.push(b'_');
        }
    }
    out
}

fn assemble(base: &[u8], ext: &[u8]) -> [u8; 11] {
    let mut raw = [b' '; 11];
    raw[..base.len()].copy_from_slice(base);
    raw[8..8 + ext.len()].copy_from_slice(ext);
    raw
}

/// `Some(true)` for a part in lower case only, `Some(false)` when it has no
/// lower case letter, `None` when it mixes both.
fn case_of(part: &str) -> Option<bool> {
    let lower = part.bytes().any(|b| b.is_ascii_lowercase());
    let upper = part.bytes().any(|b| b.is_ascii_uppercase());
    (!(lower && upper)).then_some(lower)
}

/// Chooses the short name for `name`, which has passed [`validate`].
/// `taken` tells whether a candidate is in use in the directory.
pub(crate) fn generate(name: &str, taken: impl Fn(&[u8; 11]) -> bool) -> Result<ShortName> {
    let trimmed = name.trim_start_matches(['.', ' ']);
    let mut lossy = trimmed.len() != name.len();
    let (stem, suffix) = match trimmed.rsplit_once('.') {
        Some((s, e)) => (s, e),
        None => (trimmed, ""),
    };
    let mut base = convert(stem, 8, &mut lossy);
    let ext = convert(suffix, 3, &mut lossy);
    if base.is_empty() {
        base.push(b'_');
        lossy = true;
    }
    let exact = assemble(&base, &ext);
    if !lossy && !taken(&exact) {
        let (case, needs_long) = match (case_of(stem), case_of(suffix)) {
            (Some(b), Some(e)) => (
                if b { LOWER_BASE } else { 0 } | if e { LOWER_EXT } else { 0 },
                false,
            ),
            _ => (0, true),
        };
        return Ok(ShortName {
            raw: exact,
            case,
            needs_long,
        });
    }
    let numbered = |base: &[u8], n: u32| {
        let mut tail = Vec::new();
        let mut rest = n;
        while rest > 0 {
            tail.push(b'0' + (rest % 10) as u8);
            rest /= 10;
        }
        tail.push(b'~');
        tail.reverse();
        let mut joined = base[..base.len().min(8 - tail.len())].to_vec();
        joined.extend_from_slice(&tail);
        assemble(&joined, &ext)
    };
    // A few plain numbers, then a hash so that many similar names stay fast.
    let hash = name.bytes().fold(0x811Cu32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    let mut hashed = base[..base.len().min(2)].to_vec();
    for shift in [12, 8, 4, 0] {
        hashed.push(b"0123456789ABCDEF"[(hash >> shift) as usize & 15]);
    }
    (1..5)
        .map(|n| numbered(&base, n))
        .chain((1..10).map(|n| numbered(&hashed, n)))
        .chain((5..1_000_000).map(|n| numbered(&base, n)))
        .find(|candidate| !taken(candidate))
        .map(|raw| ShortName {
            raw,
            case: 0,
            needs_long: true,
        })
        .ok_or(Errno::ENOSPC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(name: &str) -> String {
        let s = generate(name, |_| false).unwrap();
        String::from_utf8(s.raw.to_vec()).unwrap()
    }

    #[test]
    fn code_page_is_complete() {
        assert_eq!(CP437.chars().count(), 128);
    }

    #[test]
    fn short_names_follow_the_rules() {
        assert_eq!(short("config.txt"), "CONFIG  TXT");
        assert_eq!(short("start4.elf"), "START4  ELF");
        assert_eq!(short("bcm2711-rpi-4-b.dtb"), "BCM271~1DTB");
        assert_eq!(short(".hidden"), "HIDDEN~1   ");
        assert_eq!(short("a b.c d"), "AB~1    CD ");
        assert_eq!(short("über.text"), "_BER~1  TEX");
        assert_eq!(short("a+b.tar.gz"), "A_BTAR~1GZ ");
    }

    #[test]
    fn case_flags_replace_long_names_only_for_uniform_parts() {
        let s = generate("kernel8.IMG", |_| false).unwrap();
        assert_eq!((s.case, s.needs_long), (LOWER_BASE, false));
        assert_eq!(short_display(&s.raw, s.case), "kernel8.IMG");
        let s = generate("ReadMe.txt", |_| false).unwrap();
        assert!(s.needs_long);
        assert_eq!(&s.raw, b"README  TXT");
    }

    #[test]
    fn taken_names_get_numbers_then_hashes() {
        let mut used = Vec::new();
        for _ in 0..40 {
            let s = generate("long file name.txt", |c| used.contains(c)).unwrap();
            assert!(!used.contains(&s.raw));
            assert!(s.needs_long);
            used.push(s.raw);
        }
        assert_eq!(&used[0], b"LONGFI~1TXT");
        assert_eq!(&used[3], b"LONGFI~4TXT");
        assert_eq!(&used[4][..2], b"LO");
        assert_eq!(&used[4][6..], b"~1TXT");
    }

    #[test]
    fn checksum_matches_a_known_value() {
        // Computed with the algorithm in the FAT specification.
        let mut sum = 0u8;
        for &b in b"README  TXT" {
            sum = ((sum & 1) << 7).wrapping_add(sum >> 1).wrapping_add(b);
        }
        assert_eq!(checksum(b"README  TXT"), sum);
    }

    #[test]
    fn folding_keeps_distinct_letters_apart() {
        assert_eq!(fold("Straße äÖ.TxT"), "STRAßE ÄÖ.TXT");
        assert_ne!(fold("ſ"), fold("s"));
        assert_ne!(fold("ı"), fold("i"));
    }

    #[test]
    fn illegal_names_are_refused() {
        for bad in [
            "", ".", "..", "a.", "a ", "a:b", "a*", "a?", "a\"", "a|b", "a\\b", "a\nb", "<a>",
        ] {
            assert_eq!(validate(bad), Err(Errno::EINVAL), "{bad:?}");
        }
        assert_eq!(validate(&"x".repeat(256)), Err(Errno::ENAMETOOLONG));
        assert_eq!(validate("𝄞 clef").unwrap().len(), 7);
    }
}

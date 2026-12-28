//! Parser for the Extended Display Identification Data of a screen.
//!
//! Sources: VESA E-EDID 1.4 (base block) and CTA-861 (extension block). The
//! data comes from outside, so every offset is checked.

use alloc::vec::Vec;

const BLOCK: usize = 128;
const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
/// Longest list of modes that is kept.
const MAX_MODES: usize = 64;

/// Established timings: byte offset, bit, width, height, refresh, interlaced.
#[rustfmt::skip]
const ESTABLISHED: [(usize, u8, u16, u16, u8, bool); 17] = [
    (35, 7, 720, 400, 70, false), (35, 6, 720, 400, 88, false), (35, 5, 640, 480, 60, false),
    (35, 4, 640, 480, 67, false), (35, 3, 640, 480, 72, false), (35, 2, 640, 480, 75, false),
    (35, 1, 800, 600, 56, false), (35, 0, 800, 600, 60, false), (36, 7, 800, 600, 72, false),
    (36, 6, 800, 600, 75, false), (36, 5, 832, 624, 75, false), (36, 4, 1024, 768, 87, true),
    (36, 3, 1024, 768, 60, false), (36, 2, 1024, 768, 70, false), (36, 1, 1024, 768, 75, false),
    (36, 0, 1280, 1024, 75, false), (37, 7, 1152, 870, 75, false),
];

/// Video identification codes of CTA-861 that screens commonly list.
#[rustfmt::skip]
const VIDEO_CODES: [(u8, u16, u16, u8, bool); 20] = [
    (1, 640, 480, 60, false), (2, 720, 480, 60, false), (3, 720, 480, 60, false),
    (4, 1280, 720, 60, false), (5, 1920, 1080, 60, true), (16, 1920, 1080, 60, false),
    (17, 720, 576, 50, false), (18, 720, 576, 50, false), (19, 1280, 720, 50, false),
    (20, 1920, 1080, 50, true), (31, 1920, 1080, 50, false), (32, 1920, 1080, 24, false),
    (33, 1920, 1080, 25, false), (34, 1920, 1080, 30, false), (63, 1920, 1080, 120, false),
    (93, 3840, 2160, 24, false), (94, 3840, 2160, 25, false), (95, 3840, 2160, 30, false),
    (96, 3840, 2160, 50, false), (97, 3840, 2160, 60, false),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Why data is not an EDID.
pub enum EdidError {
    TooShort,
    BadHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// A mode the screen says it can show.
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub interlaced: bool,
}

/// A detailed timing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    pub width: u32,
    /// Lines of a whole frame, also when interlaced.
    pub height: u32,
    /// Refresh rate in thousandths of a hertz (field rate when interlaced).
    pub refresh_millihz: u32,
    pub pixel_clock_khz: u32,
    pub interlaced: bool,
    pub width_mm: u32,
    pub height_mm: u32,
}

#[derive(Clone, Debug)]
/// What a screen says about itself.
pub struct Edid {
    /// Three letter vendor code.
    pub manufacturer: [u8; 3],
    pub product: u16,
    pub serial: u32,
    pub year: u16,
    pub version: (u8, u8),
    pub digital: bool,
    /// Size of the picture, 0 when unknown.
    pub width_mm: u32,
    pub height_mm: u32,
    /// The first detailed timing, the native mode of a flat panel.
    pub preferred: Option<Timing>,
    /// Every mode found, without duplicates, largest first.
    pub modes: Vec<Mode>,
    /// False when a block has a wrong checksum. Its data is still used.
    pub checksum_ok: bool,
    name: [u8; 13],
    name_len: usize,
}

fn checksum_ok(block: &[u8]) -> bool {
    block.iter().fold(0u8, |a, &b| a.wrapping_add(b)) == 0
}

fn timing(d: &[u8]) -> Option<Timing> {
    let d: &[u8; 18] = d.try_into().ok()?;
    let clock = u32::from(u16::from_le_bytes([d[0], d[1]])) * 10;
    let high = |byte: u8, shift: u8| u32::from((byte >> shift) & 0x0F) << 8;
    let h_active = u32::from(d[2]) | high(d[4], 4);
    let h_blank = u32::from(d[3]) | high(d[4], 0);
    let v_active = u32::from(d[5]) | high(d[7], 4);
    let v_blank = u32::from(d[6]) | high(d[7], 0);
    if clock == 0 || h_active == 0 || v_active == 0 {
        return None;
    }
    let total = u64::from(h_active + h_blank) * u64::from(v_active + v_blank);
    let refresh = u64::from(clock) * 1_000_000 / total;
    let interlaced = d[17] & 0x80 != 0;
    Some(Timing {
        width: h_active,
        height: if interlaced { v_active * 2 } else { v_active },
        refresh_millihz: u32::try_from(refresh).unwrap_or(u32::MAX),
        pixel_clock_khz: clock,
        interlaced,
        width_mm: u32::from(d[12]) | high(d[14], 4),
        height_mm: u32::from(d[13]) | high(d[14], 0),
    })
}

fn add(modes: &mut Vec<Mode>, width: u32, height: u32, refresh_hz: u32, interlaced: bool) {
    let mode = Mode {
        width,
        height,
        refresh_hz,
        interlaced,
    };
    if modes.len() < MAX_MODES && !modes.contains(&mode) {
        modes.push(mode);
    }
}

fn add_timing(modes: &mut Vec<Mode>, t: &Timing) {
    let hz = (t.refresh_millihz.saturating_add(500)) / 1000;
    add(modes, t.width, t.height, hz, t.interlaced);
}

/// A CTA-861 extension: a list of video codes and more detailed timings.
fn cta_block(block: &[u8], modes: &mut Vec<Mode>) {
    let (Some(&revision), Some(&dtd)) = (block.get(1), block.get(2)) else {
        return;
    };
    let dtd = usize::from(dtd);
    // The last byte of a block is the checksum.
    if !(4..BLOCK).contains(&dtd) {
        return;
    }
    let mut at = 4;
    while revision >= 3 && at < dtd {
        let Some(&head) = block.get(at) else { break };
        let len = usize::from(head & 0x1F);
        let end = at + 1 + len;
        if end > dtd {
            break;
        }
        if head >> 5 == 2 {
            for &svd in block.get(at + 1..end).unwrap_or(&[]) {
                // Codes 129 to 192 are codes 1 to 64 marked as native.
                let code = if (129..=192).contains(&svd) {
                    svd & 0x7F
                } else {
                    svd
                };
                if let Some(&(_, w, h, hz, i)) = VIDEO_CODES.iter().find(|c| c.0 == code) {
                    add(modes, w.into(), h.into(), hz.into(), i);
                }
            }
        }
        at = end;
    }
    let mut at = dtd;
    while at + 18 < BLOCK {
        match block.get(at..at + 18).and_then(timing) {
            Some(t) => add_timing(modes, &t),
            None => break,
        }
        at += 18;
    }
}

impl Edid {
    /// Parses the base block and any extension blocks that follow it.
    pub fn parse(data: &[u8]) -> Result<Edid, EdidError> {
        let base: &[u8; BLOCK] = data
            .get(..BLOCK)
            .and_then(|b| b.try_into().ok())
            .ok_or(EdidError::TooShort)?;
        if base[..8] != HEADER {
            return Err(EdidError::BadHeader);
        }
        let id = u16::from_be_bytes([base[8], base[9]]);
        let letter = |shift: u16| {
            let v = ((id >> shift) & 0x1F) as u8;
            if (1..=26).contains(&v) {
                b'A' + v - 1
            } else {
                b'?'
            }
        };
        let mut edid = Edid {
            manufacturer: [letter(10), letter(5), letter(0)],
            product: u16::from_le_bytes([base[10], base[11]]),
            serial: u32::from_le_bytes([base[12], base[13], base[14], base[15]]),
            year: 1990 + u16::from(base[17]),
            version: (base[18], base[19]),
            digital: base[20] & 0x80 != 0,
            width_mm: u32::from(base[21]) * 10,
            height_mm: u32::from(base[22]) * 10,
            preferred: None,
            modes: Vec::new(),
            checksum_ok: checksum_ok(base),
            name: [0; 13],
            name_len: 0,
        };

        for &(byte, bit, w, h, hz, i) in &ESTABLISHED {
            if base[byte] & (1 << bit) != 0 {
                add(&mut edid.modes, w.into(), h.into(), hz.into(), i);
            }
        }
        for &[first, second] in base[38..54].as_chunks::<2>().0 {
            // 01 01 marks an unused entry, 00 is reserved.
            if first == 0 || (first, second) == (1, 1) {
                continue;
            }
            let width = (u32::from(first) + 31) * 8;
            let height = match second >> 6 {
                // Before EDID 1.3 this meant square.
                0 if edid.version < (1, 3) => width,
                0 => width * 10 / 16,
                1 => width * 3 / 4,
                2 => width * 4 / 5,
                _ => width * 9 / 16,
            };
            let hz = u32::from(second & 0x3F) + 60;
            add(&mut edid.modes, width, height, hz, false);
        }
        for d in base[54..126].as_chunks::<18>().0 {
            if d[0] != 0 || d[1] != 0 {
                if let Some(t) = timing(d) {
                    add_timing(&mut edid.modes, &t);
                    edid.preferred.get_or_insert(t);
                }
            } else if d[3] == 0xFC {
                // Monitor name: up to 13 characters, ended by a line feed.
                let mut n = 0;
                for &c in d[5..18].iter().take_while(|&&c| c != 0x0A && c != 0) {
                    edid.name[n] = if (0x20..0x7F).contains(&c) { c } else { b'?' };
                    n += 1;
                }
                while n > 0 && edid.name[n - 1] == b' ' {
                    n -= 1;
                }
                edid.name_len = n;
            }
        }
        if let Some(t) = edid.preferred
            && t.width_mm != 0
            && t.height_mm != 0
        {
            edid.width_mm = t.width_mm;
            edid.height_mm = t.height_mm;
        }

        let extensions = data[BLOCK..].as_chunks::<BLOCK>().0;
        for block in extensions.iter().take(usize::from(base[126])) {
            edid.checksum_ok &= checksum_ok(block);
            if block[0] == 0x02 {
                cta_block(block, &mut edid.modes);
            }
        }
        edid.modes.sort_unstable_by_key(|m| {
            core::cmp::Reverse((
                u64::from(m.width) * u64::from(m.height),
                m.width,
                m.refresh_hz,
                !m.interlaced,
            ))
        });
        Ok(edid)
    }

    /// Name of the screen, empty when it gives none.
    pub fn name(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("")
    }
}

//! Report descriptor parser. HID 1.11 section 6.2.2.
//!
//! The descriptor comes from a device, so depth, sizes and counts are all limited.

use alloc::vec::Vec;

/// Longest report descriptor that is read and parsed.
pub const MAX_DESCRIPTOR: usize = 4096;
/// Longest report in bits. Larger ones are refused.
const MAX_REPORT_BITS: u32 = 8 * 1024;
const MAX_FIELDS: usize = 256;
const MAX_DEPTH: usize = 16;
const MAX_STACK: usize = 8;
const MAX_USAGES: usize = 256;
const MAX_REPORT_COUNT: u32 = 4096;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ParseError {
    /// Longer than [`MAX_DESCRIPTOR`].
    TooLong,
    /// Collections or saved states nested too deeply.
    TooDeep,
    /// Too many fields, or a report that is too long.
    TooBig,
}

/// One main item that carries data.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Field {
    /// 0 when the device does not use report numbers.
    pub report_id: u8,
    /// Position after the report number byte.
    pub bit_offset: u32,
    /// 1 to 32.
    pub bit_size: u8,
    pub count: u16,
    pub logical_min: i32,
    pub logical_max: i32,
    /// One control per element. Otherwise each element names a control (an array).
    pub variable: bool,
    pub relative: bool,
    /// Ranges of usages, page in the upper 16 bits.
    pub usages: Vec<(u32, u32)>,
    /// Usage of the enclosing application collection.
    pub application: u32,
    /// Number of the enclosing finger collection, for touch devices.
    pub finger: Option<u8>,
}

impl Field {
    /// Usage of element `index` of a variable field. The last usage repeats (6.2.2.8).
    pub fn usage_at(&self, index: u32) -> Option<u32> {
        self.usage_nth(index)
            .or_else(|| self.usages.last().map(|&(_, hi)| hi))
    }

    /// Usage number `index` of an array field, `None` past the end of the list.
    pub fn usage_nth(&self, mut index: u32) -> Option<u32> {
        for &(lo, hi) in &self.usages {
            let n = hi - lo;
            if index <= n {
                return Some(lo + index);
            }
            index -= n + 1;
        }
        None
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ReportDescriptor {
    pub inputs: Vec<Field>,
    pub outputs: Vec<Field>,
    pub has_report_ids: bool,
    input_bits: Vec<(u8, u32)>,
    output_bits: Vec<(u8, u32)>,
}

impl ReportDescriptor {
    fn bytes(&self, bits: u32) -> usize {
        bits.div_ceil(8) as usize + usize::from(self.has_report_ids)
    }

    /// Length of the longest input report on the wire.
    pub fn max_input_bytes(&self) -> usize {
        let bits = self.input_bits.iter().map(|x| x.1).max().unwrap_or(0);
        self.bytes(bits)
    }

    /// Length of output report `id` on the wire.
    pub fn output_bytes(&self, id: u8) -> usize {
        let bits = self
            .output_bits
            .iter()
            .find(|x| x.0 == id)
            .map_or(0, |x| x.1);
        self.bytes(bits)
    }
}

#[derive(Clone, Copy, Default)]
struct Globals {
    page: u16,
    logical_min: i32,
    logical_max: i32,
    logical_max_unsigned: u32,
    size: u32,
    count: u32,
    id: u8,
}

#[derive(Default)]
struct Locals {
    /// Usage, and whether it brought its own page.
    ranges: Vec<(u32, u32, bool)>,
    min: Option<(u32, bool)>,
    delimiter: bool,
    delimiter_taken: bool,
}

impl Locals {
    fn add(&mut self, lo: u32, hi: u32, extended: bool) {
        if self.delimiter {
            // Only the first of a set of alternative usages counts.
            if self.delimiter_taken {
                return;
            }
            self.delimiter_taken = true;
        }
        if self.ranges.len() < MAX_USAGES && hi >= lo && hi - lo <= 0xFFFF {
            self.ranges.push((lo, hi, extended));
        }
    }

    /// Short usages take the page that is current at the main item.
    fn resolve(&self, page: u16) -> Vec<(u32, u32)> {
        let p = (page as u32) << 16;
        self.ranges
            .iter()
            .map(|&(lo, hi, ext)| if ext { (lo, hi) } else { (p | lo, p | hi) })
            .collect()
    }
}

#[derive(Clone, Copy)]
struct Collection {
    application: u32,
    finger: Option<u8>,
}

const FINGER: u32 = 0x000D_0022;

pub fn parse(d: &[u8]) -> Result<ReportDescriptor, ParseError> {
    if d.len() > MAX_DESCRIPTOR {
        return Err(ParseError::TooLong);
    }
    let mut out = ReportDescriptor::default();
    let mut g = Globals::default();
    let mut l = Locals::default();
    let mut saved: Vec<Globals> = Vec::new();
    let mut open: Vec<Collection> = Vec::new();
    let mut fingers = 0u8;
    let mut at = 0;
    while at < d.len() {
        let prefix = d[at];
        at += 1;
        if prefix == 0xFE {
            // Long item: size, tag, data. None are defined, skip it.
            let Some(&n) = d.get(at) else { break };
            at += 2 + n as usize;
            continue;
        }
        let size = match prefix & 3 {
            3 => 4,
            n => n as usize,
        };
        let Some(bytes) = d.get(at..at + size) else {
            break;
        };
        at += size;
        let mut raw = [0u8; 4];
        raw[..size].copy_from_slice(bytes);
        let value = u32::from_le_bytes(raw);
        let signed = match size {
            1 => value as u8 as i8 as i32,
            2 => value as u16 as i16 as i32,
            _ => value as i32,
        };
        match (prefix >> 2 & 3, prefix >> 4) {
            // Main items.
            (0, tag @ (8 | 9 | 11)) => {
                if tag != 11 {
                    let app = open.last().map_or(0, |c| c.application);
                    let finger = open.last().and_then(|c| c.finger);
                    add_field(&mut out, &g, &l, tag == 9, value, app, finger)?;
                }
                l = Locals::default();
            }
            (0, 10) => {
                if open.len() >= MAX_DEPTH {
                    return Err(ParseError::TooDeep);
                }
                let usage = l.resolve(g.page).first().map_or(0, |u| u.0);
                let mut c = open.last().copied().unwrap_or(Collection {
                    application: 0,
                    finger: None,
                });
                if value == 1 {
                    c.application = usage;
                }
                if usage == FINGER && value != 1 && fingers < u8::MAX {
                    c.finger = Some(fingers);
                    fingers += 1;
                }
                open.push(c);
                l = Locals::default();
            }
            (0, 12) => {
                open.pop();
                l = Locals::default();
            }
            // Global items.
            (1, 0) => g.page = value as u16,
            (1, 1) => g.logical_min = signed,
            (1, 2) => {
                g.logical_max = signed;
                g.logical_max_unsigned = value;
            }
            (1, 7) => g.size = value,
            (1, 8) => {
                // Report number 0 is reserved.
                if value != 0 && value <= 255 {
                    g.id = value as u8;
                    out.has_report_ids = true;
                }
            }
            (1, 9) => g.count = value,
            (1, 10) => {
                if saved.len() >= MAX_STACK {
                    return Err(ParseError::TooDeep);
                }
                saved.push(g);
            }
            (1, 11) => {
                if let Some(s) = saved.pop() {
                    g = s;
                }
            }
            // Local items.
            (2, 0) => l.add(value, value, size == 4),
            (2, 1) => l.min = Some((value, size == 4)),
            (2, 2) => {
                if let Some((lo, ext)) = l.min.take() {
                    l.add(lo, value, ext || size == 4);
                }
            }
            (2, 10) => {
                l.delimiter = value == 1;
                l.delimiter_taken = false;
            }
            _ => {}
        }
    }
    Ok(out)
}

fn add_field(
    out: &mut ReportDescriptor,
    g: &Globals,
    l: &Locals,
    output: bool,
    flags: u32,
    application: u32,
    finger: Option<u8>,
) -> Result<(), ParseError> {
    if g.count == 0 || g.size == 0 {
        return Ok(());
    }
    if g.count > MAX_REPORT_COUNT || g.size > MAX_REPORT_BITS {
        return Err(ParseError::TooBig);
    }
    let bits = if output {
        &mut out.output_bits
    } else {
        &mut out.input_bits
    };
    let index = match bits.iter().position(|x| x.0 == g.id) {
        Some(i) => i,
        None => {
            bits.push((g.id, 0));
            bits.len() - 1
        }
    };
    let offset = bits[index].1;
    let end = offset + g.count * g.size;
    if end > MAX_REPORT_BITS {
        return Err(ParseError::TooBig);
    }
    bits[index].1 = end;
    // Constant fields are padding. Fields wider than 32 bits carry nothing we use.
    if flags & 1 != 0 || g.size > 32 || l.ranges.is_empty() {
        return Ok(());
    }
    // Some devices write an unsigned maximum such as 0xFF in one byte.
    let logical_max = if g.logical_min >= 0 && g.logical_max < g.logical_min {
        g.logical_max_unsigned.min(i32::MAX as u32) as i32
    } else {
        g.logical_max
    };
    let fields = if output {
        &mut out.outputs
    } else {
        &mut out.inputs
    };
    if fields.len() >= MAX_FIELDS {
        return Err(ParseError::TooBig);
    }
    fields.push(Field {
        report_id: g.id,
        bit_offset: offset,
        bit_size: g.size as u8,
        count: g.count as u16,
        logical_min: g.logical_min,
        logical_max,
        variable: flags & 2 != 0,
        relative: flags & 4 != 0,
        usages: l.resolve(g.page),
        application,
        finger,
    });
    Ok(())
}

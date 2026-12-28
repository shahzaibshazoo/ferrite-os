//! The "quite OK image" format, a fast lossless format.

use crate::error::{Error, Result};
use crate::image::{Image, premultiply, unpremultiply};
use crate::limits::{Budget, Limits, try_extend};
use crate::util::Reader;
use alloc::vec::Vec;

const END: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];

const INDEX: u8 = 0x00;
const DIFF: u8 = 0x40;
const LUMA: u8 = 0x80;
const RUN: u8 = 0xC0;
const RGB: u8 = 0xFE;
const RGBA: u8 = 0xFF;

fn slot(p: [u8; 4]) -> usize {
    let [r, g, b, a] = p.map(usize::from);
    (r * 3 + g * 5 + b * 7 + a * 11) % 64
}

fn read_header(r: &mut Reader) -> Result<(u32, u32)> {
    let cut = Error::Truncated;
    if r.array::<4>() != Some(*b"qoif") {
        return Err(cut);
    }
    let width = r.u32_be().ok_or(cut)?;
    let height = r.u32_be().ok_or(cut)?;
    let [channels, space] = r.array().ok_or(cut)?;
    if !matches!(channels, 3 | 4) || space > 1 {
        return Err(Error::Damaged("header"));
    }
    Ok((width, height))
}

pub(crate) fn probe(data: &[u8]) -> Result<(u32, u32)> {
    read_header(&mut Reader::new(data))
}

pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<(Image, bool)> {
    let mut r = Reader::new(data);
    let (width, height) = read_header(&mut r)?;
    limits.check_size(width, height)?;
    let mut image = Image::alloc(width, height, &mut Budget::new(limits))?;

    let mut seen = [[0u8; 4]; 64];
    let mut p = [0, 0, 0, 255];
    let mut at = 0;
    while at < image.pixels.len() {
        let Some(op) = r.u8() else {
            break;
        };
        let mut run = 1;
        match op {
            RGB => {
                let Some([red, green, blue]) = r.array() else {
                    break;
                };
                p = [red, green, blue, p[3]];
            }
            RGBA => {
                let Some(all) = r.array() else {
                    break;
                };
                p = all;
            }
            _ => match op & 0xC0 {
                INDEX => p = seen[usize::from(op & 63)],
                DIFF => {
                    for (c, shift) in p.iter_mut().zip([4, 2, 0]) {
                        *c = c.wrapping_add((op >> shift & 3).wrapping_sub(2));
                    }
                }
                LUMA => {
                    let Some(second) = r.u8() else {
                        break;
                    };
                    let green = (op & 63).wrapping_sub(32);
                    let red = green.wrapping_add(second >> 4).wrapping_sub(8);
                    let blue = green.wrapping_add(second & 15).wrapping_sub(8);
                    for (c, d) in p.iter_mut().zip([red, green, blue]) {
                        *c = c.wrapping_add(d);
                    }
                }
                _ => run = usize::from(op & 63) + 1,
            },
        }
        seen[slot(p)] = p;
        let Some(out) = image.pixels.get_mut(at..at + run) else {
            return Err(Error::Damaged("run past the end"));
        };
        out.fill(premultiply(p[0], p[1], p[2], p[3]));
        at += run;
    }
    if at == 0 {
        return Err(Error::Truncated);
    }
    let complete = at == image.pixels.len();
    let tail = r.rest();
    let tail = &tail[..tail.len().min(END.len())];
    if complete && tail != &END[..tail.len()] {
        return Err(Error::Damaged("end marker"));
    }
    Ok((image, !complete || tail.len() < END.len()))
}

/// Encodes an image as QOI, with an alpha channel only if the image needs one.
pub fn encode_qoi(image: &Image) -> Result<Vec<u8>> {
    image.check()?;
    let channels = if image.is_opaque() { 3 } else { 4 };
    let mut out = Vec::new();
    try_extend(&mut out, b"qoif")?;
    try_extend(&mut out, &image.width.to_be_bytes())?;
    try_extend(&mut out, &image.height.to_be_bytes())?;
    try_extend(&mut out, &[channels, 0])?;

    let mut seen = [[0u8; 4]; 64];
    let mut prev = [0, 0, 0, 255];
    let mut run = 0u8;
    for &pixel in &image.pixels {
        // One pixel emits at most a run and five bytes.
        out.try_reserve(16).map_err(|_| Error::OutOfMemory)?;
        let p = unpremultiply(pixel);
        if p == prev {
            run += 1;
            if run == 62 {
                out.push(RUN | (run - 1));
                run = 0;
            }
            continue;
        }
        if run > 0 {
            out.push(RUN | (run - 1));
            run = 0;
        }
        let at = slot(p);
        if seen[at] == p {
            out.push(INDEX | at as u8);
        } else {
            seen[at] = p;
            let [dr, dg, db] = [0, 1, 2].map(|i| p[i].wrapping_sub(prev[i]) as i8);
            let (rg, bg) = (dr.wrapping_sub(dg), db.wrapping_sub(dg));
            if p[3] != prev[3] {
                out.extend_from_slice(&[RGBA, p[0], p[1], p[2], p[3]]);
            } else if [dr, dg, db].iter().all(|d| (-2..=1).contains(d)) {
                out.push(DIFF | ((dr + 2) as u8) << 4 | ((dg + 2) as u8) << 2 | (db + 2) as u8);
            } else if (-32..=31).contains(&dg) && (-8..=7).contains(&rg) && (-8..=7).contains(&bg) {
                out.extend_from_slice(&[
                    LUMA | (dg + 32) as u8,
                    ((rg + 8) as u8) << 4 | (bg + 8) as u8,
                ]);
            } else {
                out.extend_from_slice(&[RGB, p[0], p[1], p[2]]);
            }
        }
        prev = p;
    }
    if run > 0 {
        try_extend(&mut out, &[RUN | (run - 1)])?;
    }
    try_extend(&mut out, &END)?;
    Ok(out)
}

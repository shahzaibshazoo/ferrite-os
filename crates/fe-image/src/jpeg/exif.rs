//! The one thing we need from EXIF data: the orientation of the picture.

use crate::util::Reader;

/// Orientation 1 to 8 from the contents of an APP1 segment, `None` when the
/// segment says nothing about it.
pub(super) fn orientation(segment: &[u8]) -> Option<u8> {
    let tiff = segment.strip_prefix(b"Exif\0\0")?;
    let big = match tiff.get(..2)? {
        b"MM" => true,
        b"II" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let mut r = Reader::new(tiff.get(at..)?);
        if big { r.u16_be() } else { r.u16_le() }
    };
    let u32_at = |at: usize| -> Option<u32> {
        let mut r = Reader::new(tiff.get(at..)?);
        if big { r.u32_be() } else { r.u32_le() }
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = usize::try_from(u32_at(4)?).ok()?;
    for i in 0..usize::from(u16_at(ifd)?) {
        let entry = ifd.checked_add(2 + i * 12)?;
        if u16_at(entry)? == 0x0112 {
            let value = match u16_at(entry + 2)? {
                3 => u32::from(u16_at(entry + 8)?),
                4 => u32_at(entry + 8)?,
                _ => return None,
            };
            return (1..=8).contains(&value).then_some(value as u8);
        }
    }
    None
}

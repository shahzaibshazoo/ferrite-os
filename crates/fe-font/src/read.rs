//! Bounds checked big endian reading.
//!
//! Every byte of a font file is untrusted, so all access goes through [`Data`]
//! and returns `None` instead of going out of range.

/// A window into font data.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Data<'a>(pub(crate) &'a [u8]);

impl<'a> Data<'a> {
    pub(crate) fn len(self) -> usize {
        self.0.len()
    }

    /// `len` bytes starting at `off`.
    pub(crate) fn slice(self, off: usize, len: usize) -> Option<Data<'a>> {
        self.0.get(off..off.checked_add(len)?).map(Data)
    }

    /// Everything from `off` to the end.
    pub(crate) fn from(self, off: usize) -> Option<Data<'a>> {
        self.0.get(off..).map(Data)
    }

    fn array<const N: usize>(self, off: usize) -> Option<[u8; N]> {
        self.slice(off, N)?.0.try_into().ok()
    }

    pub(crate) fn u8(self, off: usize) -> Option<u8> {
        self.0.get(off).copied()
    }

    pub(crate) fn u16(self, off: usize) -> Option<u16> {
        self.array(off).map(u16::from_be_bytes)
    }

    pub(crate) fn i16(self, off: usize) -> Option<i16> {
        self.array(off).map(i16::from_be_bytes)
    }

    pub(crate) fn u32(self, off: usize) -> Option<u32> {
        self.array(off).map(u32::from_be_bytes)
    }

    /// A 16 bit offset, widened.
    pub(crate) fn off16(self, off: usize) -> Option<usize> {
        self.u16(off).map(usize::from)
    }

    /// A 32 bit offset, widened.
    pub(crate) fn off32(self, off: usize) -> Option<usize> {
        usize::try_from(self.u32(off)?).ok()
    }
}

/// Binary search over `count` records. `cmp` says how record `i` compares with
/// the wanted key. Unsorted data gives a wrong answer but always terminates.
pub(crate) fn search(
    count: usize,
    mut cmp: impl FnMut(usize) -> Option<core::cmp::Ordering>,
) -> Option<usize> {
    let (mut low, mut high) = (0, count);
    while low < high {
        let mid = low + (high - low) / 2;
        match cmp(mid)? {
            core::cmp::Ordering::Less => low = mid + 1,
            core::cmp::Ordering::Greater => high = mid,
            core::cmp::Ordering::Equal => return Some(mid),
        }
    }
    None
}

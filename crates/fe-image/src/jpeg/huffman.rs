//! The bit reader of entropy coded segments and the Huffman tables.

use crate::error::{Error, Result};

/// Codes up to this length are decoded with one table lookup.
const FAST_BITS: u32 = 9;

/// Reads bits from an entropy coded segment. It stops in front of the next
/// marker. Reading beyond the segment yields zero bits and sets
/// [`Bits::overrun`].
pub(super) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    /// Buffered bits, aligned to the most significant end.
    acc: u64,
    count: u32,
    /// How many of the buffered bits are made up zeros.
    pad: u32,
    /// The segment ran into the end of the data.
    ended: bool,
    /// A made up bit has been consumed.
    overrun: bool,
}

impl<'a> Bits<'a> {
    pub fn new(data: &'a [u8], pos: usize) -> Self {
        Bits {
            data,
            pos,
            acc: 0,
            count: 0,
            pad: 0,
            ended: false,
            overrun: false,
        }
    }

    /// The data the reader was made with.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Position of the first byte not taken into the buffer.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// True when more bits were needed than the segment holds.
    pub fn overrun(&self) -> bool {
        self.overrun
    }

    /// True when the segment was cut off by the end of the data, or is closed
    /// by the end of image marker. Both mean that the file is incomplete when
    /// bits are still missing.
    pub fn at_end_of_image(&self) -> bool {
        self.ended || self.data.get(self.pos + 1) == Some(&0xD9)
    }

    /// Makes sure that at least 32 bits are buffered.
    #[inline]
    fn fill(&mut self) {
        if self.count < 32 {
            self.refill();
        }
    }

    #[inline(never)]
    fn refill(&mut self) {
        // Four bytes at once when none of them can start a marker.
        if let Some(&[a, b, c, d]) = self.data.get(self.pos..self.pos + 4)
            && a != 0xFF
            && b != 0xFF
            && c != 0xFF
            && d != 0xFF
        {
            let word = u64::from(u32::from_be_bytes([a, b, c, d]));
            self.acc |= word << (32 - self.count);
            self.count += 32;
            self.pos += 4;
            return;
        }
        while self.count <= 56 {
            let byte = match (self.data.get(self.pos), self.data.get(self.pos + 1)) {
                (Some(&0xFF), Some(&0x00)) => {
                    self.pos += 2;
                    0xFF
                }
                // Fill byte in front of a marker.
                (Some(&0xFF), Some(&0xFF)) => {
                    self.pos += 1;
                    continue;
                }
                (Some(&0xFF), Some(_)) => {
                    self.pad += 8;
                    0
                }
                (Some(&0xFF), None) | (None, _) => {
                    self.ended = true;
                    self.pad += 8;
                    0
                }
                (Some(&b), _) => {
                    self.pos += 1;
                    b
                }
            };
            self.acc |= u64::from(byte) << (56 - self.count);
            self.count += 8;
        }
    }

    /// The next `n` bits, `n` from 1 to 32. Call `fill` first.
    #[inline]
    fn peek(&self, n: u32) -> u32 {
        (self.acc >> (64 - n)) as u32
    }

    #[inline]
    fn consume(&mut self, n: u32) {
        self.acc <<= n;
        self.count -= n;
        if self.count < self.pad {
            self.overrun = true;
            self.pad = self.count;
        }
    }

    /// Reads `n` bits, `n` from 0 to 16.
    #[inline]
    pub fn get(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        self.fill();
        let v = self.peek(n);
        self.consume(n);
        v
    }

    #[inline]
    pub fn bit(&mut self) -> bool {
        self.get(1) != 0
    }

    /// Reads an `n` bit difference or coefficient with its sign convention.
    #[inline]
    pub fn receive_extend(&mut self, n: u32) -> i32 {
        extend(self.get(n), n)
    }
}

/// JPEG stores a negative value of `n` bits as the value plus `2^n - 1`.
#[inline]
fn extend(v: u32, n: u32) -> i32 {
    if n == 0 {
        0
    } else if v < 1 << (n - 1) {
        v as i32 - (1 << n) + 1
    } else {
        v as i32
    }
}

pub(super) struct Huffman {
    /// Indexed by the next bits: code length in the high byte, symbol in the
    /// low byte, zero for longer codes.
    fast: [u16; 1 << FAST_BITS],
    /// For short AC codes with short values: value, run and total length
    /// packed as `value << 8 | run << 4 | length`, zero otherwise.
    fast_ac: [i16; 1 << FAST_BITS],
    /// For each length, one past the last code, aligned to 16 bits.
    limit: [u32; 17],
    /// For each length, the symbol index minus the first code.
    delta: [i32; 17],
    symbols: [u8; 256],
}

impl Huffman {
    /// Builds a canonical table from the number of codes of each length and
    /// the symbols in code order.
    pub fn new(counts: &[u8; 16], values: &[u8]) -> Result<Huffman> {
        let mut h = Huffman {
            fast: [0; 1 << FAST_BITS],
            fast_ac: [0; 1 << FAST_BITS],
            limit: [0; 17],
            delta: [0; 17],
            symbols: [0; 256],
        };
        let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
        if total > 256 || total != values.len() {
            return Err(Error::Damaged("Huffman table size"));
        }
        h.symbols[..total].copy_from_slice(values);

        let mut code = 0u32;
        let mut index = 0usize;
        for len in 1..=16u32 {
            let n = u32::from(counts[len as usize - 1]);
            if code + n > 1 << len {
                return Err(Error::Damaged("Huffman code lengths"));
            }
            h.delta[len as usize] = index as i32 - code as i32;
            if len <= FAST_BITS {
                for i in 0..n {
                    let symbol = h.symbols[index + i as usize];
                    let first = ((code + i) << (FAST_BITS - len)) as usize;
                    let span = 1usize << (FAST_BITS - len);
                    h.fast[first..first + span].fill((len << 8) as u16 | u16::from(symbol));
                }
            }
            code += n;
            index += n as usize;
            h.limit[len as usize] = code << (16 - len);
            code <<= 1;
        }

        for k in 0..1usize << FAST_BITS {
            let entry = h.fast[k];
            if entry == 0 {
                continue;
            }
            let len = u32::from(entry >> 8);
            let run = i32::from((entry >> 4) & 15);
            let size = u32::from(entry & 15);
            // The value must fit into the eight bits above run and length.
            if size == 0 || size > 7 || len + size > FAST_BITS {
                continue;
            }
            let bits = (k as u32 >> (FAST_BITS - len - size)) & ((1 << size) - 1);
            let value = extend(bits, size);
            h.fast_ac[k] = ((value << 8) + (run << 4) + (len + size) as i32) as i16;
        }
        Ok(h)
    }

    /// Decodes one symbol.
    #[inline]
    pub fn decode(&self, bits: &mut Bits) -> Result<u8> {
        bits.fill();
        let entry = self.fast[bits.peek(FAST_BITS) as usize];
        if entry != 0 {
            bits.consume(u32::from(entry >> 8));
            return Ok(entry as u8);
        }
        let code = bits.peek(16);
        for len in FAST_BITS + 1..=16 {
            if code < self.limit[len as usize] {
                let index = (code >> (16 - len)) as i32 + self.delta[len as usize];
                bits.consume(len);
                return usize::try_from(index)
                    .ok()
                    .and_then(|i| self.symbols.get(i))
                    .copied()
                    .ok_or(Error::Damaged("Huffman code"));
            }
        }
        Err(Error::Damaged("Huffman code"))
    }

    /// Run and value of a short AC code, with its bits consumed.
    #[inline]
    pub fn decode_fast_ac(&self, bits: &mut Bits) -> Option<(usize, i32)> {
        bits.fill();
        let entry = self.fast_ac[bits.peek(FAST_BITS) as usize];
        if entry == 0 {
            return None;
        }
        bits.consume((entry & 15) as u32);
        Some((((entry >> 4) & 15) as usize, i32::from(entry >> 8)))
    }
}

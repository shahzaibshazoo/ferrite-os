//! Pure-Rust `#![no_std]` streaming RFC 1950 (zlib) + RFC 1951 (DEFLATE) codec.
//!
//! RFB `Zlib` (encoding 6) and `ZRLE` (encoding 16) maintain one persistent zlib
//! stream per client connection, flushing each rectangle with `Z_SYNC_FLUSH`.
//! Extended Clipboard also exchanges one-shot zlib-compressed UTF-8 payloads.

use fe_ulib::prelude::*;

const WINDOW_SIZE: usize = 32_768;
const WINDOW_MASK: usize = WINDOW_SIZE - 1;
const HASH_BITS: usize = 13;
const HASH_SIZE: usize = 1 << HASH_BITS;
const HASH_MASK: usize = HASH_SIZE - 1;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MAX_CHAIN: usize = 16;
const NO_POS: u64 = u64::MAX;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Errors returned by zlib/DEFLATE decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZlibError {
    /// Input stream ended unexpectedly.
    UnexpectedEof,
    /// Invalid zlib header (CMF/FLG/FCHECK/FDICT).
    BadHeader,
    /// Invalid DEFLATE block header or Huffman code.
    BadStream,
    /// Distance references bytes before the start of output.
    BadDistance,
    /// Decompressed payload exceeds the caller's safety cap.
    OutputLimitExceeded,
    /// Adler-32 checksum mismatch on a finished zlib stream.
    ChecksumMismatch,
}

/// Running RFC 1950 Adler-32 checksum.
#[derive(Clone, Copy, Debug)]
struct Adler32 {
    s1: u32,
    s2: u32,
}

impl Adler32 {
    const MOD: u32 = 65_521;

    const fn new() -> Self {
        Self { s1: 1, s2: 0 }
    }

    fn update(&mut self, data: &[u8]) {
        for chunk in data.chunks(5552) {
            for &b in chunk {
                self.s1 += u32::from(b);
                self.s2 += self.s1;
            }
            self.s1 %= Self::MOD;
            self.s2 %= Self::MOD;
        }
    }

    const fn finish(self) -> u32 {
        (self.s2 << 16) | self.s1
    }
}

/// LSB-first bit writer for DEFLATE streams.
struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    bits: u32,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, value: u32, count: u32) {
        self.acc |= u64::from(value) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    fn align_byte(&mut self) {
        if self.bits > 0 {
            self.out.push(self.acc as u8);
            self.acc = 0;
            self.bits = 0;
        }
    }

    #[inline]
    fn write_fixed_lit(&mut self, sym: u16) {
        let (code, len) = fixed_lit_code(sym);
        self.write_bits(code, len);
    }

    #[inline]
    fn write_fixed_dist(&mut self, sym: u16) {
        let rev = (sym as u8).reverse_bits() >> 3;
        self.write_bits(u32::from(rev), 5);
    }
}

#[inline]
const fn reverse_bits(mut v: u32, len: u32) -> u32 {
    let mut r = 0u32;
    let mut i = 0;
    while i < len {
        r = (r << 1) | (v & 1);
        v >>= 1;
        i += 1;
    }
    r
}

#[inline]
const fn fixed_lit_code(sym: u16) -> (u32, u32) {
    if sym <= 143 {
        (reverse_bits(0x30 + sym as u32, 8), 8)
    } else if sym <= 255 {
        (reverse_bits(0x190 + (sym as u32 - 144), 9), 9)
    } else if sym <= 279 {
        (reverse_bits(sym as u32 - 256, 7), 7)
    } else {
        (reverse_bits(0xC0 + (sym as u32 - 280), 8), 8)
    }
}

#[inline]
fn length_code(len: usize) -> (u16, u32, u32) {
    if len == 258 {
        return (285, 0, 0);
    }
    for (idx, &base) in LENGTH_BASE.iter().enumerate() {
        let extra = u32::from(LENGTH_EXTRA[idx]);
        let max = usize::from(base) + ((1usize << extra) - 1);
        if len <= max {
            return (257 + idx as u16, (len - usize::from(base)) as u32, extra);
        }
    }
    (285, 0, 0)
}

#[inline]
fn dist_code(dist: usize) -> (u16, u32, u32) {
    // Fast lookup via binary/linear scan over 30 entries.
    let mut lo = 0usize;
    let mut hi = DIST_BASE.len();
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if usize::from(DIST_BASE[mid]) <= dist {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let base = usize::from(DIST_BASE[lo]);
    let extra = u32::from(DIST_EXTRA[lo]);
    (lo as u16, (dist - base) as u32, extra)
}

/// Persistent streaming RFC 1950 zlib compressor with 32 KiB sliding window.
pub struct ZlibEncoder {
    header_written: bool,
    window: Vec<u8>,
    head: Vec<u64>,
    prev: Vec<u64>,
    total: u64,
    adler: Adler32,
}

impl Default for ZlibEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ZlibEncoder {
    /// Create a fresh streaming zlib encoder.
    pub fn new() -> Self {
        Self {
            header_written: false,
            window: vec![0u8; WINDOW_SIZE],
            head: vec![NO_POS; HASH_SIZE],
            prev: vec![NO_POS; WINDOW_SIZE],
            total: 0,
            adler: Adler32::new(),
        }
    }

    #[inline]
    fn hash3(a: u8, b: u8, c: u8) -> usize {
        let v = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
        ((v.wrapping_mul(0x1E35_A7BD)) >> (32 - HASH_BITS)) as usize & HASH_MASK
    }

    #[inline]
    fn insert_byte(&mut self, b: u8) {
        let pos = self.total;
        self.window[(pos as usize) & WINDOW_MASK] = b;
        self.total = pos.wrapping_add(1);
    }

    #[inline]
    fn insert_hash(&mut self, pos: u64, a: u8, b: u8, c: u8) -> u64 {
        let h = Self::hash3(a, b, c);
        let old = self.head[h];
        self.prev[(pos as usize) & WINDOW_MASK] = old;
        self.head[h] = pos;
        old
    }

    fn find_match(&self, input: &[u8], i: usize, cur_pos: u64, mut cand: u64) -> (usize, usize) {
        let avail = input.len() - i;
        if avail < MIN_MATCH {
            return (0, 0);
        }
        let max_len = avail.min(MAX_MATCH);
        let max_dist = cur_pos.min((WINDOW_SIZE - 1) as u64) as usize;
        let mut best_len = MIN_MATCH - 1;
        let mut best_dist = 0usize;
        let mut steps = 0usize;

        while cand != NO_POS && steps < MAX_CHAIN {
            if cand >= cur_pos {
                break;
            }
            let dist_u64 = cur_pos - cand;
            if dist_u64 == 0 || dist_u64 > max_dist as u64 {
                break;
            }
            let dist = dist_u64 as usize;
            // Quick check at best_len and first byte before full scan, handling
            // overlapping RLE matches where `best_len >= dist`.
            let end_byte = if best_len < dist {
                self.window[(cand as usize).wrapping_add(best_len) & WINDOW_MASK]
            } else {
                input[i + best_len - dist]
            };
            let win_start = (cand as usize) & WINDOW_MASK;
            if end_byte == input[i + best_len] && self.window[win_start] == input[i] {
                let mut mlen = 1usize;
                while mlen < max_len {
                    let wb = if mlen < dist {
                        self.window[(cand as usize).wrapping_add(mlen) & WINDOW_MASK]
                    } else {
                        // Overlap with bytes just encoded from `input` (RLE-style match).
                        input[i + mlen - dist]
                    };
                    if wb != input[i + mlen] {
                        break;
                    }
                    mlen += 1;
                }
                if mlen > best_len {
                    best_len = mlen;
                    best_dist = dist;
                    if best_len == max_len {
                        break;
                    }
                }
            }
            let next = self.prev[(cand as usize) & WINDOW_MASK];
            if next == NO_POS || next >= cand {
                break;
            }
            cand = next;
            steps += 1;
        }

        if best_len >= MIN_MATCH {
            (best_len, best_dist)
        } else {
            (0, 0)
        }
    }

    fn deflate_chunk(&mut self, input: &[u8], final_block: bool, bw: &mut BitWriter<'_>) {
        // BFINAL + BTYPE=01 (fixed Huffman).
        bw.write_bits(u32::from(final_block), 1);
        bw.write_bits(1, 2);

        let mut i = 0usize;
        while i < input.len() {
            let cur_pos = self.total;
            if i + MIN_MATCH <= input.len() {
                let cand = self.insert_hash(cur_pos, input[i], input[i + 1], input[i + 2]);
                let (mlen, mdist) = self.find_match(input, i, cur_pos, cand);
                if mlen >= MIN_MATCH {
                    let (lsym, lextra, lbits) = length_code(mlen);
                    bw.write_fixed_lit(lsym);
                    if lbits > 0 {
                        bw.write_bits(lextra, lbits);
                    }
                    let (dsym, dextra, dbits) = dist_code(mdist);
                    bw.write_fixed_dist(dsym);
                    if dbits > 0 {
                        bw.write_bits(dextra, dbits);
                    }
                    self.insert_byte(input[i]);
                    for k in 1..mlen {
                        let p = self.total;
                        if i + k + MIN_MATCH <= input.len() {
                            self.insert_hash(p, input[i + k], input[i + k + 1], input[i + k + 2]);
                        }
                        self.insert_byte(input[i + k]);
                    }
                    i += mlen;
                    continue;
                }
            }
            let b = input[i];
            bw.write_fixed_lit(u16::from(b));
            self.insert_byte(b);
            i += 1;
        }
        // End-of-block symbol 256.
        bw.write_fixed_lit(256);
    }

    /// Compress `input` into the persistent zlib stream and terminate with
    /// RFC 1950 `Z_SYNC_FLUSH` (`00 00 FF FF`), appending the compressed bytes to `out`.
    pub fn compress_sync_flush(&mut self, input: &[u8], out: &mut Vec<u8>) {
        if !self.header_written {
            // CMF=0x78 (deflate, 32K window), FLG=0x01 (FCHECK valid, no dict).
            out.push(0x78);
            out.push(0x01);
            self.header_written = true;
        }
        self.adler.update(input);
        let mut bw = BitWriter::new(out);
        if !input.is_empty() {
            self.deflate_chunk(input, false, &mut bw);
        }
        // Z_SYNC_FLUSH: non-final stored block of length 0.
        bw.write_bits(0, 1); // BFINAL = 0
        bw.write_bits(0, 2); // BTYPE = 00 (stored)
        bw.align_byte();
        bw.out.extend_from_slice(&[0x00, 0x00, 0xFF, 0xFF]);
    }

    /// One-shot RFC 1950 zlib compression (`Z_FINISH` + Adler-32 trailer).
    pub fn compress_oneshot(input: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new();
        let mut out = Vec::with_capacity(input.len() / 2 + 16);
        out.push(0x78);
        out.push(0x01);
        enc.header_written = true;
        enc.adler.update(input);
        {
            let mut bw = BitWriter::new(&mut out);
            enc.deflate_chunk(input, true, &mut bw);
            bw.align_byte();
        }
        out.extend_from_slice(&enc.adler.finish().to_be_bytes());
        out
    }
}

/// Canonical Huffman decoding table (up to 15-bit codes).
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Result<Self, ZlibError> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l > 15 {
                return Err(ZlibError::BadStream);
            }
            if l > 0 {
                counts[usize::from(l)] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..=15 {
            offsets[bits] = total;
            total = total
                .checked_add(counts[bits])
                .ok_or(ZlibError::BadStream)?;
        }
        let mut symbols = vec![0u16; usize::from(total)];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                let idx = usize::from(offsets[usize::from(l)]);
                offsets[usize::from(l)] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn fixed_lit() -> Self {
        let mut lengths = [0u8; 288];
        lengths[0..=143].fill(8);
        lengths[144..=255].fill(9);
        lengths[256..=279].fill(7);
        lengths[280..=287].fill(8);
        Self::from_lengths(&lengths).expect("valid fixed lit table")
    }

    fn fixed_dist() -> Self {
        let lengths = [5u8; 32];
        Self::from_lengths(&lengths).expect("valid fixed dist table")
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, ZlibError> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=15 {
            code |= br.read_bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                let idx = (index + (code - first)) as usize;
                return self.symbols.get(idx).copied().ok_or(ZlibError::BadStream);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(ZlibError::BadStream)
    }
}

/// LSB-first bit reader over a byte slice.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    #[inline]
    fn fill(&mut self, need: u32) -> Result<(), ZlibError> {
        while self.bits < need {
            if self.pos >= self.data.len() {
                return Err(ZlibError::UnexpectedEof);
            }
            self.acc |= u64::from(self.data[self.pos]) << self.bits;
            self.pos += 1;
            self.bits += 8;
        }
        Ok(())
    }

    #[inline]
    fn read_bits(&mut self, count: u32) -> Result<u32, ZlibError> {
        if count == 0 {
            return Ok(0);
        }
        self.fill(count)?;
        let val = (self.acc & ((1u64 << count) - 1)) as u32;
        self.acc >>= count;
        self.bits -= count;
        Ok(val)
    }

    #[inline]
    fn align_byte(&mut self) {
        let drop = self.bits & 7;
        self.acc >>= drop;
        self.bits -= drop;
    }

    fn read_aligned_bytes(&mut self, count: usize) -> Result<&'a [u8], ZlibError> {
        self.align_byte();
        // Put any whole buffered bytes back into `pos` so we can slice directly.
        let buffered_bytes = (self.bits / 8) as usize;
        self.pos -= buffered_bytes;
        self.acc = 0;
        self.bits = 0;
        let end = self
            .pos
            .checked_add(count)
            .ok_or(ZlibError::UnexpectedEof)?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or(ZlibError::UnexpectedEof)?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u16_le_aligned(&mut self) -> Result<u16, ZlibError> {
        let b = self.read_aligned_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn remaining_aligned_bytes(&mut self) -> usize {
        self.align_byte();
        let buffered_bytes = (self.bits / 8) as usize;
        (self.data.len() - self.pos) + buffered_bytes
    }
}

/// Persistent streaming RFC 1950 zlib decoder supporting stored, fixed, and dynamic Huffman.
pub struct ZlibDecoder {
    header_read: bool,
    window: Vec<u8>,
    win_pos: usize,
    total_out: usize,
    adler: Adler32,
}

impl Default for ZlibDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ZlibDecoder {
    /// Create a fresh streaming zlib decoder.
    pub fn new() -> Self {
        Self {
            header_read: false,
            window: vec![0u8; WINDOW_SIZE],
            win_pos: 0,
            total_out: 0,
            adler: Adler32::new(),
        }
    }

    #[inline]
    fn push_byte(&mut self, b: u8, out: &mut Vec<u8>, max_out: usize) -> Result<(), ZlibError> {
        if out.len() >= max_out {
            return Err(ZlibError::OutputLimitExceeded);
        }
        out.push(b);
        self.window[self.win_pos] = b;
        self.win_pos = (self.win_pos + 1) & WINDOW_MASK;
        self.total_out = self.total_out.saturating_add(1);
        Ok(())
    }

    fn copy_match(
        &mut self,
        dist: usize,
        len: usize,
        out: &mut Vec<u8>,
        max_out: usize,
    ) -> Result<(), ZlibError> {
        if dist == 0 || dist > WINDOW_SIZE || dist > self.total_out {
            return Err(ZlibError::BadDistance);
        }
        if out.len().saturating_add(len) > max_out {
            return Err(ZlibError::OutputLimitExceeded);
        }
        for _ in 0..len {
            let src = self.win_pos.wrapping_sub(dist) & WINDOW_MASK;
            let b = self.window[src];
            out.push(b);
            self.window[self.win_pos] = b;
            self.win_pos = (self.win_pos + 1) & WINDOW_MASK;
            self.total_out = self.total_out.saturating_add(1);
        }
        Ok(())
    }

    fn decode_dynamic_tables(br: &mut BitReader<'_>) -> Result<(Huffman, Huffman), ZlibError> {
        let hlit = br.read_bits(5)? as usize + 257;
        let hdist = br.read_bits(5)? as usize + 1;
        let hclen = br.read_bits(4)? as usize + 4;
        if hlit > 286 || hdist > 32 {
            return Err(ZlibError::BadStream);
        }
        let mut cl_lengths = [0u8; 19];
        for i in 0..hclen {
            cl_lengths[CL_ORDER[i]] = br.read_bits(3)? as u8;
        }
        let cl_tree = Huffman::from_lengths(&cl_lengths)?;
        let total = hlit + hdist;
        let mut lengths = Vec::with_capacity(total);
        while lengths.len() < total {
            let sym = cl_tree.decode(br)?;
            match sym {
                0..=15 => lengths.push(sym as u8),
                16 => {
                    let prev = *lengths.last().ok_or(ZlibError::BadStream)?;
                    let repeat = br.read_bits(2)? as usize + 3;
                    if lengths.len() + repeat > total {
                        return Err(ZlibError::BadStream);
                    }
                    lengths.resize(lengths.len() + repeat, prev);
                }
                17 => {
                    let repeat = br.read_bits(3)? as usize + 3;
                    if lengths.len() + repeat > total {
                        return Err(ZlibError::BadStream);
                    }
                    lengths.resize(lengths.len() + repeat, 0);
                }
                18 => {
                    let repeat = br.read_bits(7)? as usize + 11;
                    if lengths.len() + repeat > total {
                        return Err(ZlibError::BadStream);
                    }
                    lengths.resize(lengths.len() + repeat, 0);
                }
                _ => return Err(ZlibError::BadStream),
            }
        }
        let lit_tree = Huffman::from_lengths(&lengths[..hlit])?;
        let dist_tree = Huffman::from_lengths(&lengths[hlit..])?;
        Ok((lit_tree, dist_tree))
    }

    fn decode_huffman_block(
        &mut self,
        br: &mut BitReader<'_>,
        lit_tree: &Huffman,
        dist_tree: &Huffman,
        out: &mut Vec<u8>,
        max_out: usize,
    ) -> Result<(), ZlibError> {
        loop {
            let sym = lit_tree.decode(br)?;
            match sym {
                0..=255 => self.push_byte(sym as u8, out, max_out)?,
                256 => return Ok(()),
                257..=285 => {
                    let lidx = usize::from(sym - 257);
                    let extra_bits = u32::from(LENGTH_EXTRA[lidx]);
                    let len = usize::from(LENGTH_BASE[lidx]) + br.read_bits(extra_bits)? as usize;
                    let dsym = dist_tree.decode(br)?;
                    if dsym >= 30 {
                        return Err(ZlibError::BadStream);
                    }
                    let didx = usize::from(dsym);
                    let dextra = u32::from(DIST_EXTRA[didx]);
                    let dist = usize::from(DIST_BASE[didx]) + br.read_bits(dextra)? as usize;
                    self.copy_match(dist, len, out, max_out)?;
                }
                _ => return Err(ZlibError::BadStream),
            }
        }
    }

    fn decompress_inner(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        max_out: usize,
        require_final: bool,
    ) -> Result<(), ZlibError> {
        let mut slice = input;
        if !self.header_read {
            if slice.len() < 2 {
                return Err(ZlibError::UnexpectedEof);
            }
            let cmf = slice[0];
            let flg = slice[1];
            let header = (u16::from(cmf) << 8) | u16::from(flg);
            if (cmf & 0x0F) != 8 || (cmf >> 4) > 7 || (flg & 0x20) != 0 || header % 31 != 0 {
                return Err(ZlibError::BadHeader);
            }
            slice = &slice[2..];
            self.header_read = true;
        }
        let start_out = out.len();
        let mut br = BitReader::new(slice);
        loop {
            let bfinal = br.read_bits(1)?;
            let btype = br.read_bits(2)?;
            match btype {
                0 => {
                    let len = br.read_u16_le_aligned()?;
                    let nlen = br.read_u16_le_aligned()?;
                    if len != !nlen {
                        return Err(ZlibError::BadStream);
                    }
                    let raw = br.read_aligned_bytes(usize::from(len))?;
                    if out.len().saturating_add(raw.len()) > max_out {
                        return Err(ZlibError::OutputLimitExceeded);
                    }
                    for &b in raw {
                        self.push_byte(b, out, max_out)?;
                    }
                    // Empty stored block marks Z_SYNC_FLUSH boundary in streaming mode only.
                    if !require_final
                        && len == 0
                        && bfinal == 0
                        && br.remaining_aligned_bytes() == 0
                    {
                        self.adler.update(&out[start_out..]);
                        return Ok(());
                    }
                }
                1 => {
                    let lit = Huffman::fixed_lit();
                    let dist = Huffman::fixed_dist();
                    self.decode_huffman_block(&mut br, &lit, &dist, out, max_out)?;
                }
                2 => {
                    let (lit, dist) = Self::decode_dynamic_tables(&mut br)?;
                    self.decode_huffman_block(&mut br, &lit, &dist, out, max_out)?;
                }
                _ => return Err(ZlibError::BadStream),
            }
            if bfinal == 1 {
                self.adler.update(&out[start_out..]);
                let chk_bytes = br.read_aligned_bytes(4)?;
                let expected =
                    u32::from_be_bytes([chk_bytes[0], chk_bytes[1], chk_bytes[2], chk_bytes[3]]);
                if expected != self.adler.finish() {
                    return Err(ZlibError::ChecksumMismatch);
                }
                return Ok(());
            }
        }
    }

    /// Decode one `Z_SYNC_FLUSH`-terminated chunk from a persistent RFB zlib stream.
    pub fn decompress_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        max_out: usize,
    ) -> Result<(), ZlibError> {
        self.decompress_inner(input, out, max_out, false)
    }

    /// One-shot RFC 1950 zlib decompression with strict output ceiling,
    /// requiring a final (`BFINAL = 1`) block and verified Adler-32 trailer.
    pub fn decompress_oneshot(input: &[u8], max_out: usize) -> Result<Vec<u8>, ZlibError> {
        let mut dec = ZlibDecoder::new();
        let mut out = Vec::new();
        dec.decompress_inner(input, &mut out, max_out, true)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_sync_flush_roundtrips_with_cross_chunk_history() {
        let mut enc = ZlibEncoder::new();
        let mut dec = ZlibDecoder::new();

        let chunks: [&[u8]; 4] = [
            b"Ferrite OS remote desktop framebuffer header line 0000000000000000",
            b"Ferrite OS remote desktop framebuffer header line 0000000000000001",
            &[0xAA; 4096],
            b"short tail",
        ];

        for &chunk in &chunks {
            let mut wire = Vec::new();
            enc.compress_sync_flush(chunk, &mut wire);
            assert!(wire.ends_with(&[0x00, 0x00, 0xFF, 0xFF]));
            let mut decoded = Vec::new();
            dec.decompress_chunk(&wire, &mut decoded, 64 * 1024)
                .unwrap();
            assert_eq!(decoded, chunk);
        }
    }

    #[test]
    fn oneshot_roundtrip_and_limit_enforcement() {
        let data = b"Hello Ferrite OS! ".repeat(500);
        let compressed = ZlibEncoder::compress_oneshot(&data);
        assert!(compressed.len() < data.len() / 10);
        let restored = ZlibDecoder::decompress_oneshot(&compressed, 100_000).unwrap();
        assert_eq!(restored, data);

        // Enforce zip-bomb protection.
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&compressed, 100),
            Err(ZlibError::OutputLimitExceeded)
        );
    }

    #[test]
    fn rejects_corrupt_header_and_checksum() {
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&[0x00, 0x00], 1024),
            Err(ZlibError::BadHeader)
        );
        let mut valid = ZlibEncoder::compress_oneshot(b"checksum test");
        let last = valid.len() - 1;
        valid[last] ^= 0xFF;
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&valid, 1024),
            Err(ZlibError::ChecksumMismatch)
        );
    }

    #[test]
    fn streaming_roundtrips_across_u32_max_boundary() {
        let mut enc = ZlibEncoder::new();
        let mut dec = ZlibDecoder::new();

        // Warm up a full 32 KiB window so both encoder and decoder share identical history.
        let mut warmup = Vec::with_capacity(WINDOW_SIZE);
        for i in 0..WINDOW_SIZE {
            warmup.push(((i * 31 + 7) & 0xFF) as u8);
        }
        let mut wire = Vec::new();
        enc.compress_sync_flush(&warmup, &mut wire);
        let mut decoded = Vec::new();
        dec.decompress_chunk(&wire, &mut decoded, WINDOW_SIZE + 1024)
            .unwrap();
        assert_eq!(decoded, warmup);
        assert_eq!(enc.total, WINDOW_SIZE as u64);

        // Shift encoder stream position by an exact multiple of WINDOW_SIZE so
        // modulo-WINDOW_SIZE ring alignment stays identical while `total` sits
        // right below `u32::MAX`.
        let delta: u64 = (u64::from(u32::MAX) + 1) - (WINDOW_SIZE as u64) - (WINDOW_SIZE as u64);
        assert_eq!(delta % (WINDOW_SIZE as u64), 0);
        enc.total += delta;
        for slot in &mut enc.head {
            if *slot != NO_POS {
                *slot += delta;
            }
        }
        for slot in &mut enc.prev {
            if *slot != NO_POS {
                *slot += delta;
            }
        }

        // Advance to 128 bytes before `u32::MAX + 1`, then stream across the 4 GiB boundary
        // with repeated patterns, cross-boundary back-references, and overlapping RLE runs.
        let pre_chunk = b"Ferrite-boundary-prefix-0123456789ABCDEF".repeat(816);
        assert_eq!(pre_chunk.len(), 32_640);
        wire.clear();
        enc.compress_sync_flush(&pre_chunk, &mut wire);
        decoded.clear();
        dec.decompress_chunk(&wire, &mut decoded, 64 * 1024)
            .unwrap();
        assert_eq!(decoded, pre_chunk);
        assert!(enc.total < u64::from(u32::MAX));
        assert!(u64::from(u32::MAX) - enc.total < 256);

        let mut crossing = Vec::new();
        crossing.extend_from_slice(b"Ferrite-boundary-prefix-0123456789ABCDEF");
        crossing.extend_from_slice(&[0xBB; 300]);
        crossing.extend_from_slice(b"XYZXYZXYZXYZXYZXYZXYZXYZXYZXYZ");
        crossing.extend_from_slice(&pre_chunk[pre_chunk.len() - 512..]);

        wire.clear();
        enc.compress_sync_flush(&crossing, &mut wire);
        assert!(enc.total > u64::from(u32::MAX));
        decoded.clear();
        dec.decompress_chunk(&wire, &mut decoded, 64 * 1024)
            .unwrap();
        assert_eq!(decoded, crossing);

        // One more chunk well past 4 GiB matching bytes encoded both before and after u32::MAX.
        let mut after = Vec::new();
        after.extend_from_slice(&[0xBB; 200]);
        after.extend_from_slice(b"Ferrite-boundary-prefix-0123456789ABCDEF");
        after.extend_from_slice(b"post-4GiB-tail");
        wire.clear();
        enc.compress_sync_flush(&after, &mut wire);
        decoded.clear();
        dec.decompress_chunk(&wire, &mut decoded, 64 * 1024)
            .unwrap();
        assert_eq!(decoded, after);
    }

    #[test]
    fn oneshot_rejects_sync_flush_and_truncated_streams() {
        let mut enc = ZlibEncoder::new();
        let mut sync_only = Vec::new();
        enc.compress_sync_flush(b"sync flush payload without final block", &mut sync_only);
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&sync_only, 4096),
            Err(ZlibError::UnexpectedEof)
        );

        // Truncated one-shot stream missing its Adler-32 trailer must be rejected.
        let full = ZlibEncoder::compress_oneshot(b"needs adler32");
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&full[..full.len() - 2], 4096),
            Err(ZlibError::UnexpectedEof)
        );

        // A valid stream with an interior empty stored block followed by BFINAL=1 + Adler-32 succeeds.
        let mut with_final = sync_only;
        let mut bw = BitWriter::new(&mut with_final);
        bw.write_bits(1, 1); // BFINAL = 1
        bw.write_bits(0, 2); // BTYPE = 00 (stored)
        bw.align_byte();
        bw.out.extend_from_slice(&[0x00, 0x00, 0xFF, 0xFF]);
        let mut adler = Adler32::new();
        adler.update(b"sync flush payload without final block");
        with_final.extend_from_slice(&adler.finish().to_be_bytes());
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&with_final, 4096).unwrap(),
            b"sync flush payload without final block"
        );
    }

    #[test]
    fn overlapping_rle_matches_compress_tightly_after_stale_window() {
        let mut enc = ZlibEncoder::new();
        let mut dec = ZlibDecoder::new();

        // Populate the entire 32 KiB window with 0x55 so stale bytes differ from 0xAA.
        let stale = vec![0x55u8; WINDOW_SIZE];
        let mut wire = Vec::new();
        enc.compress_sync_flush(&stale, &mut wire);
        let mut out = Vec::new();
        dec.decompress_chunk(&wire, &mut out, WINDOW_SIZE + 1024)
            .unwrap();
        assert_eq!(out, stale);

        // Now compress a long run of 0xAA: overlapping RLE matches (dist=1 <= best_len)
        // must not be falsely rejected against stale 0x55 bytes in the ring window.
        let run = vec![0xAAu8; 1024];
        wire.clear();
        enc.compress_sync_flush(&run, &mut wire);
        assert!(
            wire.len() < 48,
            "overlapping RLE should compress 1024 identical bytes tightly, got {} bytes",
            wire.len()
        );
        out.clear();
        dec.decompress_chunk(&wire, &mut out, 4096).unwrap();
        assert_eq!(out, run);
    }

    #[test]
    fn dynamic_huffman_allows_hdist_32_and_rejects_distance_symbol_30() {
        // Build a minimal valid dynamic Huffman zlib stream with hdist = 32 (5-bit field = 31).
        // Literals: symbol 65 ('A') -> 1-bit code 0, symbol 256 (EOB) -> 1-bit code 1.
        // Distance table: 32 entries where symbol 0 -> 1-bit code 0, symbol 30 -> 1-bit code 1.
        fn build_dynamic_stream(use_bad_dist_30: bool) -> Vec<u8> {
            let mut out = vec![0x78, 0x01];
            {
                let mut bw = BitWriter::new(&mut out);
                bw.write_bits(1, 1); // BFINAL = 1
                bw.write_bits(2, 2); // BTYPE = 10 (dynamic)
                bw.write_bits(0, 5); // HLIT = 257 (0 + 257)
                bw.write_bits(31, 5); // HDIST = 32 (31 + 1)
                bw.write_bits(15, 4); // HCLEN = 19 (15 + 4)

                // Code-length alphabet: assign 2-bit codes to symbols 0, 1, 18 so we can
                // emit runs of zeros cleanly. CL_ORDER positions:
                // 16(0),17(1),18(2),0(3),8(4),...,1(17),15(18)
                let mut cl_len = [0u8; 19];
                cl_len[0] = 2; // code 00
                cl_len[1] = 2; // code 01
                cl_len[18] = 1; // code 1? Wait: make 0->2, 1->2, 18->1 (canonical: 18=0, 0=10, 1=11)
                // Verify Kraft sum: 1/2 + 1/4 + 1/4 = 1.
                for &sym in &CL_ORDER {
                    bw.write_bits(u32::from(cl_len[sym]), 3);
                }
                // Canonical codes for cl_len: sym 18 -> 1 bit (0), sym 0 -> 2 bits (10 -> LSB 01), sym 1 -> 2 bits (11)
                let write_cl_0 = |bw: &mut BitWriter<'_>| bw.write_bits(0b01, 2);
                let write_cl_1 = |bw: &mut BitWriter<'_>| bw.write_bits(0b11, 2);
                let write_cl_18_zeros = |bw: &mut BitWriter<'_>, count: u32| {
                    assert!((11..=138).contains(&count));
                    bw.write_bits(0, 1);
                    bw.write_bits(count - 11, 7);
                };

                // Emit 257 literal/length code lengths:
                // 0..64: 65 zeros
                write_cl_18_zeros(&mut bw, 65);
                // 65 ('A'): len 1
                write_cl_1(&mut bw);
                // 66..255: 190 zeros = 138 + 52
                write_cl_18_zeros(&mut bw, 138);
                write_cl_18_zeros(&mut bw, 52);
                // 256 (EOB): len 1 (or if use_bad_dist_30, also need sym 257 -> use HLIT=258!)
                write_cl_1(&mut bw);

                // Emit 32 distance code lengths (HDIST = 32):
                // dist 0 -> len 1, dist 1..=29 -> 29 zeros, dist 30 -> len 1, dist 31 -> 0
                write_cl_1(&mut bw);
                write_cl_18_zeros(&mut bw, 29);
                write_cl_1(&mut bw);
                write_cl_0(&mut bw);

                if !use_bad_dist_30 {
                    // Emit 'A' (code 0), 'A' (code 0), EOB (code 1)
                    bw.write_bits(0, 1);
                    bw.write_bits(0, 1);
                    bw.write_bits(1, 1);
                }
                bw.align_byte();
            }
            let mut adler = Adler32::new();
            adler.update(b"AA");
            out.extend_from_slice(&adler.finish().to_be_bytes());
            out
        }

        let valid_hdist32 = build_dynamic_stream(false);
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&valid_hdist32, 1024).unwrap(),
            b"AA"
        );

        // Now build a dynamic stream with HLIT=258 (enabling length sym 257) and HDIST=32
        // that actually emits distance symbol 30, confirming decode-time rejection.
        let mut bad = vec![0x78, 0x01];
        {
            let mut bw = BitWriter::new(&mut bad);
            bw.write_bits(1, 1); // BFINAL = 1
            bw.write_bits(2, 2); // BTYPE = 10
            bw.write_bits(1, 5); // HLIT = 258 (symbols 0..=257)
            bw.write_bits(31, 5); // HDIST = 32
            bw.write_bits(15, 4); // HCLEN = 19

            // CL symbols: 18->1 (code 0), 0->2 (code 10 -> LSB 01), 1->3 (110 -> LSB 011), 2->3 (111)
            let mut cl_len = [0u8; 19];
            cl_len[18] = 1;
            cl_len[0] = 2;
            cl_len[1] = 3;
            cl_len[2] = 3;
            for &sym in &CL_ORDER {
                bw.write_bits(u32::from(cl_len[sym]), 3);
            }
            let write_cl_0 = |bw: &mut BitWriter<'_>| bw.write_bits(0b01, 2);
            let write_cl_1 = |bw: &mut BitWriter<'_>| bw.write_bits(0b011, 3);
            let write_cl_2 = |bw: &mut BitWriter<'_>| bw.write_bits(0b111, 3);
            let write_cl_18_zeros = |bw: &mut BitWriter<'_>, count: u32| {
                bw.write_bits(0, 1);
                bw.write_bits(count - 11, 7);
            };

            // Lit/len: 65('A') -> len 1 (code 0), 256(EOB) -> len 2 (code 10 -> LSB 01), 257(len=3) -> len 2 (code 11)
            write_cl_18_zeros(&mut bw, 65);
            write_cl_1(&mut bw);
            write_cl_18_zeros(&mut bw, 138);
            write_cl_18_zeros(&mut bw, 52);
            write_cl_2(&mut bw);
            write_cl_2(&mut bw);

            // Dist (32): dist 0 -> len 1 (code 0), dist 30 -> len 1 (code 1)
            write_cl_1(&mut bw);
            write_cl_18_zeros(&mut bw, 29);
            write_cl_1(&mut bw);
            write_cl_0(&mut bw);

            // Data: literal 'A' (0), length 257 (11), distance symbol 30 (1)
            bw.write_bits(0, 1);
            bw.write_bits(0b11, 2);
            bw.write_bits(1, 1);
            bw.align_byte();
        }
        assert_eq!(
            ZlibDecoder::decompress_oneshot(&bad, 1024),
            Err(ZlibError::BadStream)
        );
    }
}

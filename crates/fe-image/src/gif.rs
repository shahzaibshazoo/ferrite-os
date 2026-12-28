//! GIF, including animation.

use crate::error::{Error, Result};
use crate::image::{Image, opaque};
use crate::limits::{Budget, Limits};
use crate::util::Reader;
use alloc::boxed::Box;
use alloc::vec::Vec;

/// One picture of an animation, as it looks on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The whole canvas at this moment.
    pub image: Image,
    /// How long the file asks to show it, in milliseconds. Many files say 0
    /// and mean "quickly", see [`Frame::display_delay_ms`].
    pub delay_ms: u32,
}

impl Frame {
    /// The delay to use for playing: like web browsers, anything below 20 ms
    /// becomes 100 ms.
    pub fn display_delay_ms(&self) -> u32 {
        display_delay(self.delay_ms)
    }
}

fn display_delay(ms: u32) -> u32 {
    if ms < 20 { 100 } else { ms }
}

/// All frames of a picture, see [`decode_animation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Animation {
    /// Width of every frame.
    pub width: u32,
    /// Height of every frame.
    pub height: u32,
    /// At least one frame.
    pub frames: Vec<Frame>,
    /// How often to play the frames, `None` for forever.
    pub plays: Option<u32>,
    /// The file is incomplete.
    pub truncated: bool,
}

#[derive(Clone, Copy)]
struct Control {
    disposal: u8,
    delay_ms: u32,
    transparent: Option<u8>,
}

#[derive(Clone, Copy)]
struct Rect {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

struct ImageBlock<'a> {
    rect: Rect,
    interlaced: bool,
    local: Option<&'a [u8]>,
    min_code_size: u8,
}

enum Block<'a> {
    Control(Control),
    Plays(Option<u32>),
    Image(ImageBlock<'a>),
    Trailer,
    Ignored,
}

/// Skips data sub-blocks up to the terminator. `None` when the file ends first.
fn skip_sub_blocks(r: &mut Reader) -> Option<()> {
    loop {
        let len = r.u8()?;
        if len == 0 {
            return Some(());
        }
        r.bytes(usize::from(len))?;
    }
}

/// The next block, `None` when the file ends inside it. For an image block the
/// reader is left at the start of its compressed data.
fn next_block<'a>(r: &mut Reader<'a>) -> Result<Option<Block<'a>>> {
    let Some(kind) = r.u8() else {
        return Ok(None);
    };
    Ok(match kind {
        0x3B => Some(Block::Trailer),
        // Some writers pad between blocks.
        0x00 => Some(Block::Ignored),
        0x21 => extension(r),
        0x2C => image_block(r),
        _ => return Err(Error::Damaged("unknown block")),
    })
}

fn extension<'a>(r: &mut Reader<'a>) -> Option<Block<'a>> {
    let label = r.u8()?;
    let mut block = Block::Ignored;
    let mut first = *r;
    match label {
        0xF9 => {
            if let Some([4, flags, lo, hi, color]) = first.array() {
                block = Block::Control(Control {
                    disposal: flags >> 2 & 7,
                    delay_ms: u32::from(u16::from_le_bytes([lo, hi])) * 10,
                    transparent: (flags & 1 != 0).then_some(color),
                });
            }
        }
        0xFF => {
            let name = first.array::<12>();
            if matches!(&name, Some(n) if n == b"\x0BNETSCAPE2.0" || n == b"\x0BANIMEXTS1.0")
                && let Some([3, 1, lo, hi]) = first.array()
            {
                let count = u32::from(u16::from_le_bytes([lo, hi]));
                block = Block::Plays((count != 0).then_some(count + 1));
            }
        }
        _ => {}
    }
    skip_sub_blocks(r)?;
    Some(block)
}

fn image_block<'a>(r: &mut Reader<'a>) -> Option<Block<'a>> {
    let mut side = || r.u16_le().map(usize::from);
    let rect = Rect {
        left: side()?,
        top: side()?,
        width: side()?,
        height: side()?,
    };
    let flags = r.u8()?;
    let local = if flags & 0x80 != 0 {
        Some(r.bytes(3 * (2 << (flags & 7)))?)
    } else {
        None
    };
    Some(Block::Image(ImageBlock {
        rect,
        interlaced: flags & 0x40 != 0,
        local,
        min_code_size: r.u8()?,
    }))
}

struct Screen<'a> {
    width: u32,
    height: u32,
    global: Option<&'a [u8]>,
    /// Position of the first block.
    start: usize,
}

fn read_screen(data: &[u8]) -> Result<Screen<'_>> {
    let mut r = Reader::new(data);
    let header = r.array::<6>().ok_or(Error::Truncated)?;
    if &header != b"GIF87a" && &header != b"GIF89a" {
        return Err(Error::UnknownFormat);
    }
    let (Some(width), Some(height), Some([flags, _background, _aspect])) =
        (r.u16_le(), r.u16_le(), r.array())
    else {
        return Err(Error::Truncated);
    };
    let global = if flags & 0x80 != 0 {
        Some(r.bytes(3 * (2 << (flags & 7))).ok_or(Error::Truncated)?)
    } else {
        None
    };
    let mut screen = Screen {
        width: u32::from(width),
        height: u32::from(height),
        global,
        start: r.pos(),
    };
    // Without a screen size the first frame defines it.
    if screen.width == 0 || screen.height == 0 {
        loop {
            match next_block(&mut r)?.ok_or(Error::Truncated)? {
                Block::Image(image) => {
                    screen.width = (image.rect.left + image.rect.width) as u32;
                    screen.height = (image.rect.top + image.rect.height) as u32;
                    break;
                }
                Block::Trailer => return Err(Error::Damaged("no picture")),
                _ => {}
            }
        }
    }
    Ok(screen)
}

pub(crate) fn probe(data: &[u8]) -> Result<(u32, u32)> {
    let screen = read_screen(data)?;
    Ok((screen.width, screen.height))
}

/// Bytes spread over data sub-blocks.
struct SubBlocks<'r, 'a> {
    r: &'r mut Reader<'a>,
    block: &'a [u8],
    terminated: bool,
    truncated: bool,
}

impl SubBlocks<'_, '_> {
    fn next(&mut self) -> Option<u8> {
        loop {
            if let Some((&byte, rest)) = self.block.split_first() {
                self.block = rest;
                return Some(byte);
            }
            if self.terminated || self.truncated {
                return None;
            }
            match self.r.u8() {
                Some(0) => self.terminated = true,
                Some(len) => {
                    let have = usize::from(len).min(self.r.rest().len());
                    self.truncated = have < usize::from(len);
                    self.block = self.r.bytes(have).unwrap_or(&[]);
                }
                None => self.truncated = true,
            }
        }
    }

    /// Consumes what is left so that the reader stands behind the terminator.
    fn finish(mut self) -> bool {
        if !self.terminated && !self.truncated {
            self.truncated = skip_sub_blocks(self.r).is_none();
        }
        !self.truncated
    }
}

/// Black, white, then black.
const NO_TABLE: [u8; 768] = {
    let mut t = [0; 768];
    (t[3], t[4], t[5]) = (255, 255, 255);
    t
};

const TABLE: usize = 4096;

/// The string table of LZW: every code is a previous code plus one byte.
struct Lzw {
    prefix: [u16; TABLE],
    suffix: [u8; TABLE],
    first: [u8; TABLE],
    len: [u16; TABLE],
}

impl Lzw {
    fn new() -> Box<Lzw> {
        Box::new(Lzw {
            prefix: [0; TABLE],
            suffix: [0; TABLE],
            first: [0; TABLE],
            len: [0; TABLE],
        })
    }

    /// Decompresses into `out` and returns how many bytes were written.
    fn decode(&mut self, data: &mut SubBlocks, min_size: u8, out: &mut [u8]) -> Result<usize> {
        if !(2..=8).contains(&min_size) {
            return Err(Error::Damaged("code size"));
        }
        let clear = 1usize << min_size;
        let end = clear + 1;
        for i in 0..clear {
            self.suffix[i] = i as u8;
            self.first[i] = i as u8;
            self.len[i] = 1;
        }
        let start_size = u32::from(min_size) + 1;
        let (mut size, mut next) = (start_size, clear + 2);
        let mut prev = None;
        let (mut acc, mut bits) = (0u32, 0u32);
        let mut filled = 0;

        while filled < out.len() {
            while bits < size {
                let Some(byte) = data.next() else {
                    return Ok(filled);
                };
                acc |= u32::from(byte) << bits;
                bits += 8;
            }
            let code = (acc & ((1 << size) - 1)) as usize;
            acc >>= size;
            bits -= size;

            if code == clear {
                (size, next, prev) = (start_size, clear + 2, None);
                continue;
            }
            if code == end {
                break;
            }
            match prev {
                None if code >= clear => return Err(Error::Damaged("compressed data")),
                None => {}
                Some(prev) => {
                    // The only unknown code allowed is the one being defined.
                    if code > next || code >= TABLE {
                        return Err(Error::Damaged("compressed data"));
                    }
                    if next < TABLE {
                        let source = if code == next { prev } else { code };
                        self.prefix[next] = prev as u16;
                        self.suffix[next] = self.first[source];
                        self.first[next] = self.first[prev];
                        self.len[next] = self.len[prev].saturating_add(1);
                        next += 1;
                        if next == 1 << size && size < 12 {
                            size += 1;
                        }
                    }
                }
            }
            // Strings are written back to front along the prefix chain.
            let len = usize::from(self.len[code]);
            let mut c = code;
            for i in (0..len).rev() {
                if let Some(slot) = out.get_mut(filled + i) {
                    *slot = self.suffix[c];
                }
                c = usize::from(self.prefix[c]);
            }
            filled = out.len().min(filled + len);
            prev = Some(code);
        }
        Ok(filled)
    }
}

/// Reads an animation one frame at a time, which needs far less memory than
/// [`decode_animation`].
///
/// ```no_run
/// # fn play(data: &[u8]) -> fe_image::Result<()> {
/// let mut gif = fe_image::GifDecoder::new(data, &fe_image::Limits::default())?;
/// while let Some(delay_ms) = gif.next_frame()? {
///     let picture = gif.canvas();
///     // Show `picture` for `delay_ms`.
/// }
/// # Ok(())
/// # }
/// ```
pub struct GifDecoder<'a> {
    r: Reader<'a>,
    start: usize,
    global: Option<&'a [u8]>,
    limits: Limits,
    budget: Budget,
    canvas: Image,
    /// Copy of the canvas for frames that are undone afterwards.
    saved: Vec<u32>,
    /// Color numbers of the current frame.
    indices: Vec<u8>,
    lzw: Box<Lzw>,
    /// How to clean up the previous frame before the next one.
    dispose: Option<(u8, Rect)>,
    plays: Option<u32>,
    frames: u32,
    done: bool,
    truncated: bool,
}

impl<'a> GifDecoder<'a> {
    /// Reads the header. No frame is decoded yet and the canvas is transparent.
    pub fn new(data: &'a [u8], limits: &Limits) -> Result<GifDecoder<'a>> {
        let screen = read_screen(data)?;
        limits.check_size(screen.width, screen.height)?;
        let mut budget = Budget::new(limits);
        let canvas = Image::alloc(screen.width, screen.height, &mut budget)?;
        let mut r = Reader::new(data);
        r.seek(screen.start).ok_or(Error::Truncated)?;
        Ok(GifDecoder {
            r,
            start: screen.start,
            global: screen.global,
            limits: *limits,
            budget,
            canvas,
            saved: Vec::new(),
            indices: Vec::new(),
            lzw: Lzw::new(),
            dispose: None,
            plays: Some(1),
            frames: 0,
            done: false,
            truncated: false,
        })
    }

    /// The picture as it looks after the last call to
    /// [`next_frame`](Self::next_frame).
    pub fn canvas(&self) -> &Image {
        &self.canvas
    }

    /// How often to play the animation, `None` for forever. Known once the
    /// first frame has been read.
    pub fn plays(&self) -> Option<u32> {
        self.plays
    }

    /// True once the file turned out to be incomplete.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Starts again with the first frame.
    pub fn rewind(&mut self) {
        // The start position was inside the data when the decoder was made.
        let _ = self.r.seek(self.start);
        self.canvas.pixels.fill(0);
        self.dispose = None;
        self.frames = 0;
        self.done = false;
        self.truncated = false;
    }

    fn end(&mut self, truncated: bool) -> Result<Option<u32>> {
        self.done = true;
        self.truncated |= truncated;
        if self.frames > 0 {
            Ok(None)
        } else if self.truncated {
            Err(Error::Truncated)
        } else {
            Err(Error::Damaged("no picture"))
        }
    }

    /// Draws the next frame onto the canvas and returns its delay in
    /// milliseconds, raised to 100 when the file asks for less than 20. Returns
    /// `None` after the last frame.
    pub fn next_frame(&mut self) -> Result<Option<u32>> {
        Ok(self.advance()?.map(display_delay))
    }

    /// Like `next_frame`, with the delay as the file states it.
    fn advance(&mut self) -> Result<Option<u32>> {
        let result = self.read_frame();
        // Behind a broken place there is nothing that can be trusted.
        self.done |= result.is_err();
        result
    }

    fn read_frame(&mut self) -> Result<Option<u32>> {
        if self.done {
            return Ok(None);
        }
        let mut control = Control {
            disposal: 0,
            delay_ms: 0,
            transparent: None,
        };
        loop {
            let Some(block) = next_block(&mut self.r)? else {
                return self.end(true);
            };
            match block {
                Block::Control(c) => control = c,
                Block::Plays(p) => self.plays = p,
                Block::Ignored => {}
                Block::Trailer => return self.end(false),
                Block::Image(image) => {
                    return match self.draw(&image, control)? {
                        true => Ok(Some(control.delay_ms)),
                        false => self.end(true),
                    };
                }
            }
        }
    }

    /// Applies the disposal of the frame before.
    fn clean_up(&mut self) {
        match self.dispose.take() {
            Some((2, rect)) => {
                let width = self.canvas.width as usize;
                for line in self
                    .canvas
                    .pixels
                    .chunks_exact_mut(width)
                    .skip(rect.top)
                    .take(rect.height)
                {
                    let from = rect.left.min(width);
                    let to = (rect.left + rect.width).min(width);
                    line[from..to].fill(0);
                }
            }
            Some((3, _)) => self.canvas.pixels.copy_from_slice(&self.saved),
            _ => {}
        }
    }

    /// Decodes and composes one frame. False when the file ends before the
    /// frame has any pixel.
    fn draw(&mut self, image: &ImageBlock, control: Control) -> Result<bool> {
        let rect = image.rect;
        let size = self
            .limits
            .check_size(rect.width as u32, rect.height as u32)?;
        if size > self.indices.len() {
            self.budget.release::<u8>(self.indices.len());
            self.indices = Vec::new();
            self.indices = self.budget.vec(size, 0)?;
        }
        // A file without any table is allowed, and common for tiny invisible
        // pictures. The standard leaves the colours to the reader.
        let palette = image.local.or(self.global).unwrap_or(&NO_TABLE);

        let mut data = SubBlocks {
            r: &mut self.r,
            block: &[],
            terminated: false,
            truncated: false,
        };
        let filled = self
            .lzw
            .decode(&mut data, image.min_code_size, &mut self.indices[..size])?;
        let whole = data.finish();
        if !whole {
            self.done = true;
            self.truncated = true;
            if filled == 0 {
                return Ok(false);
            }
        }
        // Missing pixels stay as they were.
        self.truncated |= filled < size;

        self.clean_up();
        if control.disposal == 3 {
            if self.saved.is_empty() {
                self.saved = self.budget.vec(self.canvas.pixels.len(), 0)?;
            }
            self.saved.copy_from_slice(&self.canvas.pixels);
        }
        self.dispose = Some((control.disposal, rect));

        let mut colors = [None; 256];
        for (entry, c) in colors.iter_mut().zip(palette.as_chunks::<3>().0) {
            *entry = Some(opaque(c[0], c[1], c[2]));
        }
        if let Some(t) = control.transparent {
            colors[usize::from(t)] = Some(0);
        }

        // Interlaced frames store every eighth row first, then fill the gaps.
        let passes: &[(usize, usize)] = if image.interlaced {
            &[(0, 8), (4, 8), (2, 4), (1, 2)]
        } else {
            &[(0, 1)]
        };
        let rows = passes
            .iter()
            .flat_map(|&(first, step)| (first..rect.height).step_by(step));
        let width = self.canvas.width as usize;
        let height = self.canvas.height as usize;
        for (line, y) in self.indices[..filled].chunks(rect.width).zip(rows) {
            let y = rect.top + y;
            for (x, &index) in (rect.left..).zip(line) {
                let color = colors[usize::from(index)].ok_or(Error::Damaged("colour number"))?;
                // Transparent pixels leave the canvas alone.
                if color != 0 && x < width && y < height {
                    self.canvas.pixels[y * width + x] = color;
                }
            }
        }
        self.frames = self.frames.saturating_add(1);
        Ok(true)
    }
}

pub(crate) fn decode(data: &[u8], limits: &Limits) -> Result<(Image, bool)> {
    let mut gif = GifDecoder::new(data, limits)?;
    if gif.advance()?.is_none() {
        return Err(Error::Damaged("no picture"));
    }
    // Walk over the rest to learn whether the file is complete.
    while !gif.done {
        match next_block(&mut gif.r)? {
            None => gif.truncated = true,
            Some(Block::Trailer) => break,
            Some(Block::Image(_)) if skip_sub_blocks(&mut gif.r).is_none() => {
                gif.truncated = true;
            }
            Some(_) => continue,
        }
        if gif.truncated {
            break;
        }
    }
    Ok((gif.canvas, gif.truncated))
}

/// Decodes every frame. For still formats this gives one frame with delay 0.
///
/// Fails with [`Error::TooLarge`] when the frames together exceed
/// [`Limits::max_memory`] or [`Limits::max_frames`]. [`GifDecoder`] can still
/// play such a file.
pub fn decode_animation(data: &[u8], limits: &Limits) -> Result<Animation> {
    if crate::detect(data) != Some(crate::Format::Gif) {
        let decoded = crate::decode(data, limits)?;
        let mut frames = Vec::new();
        frames.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        let (width, height) = (decoded.image.width, decoded.image.height);
        frames.push(Frame {
            image: decoded.image,
            delay_ms: 0,
        });
        return Ok(Animation {
            width,
            height,
            frames,
            plays: Some(1),
            truncated: decoded.truncated,
        });
    }

    let mut gif = GifDecoder::new(data, limits)?;
    let mut frames: Vec<Frame> = Vec::new();
    while let Some(delay_ms) = gif.advance()? {
        if frames.len() >= limits.max_frames as usize {
            return Err(Error::TooLarge);
        }
        let mut image = Image {
            width: gif.canvas.width,
            height: gif.canvas.height,
            pixels: gif.budget.vec(gif.canvas.pixels.len(), 0)?,
        };
        image.pixels.copy_from_slice(&gif.canvas.pixels);
        frames.try_reserve(1).map_err(|_| Error::OutOfMemory)?;
        frames.push(Frame { image, delay_ms });
    }
    Ok(Animation {
        width: gif.canvas.width,
        height: gif.canvas.height,
        frames,
        plays: gif.plays,
        truncated: gif.truncated,
    })
}

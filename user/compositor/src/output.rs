//! Screen output backends and frame timing statistics.

use fe_display::Size;
use fe_gfx::{Rect, Surface};
use fe_ulib::display::{Framebuffer, Rect as AbiRect};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, Result};

/// Cumulative and recent frame timing measurements.
#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    /// Total frames presented.
    pub frames: u64,
    /// Duration of the most recent compose pass in microseconds.
    pub last_compose_us: u64,
    /// Duration of the most recent front-buffer copy and flush in microseconds.
    pub last_flush_us: u64,
    /// Sum of compose durations in microseconds.
    pub total_compose_us: u64,
    /// Sum of flush durations in microseconds.
    pub total_flush_us: u64,
    /// Maximum single-frame total duration in microseconds.
    pub max_frame_us: u64,
    /// Total damaged pixels presented on the last frame.
    pub last_damaged_pixels: u64,
}

impl FrameStats {
    /// Records one completed frame.
    pub fn record(&mut self, compose: Duration, flush: Duration, damaged_pixels: u64) {
        let c = compose.as_micros() as u64;
        let f = flush.as_micros() as u64;
        self.frames += 1;
        self.last_compose_us = c;
        self.last_flush_us = f;
        self.total_compose_us += c;
        self.total_flush_us += f;
        let total = c + f;
        if total > self.max_frame_us {
            self.max_frame_us = total;
        }
        self.last_damaged_pixels = damaged_pixels;
    }

    /// Average total frame time in microseconds.
    pub fn avg_frame_us(&self) -> u64 {
        (self.total_compose_us + self.total_flush_us)
            .checked_div(self.frames)
            .unwrap_or(0)
    }
}

/// Screen destination for finished back-buffer rectangles.
pub enum Output {
    /// Hardware framebuffer via `fe-ulib`.
    Framebuffer(Framebuffer),
    /// In-memory front buffer used in headless mode or when no display device exists.
    Memory(MemoryOutput),
}

/// Headless/fallback front buffer that mirrors damage-only presentation.
#[derive(Debug)]
pub struct MemoryOutput {
    /// Presented front-buffer surface.
    pub surface: Surface<'static>,
    /// Number of non-empty presentation flushes.
    pub flush_count: u64,
    /// Damage rectangles copied on the last flush.
    pub last_flushed: Vec<Rect>,
}

impl MemoryOutput {
    /// Allocates a new zeroed memory output surface of `width` by `height`.
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let surface = Surface::try_new(width as i32, height as i32).ok_or(Errno::ENOMEM)?;
        Ok(Self {
            surface,
            flush_count: 0,
            last_flushed: Vec::new(),
        })
    }
}

impl Output {
    /// Opens the hardware framebuffer unless `headless` is set, falling back to
    /// a memory buffer when `Framebuffer::open` reports `ENODEV`.
    pub fn open(requested: Size, headless: bool) -> Result<Self> {
        if !headless {
            match Framebuffer::open() {
                Ok(mut fb) => {
                    // Verify mapping works before committing to framebuffer output.
                    if fb.map().is_ok() {
                        return Ok(Output::Framebuffer(fb));
                    }
                }
                Err(Errno::ENODEV) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Output::Memory(MemoryOutput::new(
            requested.width,
            requested.height,
        )?))
    }

    /// Creates a memory-backed output of the given size.
    pub fn memory(width: u32, height: u32) -> Result<Self> {
        Ok(Output::Memory(MemoryOutput::new(width, height)?))
    }

    /// Current screen size in pixels.
    pub fn size(&self) -> Size {
        match self {
            Output::Framebuffer(fb) => {
                let info = fb.info();
                Size::new(info.width, info.height)
            }
            Output::Memory(mem) => {
                Size::new(mem.surface.width() as u32, mem.surface.height() as u32)
            }
        }
    }

    /// Copies only the specified damaged rectangles from `back` to the output
    /// front buffer and flushes them to the screen.
    pub fn present(&mut self, back: &Surface<'_>, damage: &[Rect]) -> Result<u64> {
        if damage.is_empty() {
            return Ok(0);
        }
        let bounds = back.bounds();
        let mut clipped: Vec<Rect> = Vec::with_capacity(damage.len());
        let mut pixels: u64 = 0;
        for &r in damage {
            let c = r.intersect(bounds);
            if !c.is_empty() {
                pixels += c.area() as u64;
                clipped.push(c);
            }
        }
        if clipped.is_empty() {
            return Ok(0);
        }

        match self {
            Output::Framebuffer(fb) => {
                let info = fb.info();
                let stride = fb.stride_pixels();
                let fb_w = info.width as i32;
                let fb_h = info.height as i32;
                let dst_slice = fb.map()?;
                let mut abi_rects = Vec::with_capacity(clipped.len());
                for &r in &clipped {
                    let area = r.intersect(Rect::from_size(fb_w, fb_h));
                    if area.is_empty() {
                        continue;
                    }
                    let x0 = area.x as usize;
                    let w = area.w as usize;
                    for y in area.y..area.bottom() {
                        let src_row = back.row(y);
                        let dst_start = y as usize * stride + x0;
                        if dst_start + w <= dst_slice.len() && x0 + w <= src_row.len() {
                            dst_slice[dst_start..dst_start + w]
                                .copy_from_slice(&src_row[x0..x0 + w]);
                        }
                    }
                    abi_rects.push(AbiRect::from(area));
                }
                fb.flush(&abi_rects)?;
            }
            Output::Memory(mem) => {
                let src_img = back.image();
                for &r in &clipped {
                    mem.surface.copy_from(&src_img, r, r.x, r.y);
                }
                mem.flush_count += 1;
                mem.last_flushed = clipped;
            }
        }
        Ok(pixels)
    }

    /// Returns a reference to the memory front buffer if using memory output.
    pub fn memory_surface(&self) -> Option<&Surface<'static>> {
        match self {
            Output::Memory(mem) => Some(&mem.surface),
            Output::Framebuffer(_) => None,
        }
    }

    /// Returns memory output metadata if using memory output.
    pub fn memory_output(&self) -> Option<&MemoryOutput> {
        match self {
            Output::Memory(mem) => Some(mem),
            Output::Framebuffer(_) => None,
        }
    }
}

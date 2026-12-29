//! The screen: a frame buffer from the firmware, or ordinary memory when no monitor is connected.

use super::board;
use crate::arch::dsb_st;
use crate::file::File;
use crate::mm::paging::Prot;
use crate::mm::space::{AddressSpace, Backing, MappingCount, SharedMemory};
use crate::mm::{PAGE_SIZE, phys_to_virt};
use crate::sync::{Sleep, SleepLock};
use crate::user::calls::Call;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use fe_abi::fs::{FileType, Stat};
use fe_abi::sys::{FbInfo, GID_VIDEO};
use fe_abi::{Errno, Result};
use fe_bcm::{ChannelOrder, Display, FrameBuffer, ModeRequest, Size};
use fe_vfs::Perm;

const DEFAULT: Size = Size {
    width: 1280,
    height: 720,
};
/// More pixels would make a system that draws with the processor slow.
const LARGEST: Size = Size {
    width: 1920,
    height: 1200,
};

enum Memory {
    /// From the firmware, shown on the monitor.
    Firmware(u64),
    /// Firmware display whose previous physical buffer was invalidated and could not be restored.
    /// Unmappable until a subsequent `set_mode` succeeds.
    FirmwareLost,
    /// Seen only through the remote desktop.
    Ordinary(Arc<SharedMemory>),
}

struct Screen {
    info: FbInfo,
    memory: Memory,
    /// Counts active user-space areas mapping this buffer so mode changes return EBUSY while any exist.
    mappings: MappingCount,
}

static SCREEN: SleepLock<Option<Screen>> = SleepLock::new(None);

/// Lock-free snapshot of the firmware framebuffer for boot and panic HDMI text output.
static CONSOLE_BASE: AtomicUsize = AtomicUsize::new(0);
static CONSOLE_WIDTH: AtomicU32 = AtomicU32::new(0);
static CONSOLE_HEIGHT: AtomicU32 = AtomicU32::new(0);
static CONSOLE_STRIDE: AtomicU32 = AtomicU32::new(0);
static CONSOLE_ACTIVE: AtomicBool = AtomicBool::new(false);
static CONSOLE_COL: AtomicU32 = AtomicU32::new(0);
static CONSOLE_ROW: AtomicU32 = AtomicU32::new(0);

/// Minimal 8x8 ASCII bitmap font (0x20..=0x7E) for HDMI boot and panic messages.
const FONT_W: u32 = 8;
const FONT_H: u32 = 8;

fn glyph_row(ch: u8, row: usize) -> u8 {
    // Compact 5x7 glyphs centered in 8x8 cells, covering ASCII 0x20..=0x7E.
    const GLYPHS: [[u8; 7]; 95] = [
        [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // ' '
        [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18], // '!'
        [0x6C, 0x6C, 0x24, 0x00, 0x00, 0x00, 0x00], // '"'
        [0x6C, 0xFE, 0x6C, 0x6C, 0xFE, 0x6C, 0x00], // '#'
        [0x18, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x18], // '$'
        [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00], // '%'
        [0x38, 0x6C, 0x38, 0x76, 0xDC, 0xCC, 0x76], // '&'
        [0x18, 0x18, 0x30, 0x00, 0x00, 0x00, 0x00], // '''
        [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C], // '('
        [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30], // ')'
        [0x00, 0x66, 0x3C, 0xFF, 0x3C, 0x66, 0x00], // '*'
        [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00], // '+'
        [0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30], // ','
        [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00], // '-'
        [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18], // '.'
        [0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x00], // '/'
        [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C], // '0'
        [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E], // '1'
        [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E], // '2'
        [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C], // '3'
        [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C], // '4'
        [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C], // '5'
        [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C], // '6'
        [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30], // '7'
        [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C], // '8'
        [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38], // '9'
        [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00], // ':'
        [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30], // ';'
        [0x06, 0x0C, 0x18, 0x30, 0x18, 0x0C, 0x06], // '<'
        [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00], // '='
        [0x60, 0x30, 0x18, 0x0C, 0x18, 0x30, 0x60], // '>'
        [0x3C, 0x66, 0x0C, 0x18, 0x18, 0x00, 0x18], // '?'
        [0x3C, 0x66, 0x6E, 0x6A, 0x6E, 0x60, 0x3C], // '@'
        [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66], // 'A'
        [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C], // 'B'
        [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C], // 'C'
        [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78], // 'D'
        [0x7E, 0x60, 0x60, 0x7C, 0x60, 0x60, 0x7E], // 'E'
        [0x7E, 0x60, 0x60, 0x7C, 0x60, 0x60, 0x60], // 'F'
        [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E], // 'G'
        [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66], // 'H'
        [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C], // 'I'
        [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38], // 'J'
        [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66], // 'K'
        [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E], // 'L'
        [0x63, 0x77, 0x7F, 0x6B, 0x63, 0x63, 0x63], // 'M'
        [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66], // 'N'
        [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C], // 'O'
        [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60], // 'P'
        [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36], // 'Q'
        [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66], // 'R'
        [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C], // 'S'
        [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18], // 'T'
        [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C], // 'U'
        [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x18], // 'V'
        [0x63, 0x63, 0x63, 0x6B, 0x7F, 0x77, 0x63], // 'W'
        [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66], // 'X'
        [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18], // 'Y'
        [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E], // 'Z'
        [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C], // '['
        [0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x00], // '\'
        [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C], // ']'
        [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00], // '^'
        [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7E], // '_'
        [0x30, 0x18, 0x0C, 0x00, 0x00, 0x00, 0x00], // '`'
        [0x00, 0x00, 0x3C, 0x06, 0x3E, 0x66, 0x3E], // 'a'
        [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x7C], // 'b'
        [0x00, 0x00, 0x3C, 0x60, 0x60, 0x60, 0x3C], // 'c'
        [0x06, 0x06, 0x3E, 0x66, 0x66, 0x66, 0x3E], // 'd'
        [0x00, 0x00, 0x3C, 0x66, 0x7E, 0x60, 0x3C], // 'e'
        [0x1C, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x30], // 'f'
        [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06], // 'g'
        [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x66], // 'h'
        [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3C], // 'i'
        [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x6C, 0x38], // 'j'
        [0x60, 0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66], // 'k'
        [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C], // 'l'
        [0x00, 0x00, 0x66, 0x7F, 0x6B, 0x63, 0x63], // 'm'
        [0x00, 0x00, 0x7C, 0x66, 0x66, 0x66, 0x66], // 'n'
        [0x00, 0x00, 0x3C, 0x66, 0x66, 0x66, 0x3C], // 'o'
        [0x00, 0x00, 0x7C, 0x66, 0x66, 0x7C, 0x60], // 'p'
        [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06], // 'q'
        [0x00, 0x00, 0x7C, 0x66, 0x60, 0x60, 0x60], // 'r'
        [0x00, 0x00, 0x3E, 0x60, 0x3C, 0x06, 0x7C], // 's'
        [0x30, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x1C], // 't'
        [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3E], // 'u'
        [0x00, 0x00, 0x66, 0x66, 0x66, 0x3C, 0x18], // 'v'
        [0x00, 0x00, 0x63, 0x63, 0x6B, 0x7F, 0x36], // 'w'
        [0x00, 0x00, 0x66, 0x3C, 0x18, 0x3C, 0x66], // 'x'
        [0x00, 0x00, 0x66, 0x66, 0x66, 0x3E, 0x0C], // 'y'
        [0x00, 0x00, 0x7E, 0x0C, 0x18, 0x30, 0x7E], // 'z'
        [0x0E, 0x18, 0x18, 0x70, 0x18, 0x18, 0x0E], // '{'
        [0x18, 0x18, 0x18, 0x00, 0x18, 0x18, 0x18], // '|'
        [0x70, 0x18, 0x18, 0x0E, 0x18, 0x18, 0x70], // '}'
        [0x32, 0x4C, 0x00, 0x00, 0x00, 0x00, 0x00], // '~'
    ];
    if row >= 7 {
        return 0;
    }
    let idx = if (0x20..=0x7E).contains(&ch) {
        (ch - 0x20) as usize
    } else {
        (b'?' - 0x20) as usize
    };
    GLYPHS[idx][row]
}

fn draw_cell(base: *mut u8, stride: u32, col: u32, row: u32, ch: u8, fg: u32, bg: u32) {
    let px = col * FONT_W;
    let py = row * FONT_H;
    for gy in 0..FONT_H {
        let bits = glyph_row(ch, gy as usize);
        let line_off = (py + gy) as usize * stride as usize + px as usize * 4;
        for gx in 0..FONT_W {
            let color = if (bits & (0x80 >> gx)) != 0 { fg } else { bg };
            // SAFETY: caller guarantees (col, row) is within (width/8, height/8) of `base`.
            unsafe {
                (base.add(line_off + gx as usize * 4) as *mut u32).write_volatile(color);
            }
        }
    }
}

fn clear_row(base: *mut u8, width: u32, stride: u32, row: u32, bg: u32) {
    let py = row * FONT_H;
    for gy in 0..FONT_H {
        let line_off = (py + gy) as usize * stride as usize;
        for px in 0..width {
            // SAFETY: caller guarantees row is within height/8 of `base`.
            unsafe {
                (base.add(line_off + px as usize * 4) as *mut u32).write_volatile(bg);
            }
        }
    }
}

pub(crate) struct ConsoleSurface {
    pub base: *mut u8,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub fg: u32,
    pub bg: u32,
}

/// Renders `text` into a 32-bit XRGB/ARGB pixel buffer at `(col, row)`, returning updated `(col, row)`.
pub(crate) fn render_text_to_fb(fb: &ConsoleSurface, col: &mut u32, row: &mut u32, text: &[u8]) {
    let cols = fb.width / FONT_W;
    let rows = fb.height / FONT_H;
    if cols == 0 || rows == 0 {
        return;
    }
    for &b in text {
        match b {
            b'\r' => *col = 0,
            b'\n' => {
                *col = 0;
                *row = (*row + 1) % rows;
                clear_row(fb.base, fb.width, fb.stride, *row, fb.bg);
            }
            b'\t' => {
                let next = (*col + 4) & !3;
                while *col < next && *col < cols {
                    draw_cell(fb.base, fb.stride, *col, *row, b' ', fb.fg, fb.bg);
                    *col += 1;
                }
            }
            _ => {
                if *col >= cols {
                    *col = 0;
                    *row = (*row + 1) % rows;
                    clear_row(fb.base, fb.width, fb.stride, *row, fb.bg);
                }
                draw_cell(fb.base, fb.stride, *col, *row, b, fb.fg, fb.bg);
                *col += 1;
            }
        }
    }
}

fn publish_console_fb(screen: Option<&Screen>, enable: bool) {
    match screen {
        Some(s) => match s.memory {
            Memory::Firmware(phys) => {
                CONSOLE_WIDTH.store(s.info.width, Ordering::Relaxed);
                CONSOLE_HEIGHT.store(s.info.height, Ordering::Relaxed);
                CONSOLE_STRIDE.store(s.info.stride, Ordering::Relaxed);
                CONSOLE_BASE.store(phys_to_virt(phys), Ordering::Release);
                if enable {
                    CONSOLE_COL.store(0, Ordering::Relaxed);
                    CONSOLE_ROW.store(0, Ordering::Relaxed);
                    CONSOLE_ACTIVE.store(true, Ordering::Release);
                }
            }
            Memory::FirmwareLost | Memory::Ordinary(_) => {
                CONSOLE_ACTIVE.store(false, Ordering::Release);
                CONSOLE_BASE.store(0, Ordering::Release);
            }
        },
        None => {
            CONSOLE_ACTIVE.store(false, Ordering::Release);
            CONSOLE_BASE.store(0, Ordering::Release);
        }
    }
}

/// Writes kernel log text to the firmware HDMI framebuffer during early boot or on panic.
/// Lock-free and safe to call from the panic handler after other cores have stopped.
pub fn console_write(bytes: &[u8], force_panic: bool) {
    if bytes.is_empty() {
        return;
    }
    if !force_panic && !CONSOLE_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let base = CONSOLE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let width = CONSOLE_WIDTH.load(Ordering::Relaxed);
    let height = CONSOLE_HEIGHT.load(Ordering::Relaxed);
    let stride = CONSOLE_STRIDE.load(Ordering::Relaxed);
    let mut col = CONSOLE_COL.load(Ordering::Relaxed);
    let mut row = CONSOLE_ROW.load(Ordering::Relaxed);
    let (fg, bg) = if force_panic {
        (0x00FF_5555, 0x0018_0808)
    } else {
        (0x00E6_EDF3, 0x0010_1418)
    };
    let fb = ConsoleSurface {
        base: base as *mut u8,
        width,
        height,
        stride,
        fg,
        bg,
    };
    render_text_to_fb(&fb, &mut col, &mut row, bytes);
    CONSOLE_COL.store(col, Ordering::Relaxed);
    CONSOLE_ROW.store(row, Ordering::Relaxed);
    dsb_st();
}

fn validate_firmware_fb(fb: FrameBuffer) -> Option<FrameBuffer> {
    if fb.base == 0 || !fb.base.is_multiple_of(PAGE_SIZE as u64) {
        warn!(
            "screen: firmware frame buffer base {:x} is invalid or not page aligned",
            fb.base
        );
        return None;
    }
    let info_size = fb.info().size;
    let Some(mapped) = (info_size > 0)
        .then(|| usize::try_from(info_size).ok())
        .flatten()
        .and_then(|n| n.checked_next_multiple_of(PAGE_SIZE))
    else {
        warn!(
            "screen: firmware frame buffer size {} is invalid",
            info_size
        );
        return None;
    };
    let mapped_u64 = mapped as u64;
    let bus_limit = u64::from(fe_bcm::mailbox::BUS_MASK) + 1;
    if fb.size < mapped_u64
        || !fb
            .base
            .checked_add(mapped_u64)
            .is_some_and(|end| end <= bus_limit)
    {
        warn!(
            "screen: firmware frame buffer base {:x} size {} does not cover {} mapped bytes within {:x}",
            fb.base, fb.size, mapped_u64, bus_limit
        );
        return None;
    }
    Some(fb)
}

/// Asks the firmware for a mode with the channel order that programs use.
/// Returns the raw firmware response without validating alignment or page-tail bounds so callers
/// can distinguish an invalid allocation (which invalidates the old buffer) from a pre-allocation failure.
fn firmware_mode(size: Size) -> Option<FrameBuffer> {
    let display = Display::new(board::mailbox()?);
    let mut request = ModeRequest::new(size.width, size.height);
    request.double_buffer = false;
    let mut fb = display.set_mode(&request);
    for order in [ChannelOrder::Bgr, ChannelOrder::Rgb] {
        if !matches!(&fb, Ok(f) if f.red_blue_swapped) {
            break;
        }
        request.order = order;
        fb = display.set_mode(&request);
    }
    match fb {
        Ok(f) => {
            if f.red_blue_swapped {
                warn!("screen: red and blue are swapped");
            }
            Some(f)
        }
        Err(e) => {
            warn!("screen: no frame buffer from the firmware: {e}");
            None
        }
    }
}

fn open_ordinary(size: Size) -> Result<Screen> {
    let stride = size.width.checked_mul(4).ok_or(Errno::EINVAL)?;
    let bytes = (stride as usize)
        .checked_mul(size.height as usize)
        .ok_or(Errno::EINVAL)?;
    Ok(Screen {
        info: FbInfo {
            width: size.width,
            height: size.height,
            stride,
            flags: 1,
            size: bytes as u64,
        },
        memory: Memory::Ordinary(SharedMemory::new(bytes)?),
        mappings: MappingCount::new(),
    })
}

/// Initial mode at boot: uses the firmware frame buffer when a monitor is attached, or ordinary memory otherwise.
fn open_mode(size: Size) -> Result<Screen> {
    if let Some(f) = firmware_mode(size).and_then(validate_firmware_fb) {
        return Ok(Screen {
            info: f.info(),
            memory: Memory::Firmware(f.base),
            mappings: MappingCount::new(),
        });
    }
    open_ordinary(size)
}

/// Maps `screen` into `space` while holding a mapping guard tracked by `screen.mappings`.
fn map_screen(space: &AddressSpace, screen: &Screen) -> Result<usize> {
    let backing = match &screen.memory {
        Memory::Firmware(phys) => Backing::Physical {
            phys: *phys,
            uncached: true,
        },
        Memory::FirmwareLost => return Err(Errno::ENODEV),
        Memory::Ordinary(m) => Backing::Shared(m.clone()),
    };
    let prot = Prot {
        write: true,
        exec: false,
    };
    space.map_guarded(
        None,
        screen.info.size as usize,
        Some(prot),
        backing,
        screen.mappings.guard(),
    )
}

/// Switches `*slot` to `size`. Refuses with EBUSY if any user mapping is still live.
/// When driving a firmware display, a firmware failure returns EIO and keeps the old firmware mode
/// instead of silently replacing it with ordinary memory.
fn change_mode_locked(
    slot: &mut Option<Screen>,
    size: Size,
    mut try_firmware: impl FnMut(Size) -> Option<FrameBuffer>,
) -> Result<(FbInfo, Option<Screen>)> {
    let current = slot.as_ref().ok_or(Errno::ENODEV)?;
    if current.mappings.count() > 0 {
        return Err(Errno::EBUSY);
    }
    let new = match &current.memory {
        Memory::Firmware(_) | Memory::FirmwareLost => {
            let old_size = Size {
                width: current.info.width,
                height: current.info.height,
            };
            let (new_screen, old_invalidated) = match try_firmware(size) {
                Some(f) => match validate_firmware_fb(f) {
                    Some(valid) => (
                        Some(Screen {
                            info: valid.info(),
                            memory: Memory::Firmware(valid.base),
                            mappings: MappingCount::new(),
                        }),
                        false,
                    ),
                    // Firmware allocated an unusable buffer, invalidating the old physical base.
                    None => (None, true),
                },
                None => (None, false),
            };
            match new_screen {
                Some(screen) => screen,
                None => {
                    // Attempt to re-establish a valid firmware mode. Accept any valid, page-aligned
                    // buffer the firmware returns (even if dimensions differ) so `*slot` never
                    // retains a stale physical address.
                    let restore_invalidated = match try_firmware(old_size) {
                        Some(restored) => {
                            if let Some(valid) = validate_firmware_fb(restored) {
                                let _ = slot.replace(Screen {
                                    info: valid.info(),
                                    memory: Memory::Firmware(valid.base),
                                    mappings: MappingCount::new(),
                                });
                                return Err(Errno::EIO);
                            }
                            true
                        }
                        None => false,
                    };
                    if (old_invalidated || restore_invalidated)
                        && let Some(s) = slot.as_mut()
                    {
                        // Do not keep a dangling physical address; mark unmappable until a
                        // subsequent `set_mode` succeeds.
                        s.memory = Memory::FirmwareLost;
                        publish_console_fb(None, false);
                    }
                    return Err(Errno::EIO);
                }
            }
        }
        Memory::Ordinary(_) => open_ordinary(size)?,
    };
    let info = new.info;
    let old = slot.replace(new);
    publish_console_fb(slot.as_ref(), false);
    Ok((info, old))
}

/// Size from the command line ("video=1280x720"), from the monitor, or the default.
fn first_size() -> Size {
    let asked = crate::boot_info().arg("video").and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some(Size {
            width: w.parse().ok()?,
            height: h.parse().ok()?,
        })
    });
    if let Some(s) = asked.filter(|s| s.is_usable()) {
        return s;
    }
    if board::is_emulated() {
        return DEFAULT;
    }
    let native = board::mailbox().and_then(|m| Display::new(m).native_size().ok());
    match native {
        Some(s) if s.width <= LARGEST.width && s.height <= LARGEST.height => s,
        Some(_) => Size {
            width: 1920,
            height: 1080,
        },
        None => DEFAULT,
    }
}

/// Device node `/dev/fb0` providing raw read/write access to the active screen buffer.
struct FbDevice;

impl File for FbDevice {
    fn stat(&self) -> Result<Stat> {
        let guard = SCREEN.lock();
        let s = guard.as_ref().ok_or(Errno::ENODEV)?;
        if matches!(s.memory, Memory::FirmwareLost) {
            return Err(Errno::ENODEV);
        }
        Ok(Stat {
            mode: 0o660,
            uid: 0,
            gid: GID_VIDEO,
            nlink: 1,
            size: s.info.size,
            kind: FileType::CharDev,
            ..Stat::default()
        })
    }

    fn size(&self) -> Result<u64> {
        let guard = SCREEN.lock();
        let s = guard.as_ref().ok_or(Errno::ENODEV)?;
        if matches!(s.memory, Memory::FirmwareLost) {
            return Err(Errno::ENODEV);
        }
        Ok(s.info.size)
    }

    fn read(&self, at: &mut u64, buf: &mut [u8], _how: Sleep) -> Result<usize> {
        let guard = SCREEN.lock();
        let s = guard.as_ref().ok_or(Errno::ENODEV)?;
        let total = s.info.size as usize;
        let offset = usize::try_from(*at).unwrap_or(total);
        if offset >= total {
            return Ok(0);
        }
        let n = buf.len().min(total - offset);
        let read = match &s.memory {
            Memory::Firmware(phys) => {
                let src = (phys_to_virt(*phys) + offset) as *const u8;
                // SAFETY: `offset + n <= s.info.size` and `s.memory` is held under `SCREEN`.
                unsafe { core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), n) };
                n
            }
            Memory::FirmwareLost => return Err(Errno::ENODEV),
            Memory::Ordinary(m) => m.read_at(offset, &mut buf[..n]),
        };
        *at = at.saturating_add(read as u64);
        Ok(read)
    }

    fn write(&self, at: &mut u64, buf: &[u8], _how: Sleep) -> Result<usize> {
        let guard = SCREEN.lock();
        let s = guard.as_ref().ok_or(Errno::ENODEV)?;
        let total = s.info.size as usize;
        let offset = usize::try_from(*at).unwrap_or(total);
        if offset >= total {
            return Ok(0);
        }
        let n = buf.len().min(total - offset);
        let written = match &s.memory {
            Memory::Firmware(phys) => {
                CONSOLE_ACTIVE.store(false, Ordering::Release);
                let dst = (phys_to_virt(*phys) + offset) as *mut u8;
                // SAFETY: `offset + n <= s.info.size` and `s.memory` is held under `SCREEN`.
                unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), dst, n) };
                dsb_st();
                n
            }
            Memory::FirmwareLost => return Err(Errno::ENODEV),
            Memory::Ordinary(m) => m.write_at(offset, &buf[..n]),
        };
        *at = at.saturating_add(written as u64);
        Ok(written)
    }
}

pub fn init() {
    match open_mode(first_size()) {
        Ok(s) => {
            info!(
                "screen: {} x {}{}",
                s.info.width,
                s.info.height,
                if s.info.flags & 1 != 0 {
                    ", no monitor"
                } else {
                    ""
                }
            );
            publish_console_fb(Some(&s), true);
            *SCREEN.lock() = Some(s);
            if let Err(e) = super::add("fb0", Perm::owned(0o660, 0, GID_VIDEO), |_| {
                Ok(Arc::new(FbDevice))
            }) {
                warn!("screen: /dev/fb0: {}", e.message());
            }
        }
        Err(e) => error!("screen: {}", e.message()),
    }
}

fn allowed(c: &Call) -> Result<()> {
    let i = c.process.identity();
    if i.is_root() || i.cred.in_group(GID_VIDEO) {
        Ok(())
    } else {
        Err(Errno::EACCES)
    }
}

/// FB_INFO
pub fn info(c: &Call) -> Result<usize> {
    allowed(c)?;
    let guard = SCREEN.lock();
    let s = guard.as_ref().ok_or(Errno::ENODEV)?;
    if matches!(s.memory, Memory::FirmwareLost) {
        return Err(Errno::ENODEV);
    }
    let info = s.info;
    drop(guard);
    c.space().put(c.args[0], &info).map(|()| 0)
}

/// FB_MAP
pub fn map(c: &Call) -> Result<usize> {
    allowed(c)?;
    let s = SCREEN.lock();
    let s = s.as_ref().ok_or(Errno::ENODEV)?;
    let at = map_screen(c.space(), s)?;
    // Hand display ownership to userspace; panic output still forces rendering.
    CONSOLE_ACTIVE.store(false, Ordering::Release);
    Ok(at)
}

/// FB_SETMODE. Refuses with EBUSY while any process holds a mapping of the current buffer.
pub fn set_mode(c: &Call) -> Result<usize> {
    allowed(c)?;
    let width = u32::try_from(c.args[0]).map_err(|_| Errno::EINVAL)?;
    let height = u32::try_from(c.args[1]).map_err(|_| Errno::EINVAL)?;
    let size = Size { width, height };
    if !size.is_usable() || size.width > LARGEST.width || size.height > LARGEST.height {
        return Err(Errno::EINVAL);
    }
    c.space().check_write(c.args[2], size_of::<FbInfo>())?;
    let mut s = SCREEN.lock();
    let (info, old) = change_mode_locked(&mut s, size, firmware_mode)?;
    drop(s);
    drop(old);
    c.space().put(c.args[2], &info).map(|()| 0)
}

/// FB_FLUSH. The monitor reads the memory all the time, so only the write buffers have to be emptied.
pub fn flush(c: &Call) -> Result<usize> {
    allowed(c)?;
    dsb_st();
    Ok(0)
}

/// Kernel selftest for issues 11 and 12: mapping count enforcement and firmware-failure handling.
pub(crate) fn selftest_mode_change() {
    let fake_fb = |base: u64, width: u32, height: u32| {
        let pitch = width * 4;
        let bytes = u64::from(pitch) * u64::from(height);
        FrameBuffer {
            base,
            size: bytes.next_multiple_of(PAGE_SIZE as u64),
            width,
            height,
            pitch,
            buffers: 1,
            red_blue_swapped: false,
        }
    };

    // No screen initialized -> ENODEV.
    let mut empty: Option<Screen> = None;
    let r = change_mode_locked(
        &mut empty,
        Size {
            width: 640,
            height: 480,
        },
        |_| None,
    );
    assert!(matches!(r, Err(Errno::ENODEV)));

    // Firmware-backed screen (320 x 200 = 256 KiB).
    let init_fb = fake_fb(0x1000_0000, 320, 200);
    let mut slot = Some(Screen {
        info: init_fb.info(),
        memory: Memory::Firmware(init_fb.base),
        mappings: MappingCount::new(),
    });
    let space = AddressSpace::new().expect("address space");
    let addr = map_screen(&space, slot.as_ref().unwrap()).expect("map firmware screen");
    let map_len = (init_fb.info().size as usize).next_multiple_of(PAGE_SIZE);

    // Issue 11: mapped screen refuses mode change with EBUSY without calling firmware.
    let mut fw_calls = 0usize;
    let r = change_mode_locked(
        &mut slot,
        Size {
            width: 640,
            height: 480,
        },
        |_| {
            fw_calls += 1;
            Some(fake_fb(0x1020_0000, 640, 480))
        },
    );
    assert!(matches!(r, Err(Errno::EBUSY)));
    assert_eq!(fw_calls, 0);

    // Partial unmap and protect(None) leave an area active -> still EBUSY.
    space.unmap(addr, PAGE_SIZE).expect("partial unmap");
    space
        .protect(addr + PAGE_SIZE, PAGE_SIZE, None)
        .expect("protect none");
    let r = change_mode_locked(
        &mut slot,
        Size {
            width: 640,
            height: 480,
        },
        |_| {
            fw_calls += 1;
            None
        },
    );
    assert!(matches!(r, Err(Errno::EBUSY)));
    assert_eq!(fw_calls, 0);

    // Full unmap releases the mapping guard.
    space
        .unmap(addr + PAGE_SIZE, map_len - PAGE_SIZE)
        .expect("final unmap");
    assert_eq!(slot.as_ref().unwrap().mappings.count(), 0);

    // Issue 12: firmware failure returns EIO and preserves the old firmware mode (not Ordinary).
    let r = change_mode_locked(
        &mut slot,
        Size {
            width: 640,
            height: 480,
        },
        |_| None,
    );
    assert!(matches!(r, Err(Errno::EIO)));
    {
        let kept = slot.as_ref().unwrap();
        assert_eq!(kept.info.width, 320);
        assert_eq!(kept.info.height, 200);
        assert_eq!(kept.info.flags, 0);
        assert!(matches!(kept.memory, Memory::Firmware(0x1000_0000)));
    }

    // Issue 12: firmware rejects new size but restores old size at a fresh base -> still EIO, old size kept.
    let r = change_mode_locked(
        &mut slot,
        Size {
            width: 640,
            height: 480,
        },
        |sz| {
            if sz.width == 320 && sz.height == 200 {
                Some(fake_fb(0x1040_0000, 320, 200))
            } else {
                None
            }
        },
    );
    assert!(matches!(r, Err(Errno::EIO)));
    {
        let kept = slot.as_ref().unwrap();
        assert_eq!(kept.info.width, 320);
        assert_eq!(kept.info.height, 200);
        assert_eq!(kept.info.flags, 0);
        assert!(matches!(kept.memory, Memory::Firmware(0x1040_0000)));
    }

    // validate_firmware_fb rejects zero base, zero info size, non-page-rounded size tail,
    // and ranges exceeding BUS_MASK + 1.
    assert!(validate_firmware_fb(fake_fb(0, 320, 200)).is_none());
    let zero_size = FrameBuffer {
        base: 0x1040_0000,
        size: PAGE_SIZE as u64,
        width: 320,
        height: 0,
        pitch: 320 * 4,
        buffers: 1,
        red_blue_swapped: false,
    };
    assert!(validate_firmware_fb(zero_size).is_none());
    let tail_short = FrameBuffer {
        base: 0x1040_0000,
        size: 320 * 200 * 4, // 256_000 bytes, shorter than mapped 258_048 bytes
        width: 320,
        height: 200,
        pitch: 320 * 4,
        buffers: 1,
        red_blue_swapped: false,
    };
    assert!(validate_firmware_fb(tail_short).is_none());
    let bus_limit = u64::from(fe_bcm::mailbox::BUS_MASK) + 1;
    assert!(validate_firmware_fb(fake_fb(bus_limit - PAGE_SIZE as u64, 320, 200)).is_none());
    assert!(validate_firmware_fb(fake_fb(u64::MAX - PAGE_SIZE as u64 + 1, 320, 200)).is_none());

    // Restored firmware buffer with different dimensions must still replace *slot (returning EIO)
    // so a freed physical base is never retained.
    let r = change_mode_locked(
        &mut slot,
        Size {
            width: 640,
            height: 480,
        },
        |sz| {
            if sz.width == 320 && sz.height == 200 {
                Some(fake_fb(0x1048_0000, 800, 600))
            } else {
                None
            }
        },
    );
    assert!(matches!(r, Err(Errno::EIO)));
    {
        let kept = slot.as_ref().unwrap();
        assert_eq!(kept.info.width, 800);
        assert_eq!(kept.info.height, 600);
        assert!(matches!(kept.memory, Memory::Firmware(0x1048_0000)));
    }

    // Firmware allocates an unusable (unaligned) buffer and restore fails: old physical base was
    // invalidated, so the screen must become unmappable instead of keeping a dangling address.
    let r = change_mode_locked(
        &mut slot,
        Size {
            width: 640,
            height: 480,
        },
        |sz| {
            if sz.width == 640 {
                Some(fake_fb(0x1050_0004, 640, 480))
            } else {
                None
            }
        },
    );
    assert!(matches!(r, Err(Errno::EIO)));
    assert!(matches!(
        slot.as_ref().unwrap().memory,
        Memory::FirmwareLost
    ));
    assert!(matches!(
        map_screen(&space, slot.as_ref().unwrap()),
        Err(Errno::ENODEV)
    ));

    // Succeeding firmware mode change recovers cleanly from FirmwareLost and is mappable again.
    let (info, old) = change_mode_locked(
        &mut slot,
        Size {
            width: 640,
            height: 480,
        },
        |sz| Some(fake_fb(0x1060_0000, sz.width, sz.height)),
    )
    .expect("firmware mode change");
    drop(old);
    assert_eq!(info.width, 640);
    assert_eq!(info.height, 480);
    assert_eq!(info.flags, 0);
    assert!(matches!(
        slot.as_ref().unwrap().memory,
        Memory::Firmware(0x1060_0000)
    ));
    let recovered = map_screen(&space, slot.as_ref().unwrap()).expect("map recovered firmware");
    let rec_len = (info.size as usize).next_multiple_of(PAGE_SIZE);
    space.unmap(recovered, rec_len).expect("unmap recovered");

    // Non-page-rounded firmware allocation rejected by validate_firmware_fb with failed restore
    // also marks the screen unmappable instead of retaining the freed base.
    let r = change_mode_locked(
        &mut slot,
        Size {
            width: 320,
            height: 200,
        },
        |sz| {
            if sz.width == 320 {
                Some(tail_short)
            } else {
                None
            }
        },
    );
    assert!(matches!(r, Err(Errno::EIO)));
    assert!(matches!(
        slot.as_ref().unwrap().memory,
        Memory::FirmwareLost
    ));
    assert!(matches!(
        map_screen(&space, slot.as_ref().unwrap()),
        Err(Errno::ENODEV)
    ));

    // Headless Ordinary screen: refuses change while mapped, allows resize once unmapped.
    let mut headless = Some(
        open_ordinary(Size {
            width: 320,
            height: 200,
        })
        .expect("ordinary"),
    );
    let h_addr = map_screen(&space, headless.as_ref().unwrap()).expect("map ordinary");
    let h_len = (headless.as_ref().unwrap().info.size as usize).next_multiple_of(PAGE_SIZE);
    let r = change_mode_locked(
        &mut headless,
        Size {
            width: 400,
            height: 300,
        },
        |_| None,
    );
    assert!(matches!(r, Err(Errno::EBUSY)));
    space.unmap(h_addr, h_len).expect("unmap ordinary");
    let (h_info, h_old) = change_mode_locked(
        &mut headless,
        Size {
            width: 400,
            height: 300,
        },
        |_| None,
    )
    .expect("headless resize");
    drop(h_old);
    assert_eq!(h_info.width, 400);
    assert_eq!(h_info.height, 300);
    assert_eq!(h_info.flags, 1);
    assert!(matches!(
        headless.as_ref().unwrap().memory,
        Memory::Ordinary(_)
    ));
}

//! The screen: a frame buffer from the firmware, or ordinary memory when no monitor is connected.

use super::board;
use crate::arch::dsb_st;
use crate::mm::paging::Prot;
use crate::mm::space::{Backing, SharedMemory};
use crate::sync::SleepLock;
use crate::user::calls::Call;
use alloc::sync::Arc;
use fe_abi::sys::{FbInfo, GID_VIDEO};
use fe_abi::{Errno, Result};
use fe_bcm::{ChannelOrder, Display, FrameBuffer, ModeRequest, Size};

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
    /// Seen only through the remote desktop.
    Ordinary(Arc<SharedMemory>),
}

struct Screen {
    info: FbInfo,
    memory: Memory,
}

static SCREEN: SleepLock<Option<Screen>> = SleepLock::new(None);

/// Asks the firmware for a mode with the channel order that programs use.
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

fn open_mode(size: Size) -> Result<Screen> {
    if let Some(f) = firmware_mode(size) {
        return Ok(Screen {
            info: f.info(),
            memory: Memory::Firmware(f.base),
        });
    }
    let stride = size.width * 4;
    let bytes = stride as usize * size.height as usize;
    Ok(Screen {
        info: FbInfo {
            width: size.width,
            height: size.height,
            stride,
            flags: 1,
            size: bytes as u64,
        },
        memory: Memory::Ordinary(SharedMemory::new(bytes)?),
    })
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
            *SCREEN.lock() = Some(s);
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
    let info = SCREEN.lock().as_ref().ok_or(Errno::ENODEV)?.info;
    c.space().put(c.args[0], &info).map(|()| 0)
}

/// FB_MAP
pub fn map(c: &Call) -> Result<usize> {
    allowed(c)?;
    let s = SCREEN.lock();
    let s = s.as_ref().ok_or(Errno::ENODEV)?;
    let backing = match &s.memory {
        Memory::Firmware(phys) => Backing::Physical {
            phys: *phys,
            uncached: true,
        },
        Memory::Ordinary(m) => Backing::Shared(m.clone()),
    };
    let prot = Prot {
        write: true,
        exec: false,
    };
    c.space()
        .map(None, s.info.size as usize, Some(prot), backing)
}

/// FB_SETMODE. Mappings of the old buffer are useless afterwards, the caller removes them.
pub fn set_mode(c: &Call) -> Result<usize> {
    allowed(c)?;
    let size = Size {
        width: c.args[0] as u32,
        height: c.args[1] as u32,
    };
    if !size.is_usable() || size.width > LARGEST.width || size.height > LARGEST.height {
        return Err(Errno::EINVAL);
    }
    let mut s = SCREEN.lock();
    let new = open_mode(size)?;
    let info = new.info;
    let old = s.replace(new);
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

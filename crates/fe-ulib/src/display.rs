//! The screen and the input devices, for the compositor and the remote screen
//! server. There are none on the laptop: opening gives `ENODEV`.

use alloc::vec::Vec;

pub use crate::abi::input::InputEvent;
pub use crate::abi::sys::{FbInfo, Rect};

use crate::abi::PAGE_SIZE;
use crate::abi::fs::open;
use crate::poll::{AsFd, OwnedFd, RawFd};
use crate::{Errno, Result, back};

/// The frame buffer. Pixels are 0xAARRGGBB, the screen ignores the alpha.
#[derive(Debug)]
pub struct Framebuffer {
    info: FbInfo,
    /// The start and length of the mapping, once made.
    mapping: Option<(*mut u8, usize)>,
}

// SAFETY: the mapping belongs to the process, and it is only reached through
// `&mut self`.
unsafe impl Send for Framebuffer {}
// SAFETY: a shared reference gives access to `info` only.
unsafe impl Sync for Framebuffer {}

impl Framebuffer {
    /// Take the screen. Needs root or the video group.
    pub fn open() -> Result<Framebuffer> {
        Ok(Framebuffer {
            info: back::fb_info()?,
            mapping: None,
        })
    }

    /// Size and line length of the screen.
    pub fn info(&self) -> FbInfo {
        self.info
    }

    /// The number of pixels from one line to the next.
    pub fn stride_pixels(&self) -> usize {
        self.info.stride as usize / 4
    }

    /// The pixels, `stride_pixels() * height` of them. Changes show after
    /// [`Framebuffer::flush`].
    pub fn map(&mut self) -> Result<&mut [u32]> {
        let (ptr, len) = match self.mapping {
            Some(m) => m,
            None => {
                let len = usize::try_from(self.info.size).map_err(|_| Errno::EINVAL)?;
                let lines = u64::from(self.info.stride) * u64::from(self.info.height);
                if len == 0
                    || len > isize::MAX as usize
                    || lines > self.info.size
                    || !self.info.stride.is_multiple_of(4)
                {
                    return Err(Errno::EINVAL);
                }
                let ptr = back::fb_map()?;
                if ptr.is_null() || !(ptr as usize).is_multiple_of(4) {
                    return Err(Errno::EFAULT);
                }
                *self.mapping.insert((ptr, len))
            }
        };
        // SAFETY: the kernel mapped `len` bytes there, 4 byte aligned as
        // checked, and they stay until `unmap`, which needs `&mut self`.
        Ok(unsafe { core::slice::from_raw_parts_mut(ptr.cast(), len / 4) })
    }

    /// Show the listed areas. An empty list does nothing.
    pub fn flush(&mut self, areas: &[Rect]) -> Result<()> {
        if areas.is_empty() {
            return Ok(());
        }
        let screen = (self.info.width as i32, self.info.height as i32);
        let visible: Vec<Rect> = areas.iter().filter_map(|r| clip(*r, screen)).collect();
        if visible.is_empty() {
            return Ok(());
        }
        back::fb_flush(&visible)
    }

    /// Change the resolution. The pixels have to be mapped again afterwards.
    pub fn set_mode(&mut self, width: u32, height: u32) -> Result<FbInfo> {
        self.unmap();
        self.info = back::fb_setmode(width, height)?;
        Ok(self.info)
    }

    fn unmap(&mut self) {
        if let Some((ptr, len)) = self.mapping.take() {
            let len = len.next_multiple_of(PAGE_SIZE);
            // A kernel that keeps the frame buffer mapped may refuse this,
            // which does no harm.
            // SAFETY: every slice of the mapping ended with the borrow of
            // `self`.
            let _ = unsafe { back::unmap(ptr, len) };
        }
    }
}

impl Drop for Framebuffer {
    fn drop(&mut self) {
        self.unmap();
    }
}

/// The part of a rectangle that lies on a screen of the given size.
fn clip(r: Rect, (width, height): (i32, i32)) -> Option<Rect> {
    let x0 = r.x.max(0);
    let y0 = r.y.max(0);
    let x1 = r.x.saturating_add(r.w.max(0)).min(width);
    let y1 = r.y.saturating_add(r.h.max(0)).min(height);
    (x1 > x0 && y1 > y0).then(|| Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    })
}

/// The keyboards, mice and touch screens, all in one stream.
#[derive(Debug)]
pub struct InputDevice(OwnedFd);

impl InputDevice {
    /// Open the input stream. Needs root or the video group.
    pub fn open() -> Result<InputDevice> {
        let path = back::input_path()?;
        let fd = back::open(path, open::READ | open::WRITE | open::CLOEXEC, 0)?;
        Ok(InputDevice(OwnedFd::new(fd)))
    }

    /// Wait for events and return how many were stored in `events`.
    pub fn read_events(&self, events: &mut [InputEvent]) -> Result<usize> {
        // SAFETY: `InputEvent` is made of integers without padding, so any
        // bytes are a valid value.
        let bytes = unsafe {
            core::slice::from_raw_parts_mut(events.as_mut_ptr().cast::<u8>(), size_of_val(events))
        };
        let n = back::read(self.0.as_raw_fd(), bytes)?;
        Ok(n / size_of::<InputEvent>())
    }

    /// Put events into the stream, as the remote screen does.
    pub fn inject(&self, events: &[InputEvent]) -> Result<()> {
        // SAFETY: as above, and every byte of the events is initialised.
        let mut bytes = unsafe {
            core::slice::from_raw_parts(events.as_ptr().cast::<u8>(), size_of_val(events))
        };
        while !bytes.is_empty() {
            match back::write(self.0.as_raw_fd(), bytes) {
                Ok(0) => return Err(Errno::EIO),
                Ok(n) => bytes = &bytes[n.min(bytes.len())..],
                Err(Errno::EINTR) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Make `read_events` return `EAGAIN` instead of waiting.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<()> {
        crate::poll::set_nonblocking(&self.0, nonblocking)
    }
}

impl AsFd for InputDevice {
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_is_no_screen_on_the_laptop() {
        assert_eq!(Framebuffer::open().err(), Some(Errno::ENODEV));
        assert_eq!(InputDevice::open().err(), Some(Errno::ENODEV));
    }

    #[test]
    fn areas_are_cut_to_the_screen() {
        let r = |x, y, w, h| Rect { x, y, w, h };
        assert_eq!(clip(r(-5, 2, 10, 10), (100, 8)), Some(r(0, 2, 5, 6)));
        assert_eq!(clip(r(100, 0, 1, 1), (100, 100)), None);
        assert_eq!(clip(r(5, 5, -3, 3), (100, 100)), None);
        assert_eq!(
            clip(r(1, 1, i32::MAX, i32::MAX), (10, 10)),
            Some(r(1, 1, 9, 9))
        );
    }
}

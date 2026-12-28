//! The screen: a frame buffer from the firmware, or ordinary memory when no monitor is connected.

use super::board;
use crate::arch::dsb_st;
use crate::mm::PAGE_SIZE;
use crate::mm::paging::Prot;
use crate::mm::space::{AddressSpace, Backing, MappingCount, SharedMemory};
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
    /// Counts active user-space areas mapping this buffer so mode changes return EBUSY while any exist.
    mappings: MappingCount,
}

static SCREEN: SleepLock<Option<Screen>> = SleepLock::new(None);

fn validate_firmware_fb(fb: FrameBuffer) -> Option<FrameBuffer> {
    if !fb.base.is_multiple_of(PAGE_SIZE as u64) {
        warn!(
            "screen: firmware frame buffer base {:x} is not page aligned",
            fb.base
        );
        return None;
    }
    Some(fb)
}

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
            validate_firmware_fb(f)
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
    if let Some(f) = firmware_mode(size) {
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
        Memory::Firmware(_) => {
            let old_size = Size {
                width: current.info.width,
                height: current.info.height,
            };
            if let Some(f) = try_firmware(size).and_then(validate_firmware_fb) {
                Screen {
                    info: f.info(),
                    memory: Memory::Firmware(f.base),
                    mappings: MappingCount::new(),
                }
            } else {
                // Attempt to re-establish the old firmware mode in case the failed request invalidated it.
                if let Some(restored) = try_firmware(old_size).and_then(validate_firmware_fb)
                    && restored.width == old_size.width
                    && restored.height == old_size.height
                {
                    let _ = slot.replace(Screen {
                        info: restored.info(),
                        memory: Memory::Firmware(restored.base),
                        mappings: MappingCount::new(),
                    });
                }
                return Err(Errno::EIO);
            }
        }
        Memory::Ordinary(_) => open_ordinary(size)?,
    };
    let info = new.info;
    let old = slot.replace(new);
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
    map_screen(c.space(), s)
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
    let fake_fb = |base: u64, width: u32, height: u32| FrameBuffer {
        base,
        size: u64::from(width) * u64::from(height) * 4,
        width,
        height,
        pitch: width * 4,
        buffers: 1,
        red_blue_swapped: false,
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

    // Unaligned firmware base is rejected with EIO and keeps the old firmware mode.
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
        Memory::Firmware(0x1040_0000)
    ));

    // Succeeding firmware mode change updates the mode cleanly.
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

//! Frame buffer set up through the firmware.
//!
//! Pixels are 32 bit words 0xAARRGGBB, stored little endian. The screen ignores
//! the alpha byte.
//!
//! Sources: raspberrypi/firmware wiki "Mailbox property interface", section
//! "Frame Buffer". QEMU 11.2 hw/misc/bcm2835_property.c and
//! hw/display/bcm2835_fb.c.

use alloc::vec;

use fe_abi::sys::FbInfo;

use crate::Error;
use crate::edid::Edid;
use crate::firmware::{Firmware, tags};
use crate::mailbox::{BUS_MASK, Tag};

/// Largest width or height this driver asks for or believes.
const MAX_SIDE: u32 = 4096;
/// A smaller screen than this means that there is none.
const MIN_WIDTH: u32 = 320;
const MIN_HEIGHT: u32 = 200;
/// Page aligned, so the kernel can map exactly the buffer.
const BUFFER_ALIGN: u32 = 4096;
/// Alpha mode 2: the alpha byte is ignored (wiki "Get alpha mode").
const ALPHA_IGNORED: u32 = 2;
const ORDER_BGR: u32 = 0;
const ORDER_RGB: u32 = 1;
/// EDID extension blocks that are read at most.
const MAX_EXTENSIONS: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Width and height in pixels.
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    /// Large enough to be a real screen and small enough to be believed.
    pub fn is_usable(self) -> bool {
        (MIN_WIDTH..=MAX_SIDE).contains(&self.width)
            && (MIN_HEIGHT..=MAX_SIDE).contains(&self.height)
    }
}

/// Which colour channel order to ask the firmware for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChannelOrder {
    /// The firmware of the board writes `bcm2708_fb.fbswap` into its command
    /// line. The Raspberry Pi Linux driver bcm2708_fb (confirmed only) reads
    /// it the same way: 1 means 0xAARRGGBB without any pixel order tag. If it is there, send no pixel order tag and keep the order of the
    /// firmware. If it is not there (QEMU), ask for order 0, which gives
    /// 0xAARRGGBB.
    #[default]
    Auto,
    /// Send no pixel order tag.
    Keep,
    /// Send pixel order 0, "BGR" in the words of the firmware.
    Bgr,
    /// Send pixel order 1, "RGB": red and blue are then swapped in memory.
    Rgb,
}

#[derive(Clone, Copy, Debug)]
/// What [`Display::set_mode`] is asked to set up.
pub struct ModeRequest {
    pub size: Size,
    /// Ask for a second buffer of the same size to flip between.
    pub double_buffer: bool,
    pub order: ChannelOrder,
}

impl ModeRequest {
    /// Two buffers and automatic channel order.
    pub fn new(width: u32, height: u32) -> ModeRequest {
        ModeRequest {
            size: Size { width, height },
            double_buffer: true,
            order: ChannelOrder::Auto,
        }
    }
}

/// The buffer the firmware scans out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameBuffer {
    /// Physical address, page aligned. Map it uncached.
    pub base: u64,
    /// Bytes the firmware reserved, at least `pitch * height * buffers`.
    pub size: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes from one line to the next.
    pub pitch: u32,
    /// 1, or 2 when page flipping works.
    pub buffers: u32,
    /// True when the screen shows red where the word has blue. The drawing
    /// code then has to swap the two.
    pub red_blue_swapped: bool,
}

impl FrameBuffer {
    /// Byte offset of a buffer from `base`.
    pub fn offset_of(&self, buffer: u32) -> u64 {
        u64::from(buffer) * u64::from(self.pitch) * u64::from(self.height)
    }

    /// What programs see: one buffer.
    pub fn info(&self) -> FbInfo {
        FbInfo {
            width: self.width,
            height: self.height,
            stride: self.pitch,
            flags: 0,
            size: u64::from(self.pitch) * u64::from(self.height),
        }
    }
}

/// The screen, seen through the firmware. Create it from a
/// [`Mailbox`](crate::Mailbox) or from its spinning view.
///
/// [`Display::edid`], [`Display::native_size`] and [`Display::set_mode`] with
/// [`ChannelOrder::Auto`] or [`ChannelOrder::Keep`] use the heap. A panic
/// handler should draw into the buffer that exists, not set up a new one.
pub struct Display<'a, F: Firmware + ?Sized> {
    fw: &'a F,
}

impl<'a, F: Firmware + ?Sized> Display<'a, F> {
    /// Holds no state, so it is cheap to make when needed.
    pub fn new(fw: &'a F) -> Display<'a, F> {
        Display { fw }
    }

    /// The size the firmware drives now. It can be zero or tiny when no screen
    /// is attached, check with [`Size::is_usable`].
    pub fn firmware_size(&self) -> Result<Size, Error> {
        let mut v = [0, 0];
        let mut t = [Tag::new(tags::FB_GET_PHYSICAL_SIZE, &mut v)];
        self.fw.exchange(&mut t)?;
        t[0].require(8)?;
        Ok(Size {
            width: v[0],
            height: v[1],
        })
    }

    /// Reads and parses the EDID. `Unsupported` in QEMU, `NotPresent` without a
    /// screen that has one.
    pub fn edid(&self) -> Result<Edid, Error> {
        let first = self.fw.edid_block(0)?;
        let mut data = first.to_vec();
        for n in 1..=usize::from(first[126]).min(MAX_EXTENSIONS) {
            // A missing extension does not spoil the base block.
            match self.fw.edid_block(n as u32) {
                Ok(block) => data.extend_from_slice(&block),
                Err(_) => break,
            }
        }
        Edid::parse(&data).map_err(|_| Error::BadResponse)
    }

    /// The preferred size from the EDID, else the size the firmware uses.
    /// `NotPresent` when neither is the size of a real screen: the kernel
    /// should then draw into normal memory.
    pub fn native_size(&self) -> Result<Size, Error> {
        if let Ok(edid) = self.edid()
            && let Some(t) = edid.preferred
        {
            let size = Size {
                width: t.width,
                height: t.height,
            };
            if size.is_usable() {
                return Ok(size);
            }
        }
        let size = self.firmware_size()?;
        if size.is_usable() {
            Ok(size)
        } else {
            Err(Error::NotPresent)
        }
    }

    /// Whether the firmware swaps red and blue by itself, from its command line.
    fn firmware_swap_setting(&self) -> Option<bool> {
        const KEY: &[u8] = b"bcm2708_fb.fbswap=";
        let mut line = vec![0u8; 2048];
        let n = self.fw.command_line(&mut line).ok()?;
        let line = line.get(..n)?;
        let at = line.windows(KEY.len()).position(|w| w == KEY)?;
        match line.get(at + KEY.len())? {
            b'1' => Some(true),
            b'0' => Some(false),
            _ => None,
        }
    }

    /// Creates the frame buffer, or changes its size. A buffer returned earlier
    /// is no longer valid afterwards, also when this fails: unmap it. Falls back to a single buffer
    /// when the firmware cannot give two.
    ///
    /// The firmware may choose another size than asked for, the result holds
    /// the size it chose.
    pub fn set_mode(&self, request: &ModeRequest) -> Result<FrameBuffer, Error> {
        let Size { width, height } = request.size;
        if !(64..=MAX_SIDE).contains(&width) || !(64..=MAX_SIDE).contains(&height) {
            return Err(Error::InvalidArgument);
        }
        // Order to send, and whether red and blue end up swapped.
        let (order, swapped) = match request.order {
            ChannelOrder::Bgr => (Some(ORDER_BGR), false),
            ChannelOrder::Rgb => (Some(ORDER_RGB), true),
            ChannelOrder::Keep => (None, self.firmware_swap_setting() == Some(false)),
            ChannelOrder::Auto => match self.firmware_swap_setting() {
                Some(swap) => (None, !swap),
                None => (Some(ORDER_BGR), false),
            },
        };
        if request.double_buffer {
            // How the firmware says that two buffers do not fit is not
            // documented, so any such answer leads to the attempt with one.
            match self.try_mode(request.size, 2, order, swapped) {
                Err(Error::Refused | Error::Rejected(_) | Error::BadResponse) => {}
                other => return other,
            }
        }
        self.try_mode(request.size, 1, order, swapped)
    }

    fn try_mode(
        &self,
        want: Size,
        buffers: u32,
        order: Option<u32>,
        swapped: bool,
    ) -> Result<FrameBuffer, Error> {
        let mut phys = [want.width, want.height];
        let mut virt = [want.width, want.height * buffers];
        let mut offset = [0, 0];
        let mut depth = [32];
        let mut alpha = [ALPHA_IGNORED];
        let mut overscan = [0; 4];
        let mut alloc = [BUFFER_ALIGN, 0];
        let mut pitch = [0];
        let mut pixel = [order.unwrap_or(0)];
        // The allocation must follow the size and depth tags. The pixel order
        // changes neither, so it can come last and be left out.
        let mut t = [
            Tag::new(tags::FB_SET_PHYSICAL_SIZE, &mut phys),
            Tag::new(tags::FB_SET_VIRTUAL_SIZE, &mut virt),
            Tag::new(tags::FB_SET_VIRTUAL_OFFSET, &mut offset),
            Tag::new(tags::FB_SET_DEPTH, &mut depth),
            Tag::new(tags::FB_SET_ALPHA_MODE, &mut alpha),
            Tag::new(tags::FB_SET_OVERSCAN, &mut overscan),
            Tag::new(tags::FB_ALLOCATE, &mut alloc),
            Tag::new(tags::FB_GET_PITCH, &mut pitch),
            Tag::new(tags::FB_SET_PIXEL_ORDER, &mut pixel),
        ];
        let count = if order.is_some() {
            t.len()
        } else {
            t.len() - 1
        };
        self.fw.exchange(&mut t[..count])?;
        t[0].require(8)?;
        let has_virtual = t[1].require(8).is_ok();
        t[3].require(4)?;
        t[6].require(8)?;
        t[7].require(4)?;
        let order_answered = order.is_some() && t[8].require(4).is_ok();

        let size = Size {
            width: phys[0],
            height: phys[1],
        };
        if size.width < want.width.min(MIN_WIDTH) || size.height < want.height.min(MIN_HEIGHT) {
            return Err(Error::NotPresent);
        }
        if size.width > MAX_SIDE || size.height > MAX_SIDE {
            return Err(Error::BadResponse);
        }
        if depth[0] != 32 {
            return Err(Error::Unsupported);
        }
        let base = u64::from(alloc[0] & BUS_MASK);
        let bytes = u64::from(alloc[1]);
        if base == 0 || bytes == 0 {
            return Err(Error::Refused);
        }
        // The firmware kept another order than the one asked for.
        let other_order = order_answered && order != Some(pixel[0]);
        let pitch = pitch[0];
        if pitch < size.width * 4 || pitch > MAX_SIDE * 8 || !pitch.is_multiple_of(4) {
            return Err(Error::BadResponse);
        }
        let one = u64::from(pitch) * u64::from(size.height);
        if bytes < one || base + bytes > u64::from(BUS_MASK) + 1 || !base.is_multiple_of(4) {
            return Err(Error::BadResponse);
        }
        let two = buffers == 2
            && has_virtual
            && u64::from(virt[1]) >= 2 * u64::from(size.height)
            && bytes >= 2 * one;
        Ok(FrameBuffer {
            base,
            size: bytes,
            width: size.width,
            height: size.height,
            pitch,
            buffers: if two { 2 } else { 1 },
            red_blue_swapped: swapped != other_order,
        })
    }

    /// Shows the given buffer. The switch can happen in the middle of a frame.
    pub fn flip(&self, fb: &FrameBuffer, buffer: u32) -> Result<(), Error> {
        if buffer >= fb.buffers {
            return Err(Error::InvalidArgument);
        }
        let want = [0, buffer * fb.height];
        let mut v = want;
        let mut t = [Tag::new(tags::FB_SET_VIRTUAL_OFFSET, &mut v)];
        self.fw.exchange(&mut t)?;
        t[0].require(8)?;
        if v == want {
            Ok(())
        } else {
            Err(Error::Refused)
        }
    }

    /// Turns the picture off or on again.
    pub fn blank(&self, blanked: bool) -> Result<(), Error> {
        let mut v = [u32::from(blanked)];
        let mut t = [Tag::new(tags::FB_BLANK, &mut v)];
        self.fw.exchange(&mut t)?;
        t[0].require(4)
    }

    /// Gives the buffer back to the firmware.
    pub fn release(&self) -> Result<(), Error> {
        let mut t = [Tag::new(tags::FB_RELEASE, &mut [])];
        self.fw.exchange(&mut t)?;
        t[0].require(0)
    }
}

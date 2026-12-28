//! Register access.

/// A window of device registers. Offsets are in bytes.
///
/// Every access is a single volatile load or store of the given width. The
/// memory is mapped as device memory, so accesses to one device stay in order.
/// Before starting DMA call [`Env::dma_wmb`](crate::Env::dma_wmb).
pub trait Mmio: Send + Sync {
    fn read32(&self, offset: usize) -> u32;
    fn write32(&self, offset: usize, value: u32);

    fn read8(&self, offset: usize) -> u8 {
        (self.read32(offset & !3) >> ((offset & 3) * 8)) as u8
    }
    fn read16(&self, offset: usize) -> u16 {
        (self.read32(offset & !3) >> ((offset & 2) * 8)) as u16
    }
    fn write8(&self, offset: usize, value: u8) {
        let shift = (offset & 3) * 8;
        let old = self.read32(offset & !3);
        self.write32(
            offset & !3,
            (old & !(0xFF << shift)) | ((value as u32) << shift),
        );
    }
    fn write16(&self, offset: usize, value: u16) {
        let shift = (offset & 2) * 8;
        let old = self.read32(offset & !3);
        self.write32(
            offset & !3,
            (old & !(0xFFFF << shift)) | ((value as u32) << shift),
        );
    }
    /// Low word first, as two 32 bit accesses.
    fn read64(&self, offset: usize) -> u64 {
        self.read32(offset) as u64 | ((self.read32(offset + 4) as u64) << 32)
    }
    /// Low word first, as two 32 bit accesses.
    fn write64(&self, offset: usize, value: u64) {
        self.write32(offset, value as u32);
        self.write32(offset + 4, (value >> 32) as u32);
    }
    /// Change only the bits in `mask`.
    fn modify32(&self, offset: usize, mask: u32, value: u32) {
        self.write32(offset, (self.read32(offset) & !mask) | (value & mask));
    }
}

/// Real registers at a virtual address.
#[derive(Clone, Copy, Debug)]
pub struct RawMmio {
    base: usize,
}

impl RawMmio {
    /// # Safety
    /// `base` must be the virtual address of a mapped device window that is
    /// large enough for every offset the driver uses.
    pub const unsafe fn new(base: usize) -> RawMmio {
        RawMmio { base }
    }
    pub fn base(&self) -> usize {
        self.base
    }
    /// The same device window, starting `offset` bytes later.
    pub fn at(&self, offset: usize) -> RawMmio {
        RawMmio {
            base: self.base + offset,
        }
    }
}

impl Mmio for RawMmio {
    #[inline]
    fn read32(&self, offset: usize) -> u32 {
        // SAFETY: promised by the caller of `new`.
        unsafe { ((self.base + offset) as *const u32).read_volatile() }
    }
    #[inline]
    fn write32(&self, offset: usize, value: u32) {
        // SAFETY: promised by the caller of `new`.
        unsafe { ((self.base + offset) as *mut u32).write_volatile(value) }
    }
    #[inline]
    fn read8(&self, offset: usize) -> u8 {
        // SAFETY: promised by the caller of `new`.
        unsafe { ((self.base + offset) as *const u8).read_volatile() }
    }
    #[inline]
    fn read16(&self, offset: usize) -> u16 {
        // SAFETY: promised by the caller of `new`.
        unsafe { ((self.base + offset) as *const u16).read_volatile() }
    }
    #[inline]
    fn write8(&self, offset: usize, value: u8) {
        // SAFETY: promised by the caller of `new`.
        unsafe { ((self.base + offset) as *mut u8).write_volatile(value) }
    }
    #[inline]
    fn write16(&self, offset: usize, value: u16) {
        // SAFETY: promised by the caller of `new`.
        unsafe { ((self.base + offset) as *mut u16).write_volatile(value) }
    }
}

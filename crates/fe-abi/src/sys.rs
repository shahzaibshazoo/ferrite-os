//! Clocks, machine information, power and the frame buffer.

/// Time since start, never jumps.
pub const CLOCK_MONOTONIC: usize = 0;
/// Time since 1970 in UTC.
pub const CLOCK_REALTIME: usize = 1;
/// CPU time used by the calling process.
pub const CLOCK_PROCESS: usize = 2;

pub const POWER_OFF: usize = 0;
pub const POWER_REBOOT: usize = 1;
/// Stop all cores but keep the power on.
pub const POWER_HALT: usize = 2;

/// Members may open the display and the input devices.
pub const GID_VIDEO: u32 = 44;
/// Members may become root with `sudo`.
pub const GID_ADMIN: u32 = 27;
/// Members may open the header pin and bus devices and request bounded realtime scheduling.
pub const GID_GPIO: u32 = 45;

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct SysInfo {
    pub uptime_ns: u64,
    pub mem_total: u64,
    pub mem_free: u64,
    /// Part of the used memory that belongs to the kernel.
    pub mem_kernel: u64,
    pub cpu_hz: u64,
    pub cpu_busy_ns: [u64; 4],
    pub cpu_idle_ns: [u64; 4],
    pub cpus: u32,
    pub processes: u32,
    pub threads: u32,
    /// Thousandths of a degree Celsius, 0 when unknown.
    pub temp_milli_c: i32,
    /// Raspberry Pi board revision code, 0 when unknown.
    pub board_revision: u32,
    /// Bits as reported by the firmware: 0 under-voltage now, 2 throttled now.
    pub throttled: u32,
    pub board_serial: u64,
    pub interrupts: u64,
    pub context_switches: u64,
    /// Running threads averaged over 1, 5 and 15 minutes, times 100.
    pub load: [u32; 3],
    /// Bit 0: running in an emulator.
    pub flags: u32,
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Utsname {
    pub sysname: [u8; 32],
    pub hostname: [u8; 64],
    pub release: [u8; 32],
    pub version: [u8; 64],
    pub machine: [u8; 32],
}

/// Pixels are 32 bit words, 0xAARRGGBB. The screen ignores the alpha byte.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct FbInfo {
    pub width: u32,
    pub height: u32,
    /// Bytes from one line to the next.
    pub stride: u32,
    /// Bit 0: no screen is attached, the memory only feeds the remote desktop.
    pub flags: u32,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Text from a zero padded field.
pub fn text(field: &[u8]) -> &str {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    core::str::from_utf8(&field[..end]).unwrap_or("")
}

/// Fill a zero padded field, cutting at a character boundary.
pub fn set_text(field: &mut [u8], s: &str) {
    field.fill(0);
    let mut n = s.len().min(field.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    field[..n].copy_from_slice(&s.as_bytes()[..n]);
}

//! Contract between the Ferrite kernel and user programs.
//!
//! Calling convention: `svc #0`, call number in x8, arguments in x0 to x5,
//! result in x0. Results in the range `-4095..=-1` (as isize) are negated
//! [`Errno`] values. All other registers are preserved.
//!
//! Every struct that crosses the boundary is `repr(C)` with explicit padding.
//! Strings are passed as pointer plus length in UTF-8, never NUL terminated.
#![no_std]

pub mod errno;
pub mod fs;
pub mod input;
pub mod net;
pub mod nr;
pub mod pins;
pub mod process;
pub mod sys;
pub mod tty;

pub use errno::{Errno, Result};

pub const PAGE_SIZE: usize = 4096;
/// First address that does not belong to user space.
pub const USER_END: usize = 0x80_0000_0000;
/// Link address of every user program.
pub const USER_IMAGE_BASE: usize = 0x40_0000;
/// Anonymous and shared mappings are placed from here upward.
pub const USER_MMAP_BASE: usize = 0x10_0000_0000;
/// Main thread stack: grows down from here, pages appear on demand.
pub const USER_STACK_TOP: usize = 0x7F_F000_0000;
pub const USER_STACK_SIZE: usize = 8 * 1024 * 1024;

/// Turn a kernel side result into the raw register value.
pub fn encode(r: Result<usize>) -> usize {
    match r {
        Ok(v) => v,
        Err(e) => (-(e as isize)) as usize,
    }
}

/// Turn a raw register value into a result on the user side.
pub fn decode(raw: usize) -> Result<usize> {
    let v = raw as isize;
    if (-4095..0).contains(&v) {
        Err(Errno::from_raw((-v) as i32))
    } else {
        Ok(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use process::WaitStatus;

    #[test]
    fn results_survive_the_register() {
        assert_eq!(decode(encode(Ok(7))), Ok(7));
        assert_eq!(decode(encode(Err(Errno::ENOENT))), Err(Errno::ENOENT));
        assert_eq!(decode(encode(Ok(0xFFFF_0000_0000))), Ok(0xFFFF_0000_0000));
    }

    #[test]
    fn wait_status_round_trip() {
        for s in [
            WaitStatus::Exited(0),
            WaitStatus::Exited(255),
            WaitStatus::Killed(9),
            WaitStatus::Stopped(20),
            WaitStatus::Continued,
        ] {
            assert_eq!(WaitStatus::from_raw(s.to_raw()), s);
        }
    }

    #[test]
    fn layouts_have_no_hidden_padding() {
        assert_eq!(size_of::<fs::Stat>(), 72);
        assert_eq!(size_of::<fs::DirentHeader>(), 16);
        assert_eq!(size_of::<input::InputEvent>(), 16);
        assert_eq!(size_of::<net::SockAddr>(), 64);
        assert_eq!(size_of::<process::ProcInfo>(), 96);
        assert_eq!(size_of::<sys::FbInfo>(), 24);
        assert_eq!(size_of::<pins::GpioPinInfo>(), 36);
        assert_eq!(size_of::<pins::GpioClaim>(), 32);
        assert_eq!(size_of::<pins::GpioConfig>(), 20);
        assert_eq!(size_of::<pins::GpioWrite>(), 8);
        assert_eq!(size_of::<pins::GpioEvent>(), 16);
        assert_eq!(size_of::<pins::I2cTransfer>(), 32);
        assert_eq!(size_of::<pins::SpiConfig>(), 16);
        assert_eq!(size_of::<pins::SpiTransfer>(), 24);
        assert_eq!(size_of::<pins::PwmConfig>(), 24);
        assert_eq!(size_of::<pins::SerialConfig>(), 16);
    }
}

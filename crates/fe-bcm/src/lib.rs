//! The small blocks of the BCM2711 (Raspberry Pi 4).
//!
//! Each block is a type of its own that takes its registers as an
//! [`Mmio`](fe_hal::Mmio), so the same code runs on the board, in QEMU and
//! against a software model in `cargo test`.
//!
//! | type | block | physical address |
//! |------|-------|------------------|
//! | [`Mailbox`] | firmware property interface | 0xFE00B880 |
//! | [`Display`] | frame buffer, through the mailbox | |
//! | [`Gpio`], [`ActivityLed`] | pins | 0xFE200000 |
//! | [`Rng`] | RNG200 random numbers | 0xFE104000 |
//! | [`Thermal`] | temperature sensor | 0xFD5D2000 |
//! | [`Watchdog`] | power manager: watchdog, restart, halt | 0xFE100000 |
#![no_std]

extern crate alloc;

use core::fmt;
use fe_abi::Errno;

pub mod aux_uart;
pub mod board;
pub mod cpu;
pub mod display;
pub mod edid;
pub mod firmware;
pub mod gpio;
pub mod i2c;
pub mod mailbox;
pub mod pm;
pub mod pwm;
pub mod rng;
pub mod spi;
pub mod thermal;

pub use aux_uart::MiniUart;
pub use board::BoardRevision;
pub use cpu::{CpuClock, Governor};
pub use display::{ChannelOrder, Display, FrameBuffer, ModeRequest, Size};
pub use edid::{Edid, EdidError, Mode, Timing};
pub use firmware::{ClockId, Firmware, FwGpio, GpioConfig, PowerDevice, Throttled, VoltageId};
pub use gpio::{ActivityLed, Edge, Function, Gpio, Pull, PullMode};
pub use i2c::BscI2c;
pub use mailbox::{Mailbox, Spin, Tag};
pub use pm::{ResetCause, ResetReason, Watchdog};
pub use pwm::{Pwm0, PwmChannelState};
pub use rng::{Rng, RngKind};
pub use spi::{Spi0, Spi0Config};
pub use thermal::Thermal;

/// Why an operation of this crate failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The device did not answer in time.
    Timeout,
    /// Another caller holds the device for too long.
    Busy,
    /// No usable memory for a device buffer, or a buffer that is too small.
    NoMemory,
    /// The firmware rejected the whole request with this code.
    Rejected(u32),
    /// The firmware or device does not offer this.
    Unsupported,
    /// The answer does not make sense.
    BadResponse,
    /// The firmware understood the request and refused it.
    Refused,
    /// The thing asked for is not there, for example no screen.
    NotPresent,
    InvalidArgument,
    /// The device reports that it is faulty.
    Hardware,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Timeout => f.write_str("the device did not answer in time"),
            Error::Busy => f.write_str("the device is busy"),
            Error::NoMemory => f.write_str("no usable memory for the device"),
            Error::Rejected(code) => {
                write!(
                    f,
                    "the firmware rejected the request with code {code:#010x}"
                )
            }
            Error::Unsupported => f.write_str("not supported"),
            Error::BadResponse => f.write_str("the device gave an answer that makes no sense"),
            Error::Refused => f.write_str("the firmware refused the request"),
            Error::NotPresent => f.write_str("not present"),
            Error::InvalidArgument => f.write_str("invalid argument"),
            Error::Hardware => f.write_str("hardware fault"),
        }
    }
}

impl core::error::Error for Error {}

impl From<Error> for Errno {
    fn from(e: Error) -> Errno {
        match e {
            Error::Timeout => Errno::ETIMEDOUT,
            Error::Busy => Errno::EBUSY,
            Error::NoMemory => Errno::ENOMEM,
            Error::Unsupported => Errno::EOPNOTSUPP,
            Error::NotPresent => Errno::ENODEV,
            Error::InvalidArgument => Errno::EINVAL,
            Error::Rejected(_) | Error::BadResponse | Error::Refused | Error::Hardware => {
                Errno::EIO
            }
        }
    }
}

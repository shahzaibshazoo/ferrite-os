//! Traits between drivers, file systems and the kernel.
//!
//! Drivers never touch kernel code directly. They get their registers as an
//! [`Mmio`] and everything else from an [`Env`], so the same driver runs in
//! the kernel and against a mock in `cargo test`.
#![no_std]

extern crate alloc;

pub mod block;
pub mod env;
pub mod fs;
pub mod mmio;
pub mod net;

#[cfg(any(test, feature = "mock"))]
pub mod mock;

/// Shared state in drivers and file systems uses `Mutex<L, T>` with `L: RawMutex` as a
/// type parameter. The kernel supplies a spin lock that masks interrupts for
/// drivers and a sleeping lock for file systems, tests use `mock::TestLock`.
pub use lock_api::{Mutex, MutexGuard, RawMutex};

pub use block::{BlockDevice, BlockError};
pub use env::{DmaBuf, DmaRegion, Env, Level, wait_until};
pub use mmio::{Mmio, RawMmio};
pub use net::{LinkState, NetDevice, NetError, NetStats};

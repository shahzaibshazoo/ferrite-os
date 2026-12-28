//! Clocks: [`Instant`] for measuring and [`SystemTime`] for the date.

use core::fmt;
use core::ops::{Add, AddAssign, Sub, SubAssign};

pub use core::time::Duration;

use crate::abi::sys::{CLOCK_MONOTONIC, CLOCK_PROCESS, CLOCK_REALTIME};
use crate::{Result, back};

/// A clock that cannot be read is a broken kernel. Zero keeps programs going
/// and only makes times wrong.
fn read(clock: usize) -> u64 {
    back::clock_get(clock).unwrap_or(0)
}

fn nanos(d: Duration) -> Option<u64> {
    u64::try_from(d.as_nanos()).ok()
}

/// A point on the clock that never jumps. See `std::time::Instant`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Instant(u64);

impl Instant {
    /// The current time.
    pub fn now() -> Instant {
        Instant(read(CLOCK_MONOTONIC))
    }

    /// Time since this instant.
    pub fn elapsed(&self) -> Duration {
        Instant::now().saturating_duration_since(*self)
    }

    /// Time from `earlier` to `self`, zero if `earlier` is later.
    pub fn duration_since(&self, earlier: Instant) -> Duration {
        self.saturating_duration_since(earlier)
    }

    /// Time from `earlier` to `self`, or `None` if `earlier` is later.
    pub fn checked_duration_since(&self, earlier: Instant) -> Option<Duration> {
        self.0.checked_sub(earlier.0).map(Duration::from_nanos)
    }

    /// Time from `earlier` to `self`, zero if `earlier` is later.
    pub fn saturating_duration_since(&self, earlier: Instant) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }

    /// `self + d`, if it can be represented.
    pub fn checked_add(&self, d: Duration) -> Option<Instant> {
        self.0.checked_add(nanos(d)?).map(Instant)
    }

    /// `self - d`, if it can be represented.
    pub fn checked_sub(&self, d: Duration) -> Option<Instant> {
        self.0.checked_sub(nanos(d)?).map(Instant)
    }
}

impl Add<Duration> for Instant {
    type Output = Instant;
    /// Stops at the latest representable time instead of panicking.
    fn add(self, d: Duration) -> Instant {
        self.checked_add(d).unwrap_or(Instant(u64::MAX))
    }
}

impl AddAssign<Duration> for Instant {
    fn add_assign(&mut self, d: Duration) {
        *self = *self + d;
    }
}

impl Sub<Duration> for Instant {
    type Output = Instant;
    fn sub(self, d: Duration) -> Instant {
        self.checked_sub(d).unwrap_or(Instant(0))
    }
}

impl SubAssign<Duration> for Instant {
    fn sub_assign(&mut self, d: Duration) {
        *self = *self - d;
    }
}

impl Sub<Instant> for Instant {
    type Output = Duration;
    fn sub(self, earlier: Instant) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

/// The date and time in UTC, as nanoseconds since 1970. It can jump when the
/// clock is set. See `std::time::SystemTime`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct SystemTime(i64);

/// Midnight, 1 January 1970 UTC.
pub const UNIX_EPOCH: SystemTime = SystemTime(0);

/// The other time was later. Holds by how much.
#[derive(Clone, Copy, Debug)]
pub struct SystemTimeError(Duration);

impl SystemTimeError {
    /// How far the other time lies ahead.
    pub fn duration(&self) -> Duration {
        self.0
    }
}

impl fmt::Display for SystemTimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the other time is later")
    }
}

impl core::error::Error for SystemTimeError {}

impl SystemTime {
    /// The same as [`UNIX_EPOCH`].
    pub const UNIX_EPOCH: SystemTime = UNIX_EPOCH;

    /// The current time.
    pub fn now() -> SystemTime {
        SystemTime(i64::try_from(read(CLOCK_REALTIME)).unwrap_or(i64::MAX))
    }

    /// The time this many nanoseconds after 1970, or before it if negative.
    /// This is how file times are stored.
    pub const fn from_unix_nanos(nanos: i64) -> SystemTime {
        SystemTime(nanos)
    }

    /// Nanoseconds since 1970.
    pub const fn unix_nanos(&self) -> i64 {
        self.0
    }

    /// Time from `earlier` to `self`.
    pub fn duration_since(
        &self,
        earlier: SystemTime,
    ) -> core::result::Result<Duration, SystemTimeError> {
        let difference = Duration::from_nanos(self.0.abs_diff(earlier.0));
        if self.0 >= earlier.0 {
            Ok(difference)
        } else {
            Err(SystemTimeError(difference))
        }
    }

    /// Time since this moment.
    pub fn elapsed(&self) -> core::result::Result<Duration, SystemTimeError> {
        SystemTime::now().duration_since(*self)
    }

    /// `self + d`, if it can be represented.
    pub fn checked_add(&self, d: Duration) -> Option<SystemTime> {
        self.0
            .checked_add(i64::try_from(d.as_nanos()).ok()?)
            .map(SystemTime)
    }

    /// `self - d`, if it can be represented.
    pub fn checked_sub(&self, d: Duration) -> Option<SystemTime> {
        self.0
            .checked_sub(i64::try_from(d.as_nanos()).ok()?)
            .map(SystemTime)
    }

    /// Set the clock of the machine. Root only, and not possible on the laptop.
    /// Times before 1970 are refused.
    pub fn set(time: SystemTime) -> Result<()> {
        let nanos = u64::try_from(time.0).map_err(|_| crate::Errno::EINVAL)?;
        back::clock_set(nanos)
    }
}

impl Add<Duration> for SystemTime {
    type Output = SystemTime;
    fn add(self, d: Duration) -> SystemTime {
        self.checked_add(d).unwrap_or(SystemTime(i64::MAX))
    }
}

impl AddAssign<Duration> for SystemTime {
    fn add_assign(&mut self, d: Duration) {
        *self = *self + d;
    }
}

impl Sub<Duration> for SystemTime {
    type Output = SystemTime;
    fn sub(self, d: Duration) -> SystemTime {
        self.checked_sub(d).unwrap_or(SystemTime(i64::MIN))
    }
}

impl SubAssign<Duration> for SystemTime {
    fn sub_assign(&mut self, d: Duration) {
        *self = *self - d;
    }
}

/// Processor time used by all threads of this program.
pub fn process_cpu_time() -> Duration {
    Duration::from_nanos(read(CLOCK_PROCESS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instants_move_forward_and_do_arithmetic() {
        let a = Instant::now();
        crate::thread::sleep(Duration::from_millis(5));
        let b = Instant::now();
        assert!(b > a && b - a >= Duration::from_millis(5));
        assert_eq!(a.duration_since(b), Duration::ZERO);
        assert_eq!(a.checked_duration_since(b), None);
        assert_eq!((a + Duration::from_secs(2)) - a, Duration::from_secs(2));
        assert_eq!(a.checked_add(Duration::MAX), None);
    }

    #[test]
    fn system_time_counts_from_1970() {
        let now = SystemTime::now();
        // Later than the start of 2020.
        assert!(now.duration_since(UNIX_EPOCH).unwrap().as_secs() > 1_577_836_800);
        let before = SystemTime::from_unix_nanos(-5);
        assert_eq!(
            UNIX_EPOCH.duration_since(before).unwrap(),
            Duration::from_nanos(5)
        );
        assert_eq!(
            before.duration_since(UNIX_EPOCH).unwrap_err().duration(),
            Duration::from_nanos(5)
        );
        assert_eq!(SystemTime::set(before), Err(crate::Errno::EINVAL));
    }

    #[test]
    fn processor_time_advances_with_work() {
        let start = process_cpu_time();
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(20) {
            core::hint::spin_loop();
        }
        assert!(process_cpu_time() > start);
    }
}

//! The source of randomness that the application supplies.

use core::convert::Infallible;

use rand_core::{TryCryptoRng, TryRng};

/// A cryptographically secure random number generator.
///
/// The library has no source of randomness of its own. On Ferrite this reads
/// the kernel generator. Every call has to fill the whole buffer with fresh
/// unpredictable bytes, and there is no way to report failure: an application
/// that cannot get randomness must not run a server.
///
/// Any `FnMut(&mut [u8]) + Send` closure is a `Random`.
pub trait Random: Send {
    /// Fills `out` with random bytes.
    fn fill(&mut self, out: &mut [u8]);
}

impl<F: FnMut(&mut [u8]) + Send> Random for F {
    fn fill(&mut self, out: &mut [u8]) {
        self(out)
    }
}

/// Lets the cryptography crates use a [`Random`].
pub(crate) struct Adapter<'a>(pub &'a mut dyn Random);

impl TryRng for Adapter<'_> {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        let mut bytes = [0; 4];
        self.0.fill(&mut bytes);
        Ok(u32::from_le_bytes(bytes))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let mut bytes = [0; 8];
        self.0.fill(&mut bytes);
        Ok(u64::from_le_bytes(bytes))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        self.0.fill(dst);
        Ok(())
    }
}

impl TryCryptoRng for Adapter<'_> {}

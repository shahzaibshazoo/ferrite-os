//! Stable deterministic identifiers for immediate mode widgets and state.

use core::fmt;
use core::hash::{Hash, Hasher};

/// FNV-1a 64-bit offset basis.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64-bit prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

struct FnvHasher(u64);

impl FnvHasher {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn mix_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(FNV_PRIME);
        }
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.mix_bytes(bytes);
    }
}

/// Stable identifier used to persist widget state, focus, and interaction across frames.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(u64);

impl Id {
    /// Sentinel value representing no widget.
    pub const NULL: Id = Id(0);

    /// Creates an identifier from a raw non-zero or zero integer value.
    pub const fn from_raw(raw: u64) -> Id {
        Id(raw)
    }

    /// Returns the underlying 64-bit hash value.
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Returns true when this identifier is [`Id::NULL`].
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    /// Hashes a string label into a stable identifier.
    pub fn new(label: &str) -> Id {
        Self::from_raw(FNV_OFFSET).with_str(label)
    }

    /// Derives a child identifier by hashing `key` into this identifier.
    pub fn with<H: Hash>(self, key: H) -> Id {
        let seed = if self.0 == 0 { FNV_OFFSET } else { self.0 };
        let mut h = FnvHasher::new(seed);
        key.hash(&mut h);
        let raw = h.finish();
        Id(if raw == 0 { 1 } else { raw })
    }

    /// Derives a child identifier from a string slice without extra length hashing surprises.
    pub fn with_str(self, part: &str) -> Id {
        let seed = if self.0 == 0 { FNV_OFFSET } else { self.0 };
        let mut h = FnvHasher::new(seed);
        h.mix_bytes(part.as_bytes());
        h.mix_bytes(&[0xff]);
        let raw = h.finish();
        Id(if raw == 0 { 1 } else { raw })
    }

    /// Derives a child identifier for a list or grid index.
    pub fn with_index(self, index: usize) -> Id {
        let seed = if self.0 == 0 { FNV_OFFSET } else { self.0 };
        let mut h = FnvHasher::new(seed);
        h.mix_bytes(&(index as u64).to_le_bytes());
        let raw = h.finish();
        Id(if raw == 0 { 1 } else { raw })
    }
}

impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Id({:#018x})", self.0)
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

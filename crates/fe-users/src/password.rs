//! Password hashing with argon2id, the rules for new passwords and a rough
//! estimate of how hard one is to guess.

use alloc::string::String;
use alloc::vec::Vec;
use argon2::{Algorithm, Argon2, Block, Params, Version};
use base64ct::{Base64Unpadded, Encoding};
use fe_ulib::prelude::*;
use fe_ulib::{Errno, rand};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

use crate::{Error, Result};

/// The fewest characters of a new password.
pub const MIN_PASSWORD: usize = 8;
/// The most bytes of a password.
pub const MAX_PASSWORD: usize = 512;

/// A password in memory. Make it with [`Vec::with_capacity`] large enough for
/// all of it, so that growing leaves no copy behind.
pub type Secret = Zeroizing<Vec<u8>>;

// The values for new hashes, the recommendation for argon2id.
const MEMORY_KIB: u32 = 19456;
const PASSES: u32 = 2;
const LANES: u32 = 1;
const SALT_LEN: usize = 16;
const HASH_LEN: usize = 32;

// Limits on what is read from the file, so that a damaged or hostile entry
// cannot use up the memory or the processor.
const MAX_MEMORY_KIB: u32 = 64 * 1024;
const MAX_PASSES: u32 = 8;
const MAX_LANES: u32 = 4;
const MAX_STORED: usize = 64;

/// A stored hash that was understood.
struct Stored {
    memory: u32,
    passes: u32,
    lanes: u32,
    salt: Vec<u8>,
    hash: Vec<u8>,
}

fn number(field: &str, key: &str) -> Option<u32> {
    let value = field.strip_prefix(key)?;
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Read `$argon2id$v=19$m=..,t=..,p=..$salt$hash`.
fn parse(text: &str) -> Option<Stored> {
    let rest = text.strip_prefix("$argon2id$v=19$")?;
    let mut parts = rest.split('$');
    let (params, salt, hash) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || salt.len() > 128 || hash.len() > 128 {
        return None;
    }
    let mut params = params.split(',');
    let memory = number(params.next()?, "m=")?;
    let passes = number(params.next()?, "t=")?;
    let lanes = number(params.next()?, "p=")?;
    if params.next().is_some()
        || !(1..=MAX_LANES).contains(&lanes)
        || !(8 * lanes..=MAX_MEMORY_KIB).contains(&memory)
        || !(1..=MAX_PASSES).contains(&passes)
    {
        return None;
    }
    let salt = Base64Unpadded::decode_vec(salt).ok()?;
    let hash = Base64Unpadded::decode_vec(hash).ok()?;
    if !(8..=MAX_STORED).contains(&salt.len()) || !(16..=MAX_STORED).contains(&hash.len()) {
        return None;
    }
    Some(Stored {
        memory,
        passes,
        lanes,
        salt,
        hash,
    })
}

/// Whether the text is a hash that a password can be checked against.
pub(crate) fn usable_hash(text: &str) -> bool {
    parse(text).is_some()
}

fn derive(
    password: &[u8],
    salt: &[u8],
    (memory, passes, lanes): (u32, u32, u32),
    out: &mut [u8],
) -> Result<()> {
    let invalid = |_| Error::Io(Errno::EINVAL);
    let params = Params::new(memory, passes, lanes, Some(out.len())).map_err(invalid)?;
    let count = params.block_count();
    let mut blocks: Vec<Block> = Vec::new();
    // A failed allocation is an error for the caller, not the end of the
    // program.
    blocks
        .try_reserve_exact(count)
        .map_err(|_| Error::Io(Errno::ENOMEM))?;
    blocks.resize(count, Block::new());
    let result = Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into_with_memory(password, salt, out, blocks.as_mut_slice());
    for block in &mut blocks {
        block.zeroize();
    }
    result.map_err(invalid)
}

/// A new hash in PHC form with a random salt.
pub(crate) fn hash(password: &[u8]) -> Result<String> {
    check_new_password(password)?;
    let mut salt = [0; SALT_LEN];
    rand::try_fill(&mut salt)?;
    let mut out = Zeroizing::new([0; HASH_LEN]);
    derive(password, &salt, (MEMORY_KIB, PASSES, LANES), out.as_mut())?;
    Ok(format!(
        "$argon2id$v=19$m={MEMORY_KIB},t={PASSES},p={LANES}${}${}",
        Base64Unpadded::encode_string(&salt),
        Base64Unpadded::encode_string(out.as_ref()),
    ))
}

/// Check a password against a stored hash.
///
/// With no hash, or one that cannot be understood, the same work is done with
/// the values of a new hash and the answer is no. So the time taken does not
/// tell whether an account exists or is locked.
pub(crate) fn verify(password: &[u8], stored: Option<&str>) -> Result<bool> {
    let stored = stored.and_then(parse);
    let allowed = password.len() <= MAX_PASSWORD;
    let password = if allowed { password } else { &[] };
    let mut out = Zeroizing::new([0; MAX_STORED]);
    match &stored {
        Some(s) => {
            let out = &mut out[..s.hash.len()];
            derive(password, &s.salt, (s.memory, s.passes, s.lanes), out)?;
            let same = bool::from(out.ct_eq(&s.hash));
            Ok(same && allowed)
        }
        None => {
            derive(
                password,
                &[0; SALT_LEN],
                (MEMORY_KIB, PASSES, LANES),
                &mut out[..HASH_LEN],
            )?;
            // Compared all the same, so that the compiler keeps the work.
            let same = bool::from(out[..HASH_LEN].ct_eq(&[0; HASH_LEN]));
            Ok(core::hint::black_box(same) && false)
        }
    }
}

/// Characters, not bytes, where the password is text.
fn length(password: &[u8]) -> usize {
    core::str::from_utf8(password).map_or(password.len(), |s| s.chars().count())
}

/// The rules for a new password: at least [`MIN_PASSWORD`] characters, at most
/// [`MAX_PASSWORD`] bytes, no line breaks and no zero bytes.
pub fn check_new_password(password: &[u8]) -> Result<()> {
    if password.len() > MAX_PASSWORD {
        Err(Error::PasswordTooLong)
    } else if password.iter().any(|&b| matches!(b, 0 | b'\n' | b'\r')) {
        Err(Error::PasswordInvalid)
    } else if length(password) < MIN_PASSWORD {
        Err(Error::PasswordTooShort)
    } else {
        Ok(())
    }
}

/// How hard a password is to guess, from [`strength`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Strength {
    /// Not accepted.
    TooShort,
    /// Found quickly.
    Weak,
    /// Acceptable.
    Fair,
    /// Good.
    Good,
    /// Very good.
    Strong,
}

impl Strength {
    /// A word for the user interface.
    pub fn label(self) -> &'static str {
        match self {
            Strength::TooShort => "Too short",
            Strength::Weak => "Weak",
            Strength::Fair => "Fair",
            Strength::Good => "Good",
            Strength::Strong => "Strong",
        }
    }
}

/// Beginnings of the passwords that are tried first.
const COMMON: [&str; 14] = [
    "password",
    "passwort",
    "qwerty",
    "asdfgh",
    "123456",
    "654321",
    "111111",
    "letmein",
    "welcome",
    "iloveyou",
    "admin",
    "ferrite",
    "secret",
    "raspberry",
];

/// A simple estimate from the length, the kinds of characters and obvious
/// patterns. It is advice for the user, not a proof of anything.
pub fn strength(password: &str, user_name: &str) -> Strength {
    let count = password.chars().count();
    if count < MIN_PASSWORD {
        return Strength::TooShort;
    }
    let lower = Zeroizing::new(password.to_ascii_lowercase());
    let has = |test: fn(char) -> bool| password.chars().any(test);
    let pool: u32 = [
        (has(|c| c.is_ascii_lowercase()), 26),
        (has(|c| c.is_ascii_uppercase()), 26),
        (has(|c| c.is_ascii_digit()), 10),
        (has(|c| c.is_ascii() && !c.is_ascii_alphanumeric()), 33),
        (has(|c| !c.is_ascii()), 100),
    ]
    .iter()
    .filter(|(present, _)| *present)
    .map(|(_, size)| size)
    .sum();
    // Bits per character, the logarithm of the pool rounded down.
    let bits_each = u32::BITS - pool.max(2).leading_zeros() - 1;
    // In quarters of a character: repeats and runs such as "aaaa" or "4567"
    // add little.
    let mut quarters = 0usize;
    let mut previous = None;
    for c in password.chars() {
        let follows = previous.is_some_and(|p: char| (c as u32).abs_diff(p as u32) <= 1);
        quarters += if follows { 1 } else { 4 };
        previous = Some(c);
    }
    let known = COMMON
        .iter()
        .copied()
        .chain(Some(user_name).filter(|n| n.len() >= 3));
    for word in known {
        if lower.contains(word) {
            quarters = quarters.saturating_sub(4 * word.len().saturating_sub(1));
        }
    }
    let bits = quarters as u32 * bits_each / 4;
    match bits {
        0..36 => Strength::Weak,
        36..56 => Strength::Fair,
        56..76 => Strength::Good,
        _ => Strength::Strong,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_have_the_promised_form_and_check() {
        let a = hash(b"correct horse").unwrap();
        let b = hash(b"correct horse").unwrap();
        assert!(a.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{a}");
        assert_ne!(a, b, "the salt must differ");
        let parts: Vec<&str> = a.split('$').collect();
        assert_eq!(parts.len(), 6);
        assert_eq!(Base64Unpadded::decode_vec(parts[4]).unwrap().len(), 16);
        assert_eq!(Base64Unpadded::decode_vec(parts[5]).unwrap().len(), 32);
        assert!(verify(b"correct horse", Some(&a)).unwrap());
        assert!(!verify(b"correct horsf", Some(&a)).unwrap());
        assert!(!verify(b"", Some(&a)).unwrap());
        assert!(!verify(b"correct horse", None).unwrap());
    }

    #[test]
    fn matches_the_reference_implementation() {
        // From the test suite of the reference implementation of argon2.
        let stored = "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$\
                      CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
        assert!(verify(b"password", Some(stored)).unwrap());
        assert!(!verify(b"Password", Some(stored)).unwrap());
    }

    #[test]
    fn hostile_entries_are_refused_without_work() {
        for bad in [
            "",
            "!",
            "*",
            "x",
            "$argon2i$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$aaaaaaaaaaaaaaaaaaaaaa",
            "$argon2id$v=19$m=4294967295,t=2,p=1$c29tZXNhbHQ$aaaaaaaaaaaaaaaaaaaaaa",
            "$argon2id$v=19$m=19456,t=4000000,p=1$c29tZXNhbHQ$aaaaaaaaaaaaaaaaaaaaaa",
            "$argon2id$v=19$m=19456,t=2,p=0$c29tZXNhbHQ$aaaaaaaaaaaaaaaaaaaaaa",
            "$argon2id$v=19$m=4,t=2,p=1$c29tZXNhbHQ$aaaaaaaaaaaaaaaaaaaaaa",
            "$argon2id$v=19$m=19456,t=2,p=1$$aaaaaaaaaaaaaaaaaaaaaa",
            "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$",
            "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$aa",
            "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$aaaaaaaaaaaaaaaaaaaaaa$x",
            "!$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQ$aaaaaaaaaaaaaaaaaaaaaa",
        ] {
            assert!(!usable_hash(bad), "{bad}");
        }
    }

    #[test]
    fn new_passwords_have_limits() {
        assert_eq!(check_new_password(b"1234567"), Err(Error::PasswordTooShort));
        assert_eq!(check_new_password(b"12345678"), Ok(()));
        // Seven characters, fourteen bytes.
        assert_eq!(
            check_new_password("ééééééé".as_bytes()),
            Err(Error::PasswordTooShort)
        );
        assert_eq!(
            check_new_password(&[b'a'; 513]),
            Err(Error::PasswordTooLong)
        );
        assert_eq!(
            check_new_password(b"abcdefg\nh"),
            Err(Error::PasswordInvalid)
        );
        assert_eq!(
            check_new_password(b"abcdefg\0h"),
            Err(Error::PasswordInvalid)
        );
    }

    #[test]
    fn strength_ranks_obvious_cases() {
        let of = |p| strength(p, "alice");
        assert_eq!(of("abc"), Strength::TooShort);
        assert_eq!(of("aaaaaaaaaaaa"), Strength::Weak);
        assert_eq!(of("12345678"), Strength::Weak);
        assert_eq!(of("password1"), Strength::Weak);
        assert_eq!(of("alice2024"), Strength::Weak);
        assert!(of("tulip-anvil") >= Strength::Fair);
        assert!(of("Tg7#kq9!Lm2z") >= Strength::Good);
        assert_eq!(of("seven copper kettles on a wire"), Strength::Strong);
    }
}

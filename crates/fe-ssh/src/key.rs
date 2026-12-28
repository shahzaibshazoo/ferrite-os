//! Host keys, user public keys, their text formats and signatures.

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use ed25519_dalek::{Signer, SigningKey};
use p256::ecdsa::signature::Verifier;
use rsa::{BoxedUint, PublicKey as RsaPublicKey, pkcs1v15};
use sha2::{Digest, Sha256, Sha512};
use zeroize::Zeroizing;

use crate::base64;
use crate::random::Random;
use crate::wire::{Put, Reader};

pub(crate) const ED25519: &str = "ssh-ed25519";
pub(crate) const ECDSA_P256: &str = "ecdsa-sha2-nistp256";
pub(crate) const RSA: &str = "ssh-rsa";
pub(crate) const RSA_SHA256: &str = "rsa-sha2-256";
pub(crate) const RSA_SHA512: &str = "rsa-sha2-512";

/// Signature algorithms accepted for user authentication, best first.
pub(crate) const USER_SIGNATURE_ALGORITHMS: [&str; 4] =
    [ED25519, ECDSA_P256, RSA_SHA512, RSA_SHA256];

const RSA_MIN_BITS: usize = 2048;
const RSA_MAX_BITS: usize = 8192;

const PEM_BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----";
const PEM_END: &str = "-----END OPENSSH PRIVATE KEY-----";
const MAGIC: &[u8] = b"openssh-key-v1\0";

/// Why a key could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyError {
    /// The text or the binary structure is broken.
    Format,
    /// A key type this crate does not handle.
    Unsupported,
    /// The private key is protected with a passphrase.
    Encrypted,
    /// An RSA key shorter than 2048 bits.
    TooShort,
    /// An RSA key longer than 8192 bits.
    TooLong,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            KeyError::Format => "Invalid key format",
            KeyError::Unsupported => "Unsupported key type",
            KeyError::Encrypted => "Private keys with a passphrase are not supported",
            KeyError::TooShort => "RSA keys shorter than 2048 bits are not accepted",
            KeyError::TooLong => "RSA keys longer than 8192 bits are not accepted",
        })
    }
}

impl core::error::Error for KeyError {}

/// A public key that has been checked: `ssh-ed25519`, `ecdsa-sha2-nistp256`
/// or `ssh-rsa` with 2048 to 8192 bits.
///
/// Two values are equal when they are the same key.
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKey {
    algorithm: &'static str,
    blob: Vec<u8>,
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({} {})", self.algorithm, self.fingerprint())
    }
}

enum Parsed {
    Ed25519(ed25519_dalek::VerifyingKey),
    EcdsaP256(p256::ecdsa::VerifyingKey),
    Rsa(RsaPublicKey),
}

/// Reads and checks a key blob. Returns the parsed key and the blob in its
/// canonical form.
fn parse_blob(blob: &[u8]) -> Result<(Parsed, &'static str, Vec<u8>), KeyError> {
    let format = |_| KeyError::Format;
    let mut r = Reader::new(blob);
    let name = r.string().map_err(format)?;
    let mut canonical = Vec::new();
    let (parsed, algorithm) = if name == ED25519.as_bytes() {
        let point: [u8; 32] = r
            .string()
            .map_err(format)?
            .try_into()
            .map_err(|_| KeyError::Format)?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&point).map_err(|_| KeyError::Format)?;
        canonical.put_string(ED25519);
        canonical.put_string(point);
        (Parsed::Ed25519(key), ED25519)
    } else if name == ECDSA_P256.as_bytes() {
        if r.string().map_err(format)? != b"nistp256" {
            return Err(KeyError::Format);
        }
        let point = r.string().map_err(format)?;
        // Only the uncompressed form, as OpenSSH writes it.
        if point.len() != 65 || point[0] != 4 {
            return Err(KeyError::Format);
        }
        let key =
            p256::ecdsa::VerifyingKey::from_sec1_bytes(point).map_err(|_| KeyError::Format)?;
        canonical.put_string(ECDSA_P256);
        canonical.put_string("nistp256");
        canonical.put_string(point);
        (Parsed::EcdsaP256(key), ECDSA_P256)
    } else if name == RSA.as_bytes() {
        let e = r.mpint().map_err(format)?;
        let n = r.mpint().map_err(format)?;
        let bits = n
            .first()
            .map_or(0, |top| n.len() * 8 - top.leading_zeros() as usize);
        if bits < RSA_MIN_BITS {
            return Err(KeyError::TooShort);
        }
        if bits > RSA_MAX_BITS {
            return Err(KeyError::TooLong);
        }
        if e.len() > 8 {
            return Err(KeyError::Format);
        }
        let key = RsaPublicKey::new_with_size_limits(
            BoxedUint::from_be_slice_vartime(n),
            BoxedUint::from_be_slice_vartime(e),
            RSA_MIN_BITS..=RSA_MAX_BITS,
        )
        .map_err(|_| KeyError::Format)?;
        canonical.put_string(RSA);
        canonical.put_mpint(e);
        canonical.put_mpint(n);
        (Parsed::Rsa(key), RSA)
    } else {
        return Err(KeyError::Unsupported);
    };
    r.end().map_err(format)?;
    Ok((parsed, algorithm, canonical))
}

impl PublicKey {
    /// Reads the binary form used by the protocol and in the base64 part of a
    /// public key line.
    pub fn from_blob(blob: &[u8]) -> Result<PublicKey, KeyError> {
        let (_, algorithm, blob) = parse_blob(blob)?;
        Ok(PublicKey { algorithm, blob })
    }

    /// Reads a line such as `ssh-ed25519 AAAA... user@host` and returns the key
    /// and the comment.
    pub fn from_line(line: &str) -> Result<(PublicKey, &str), KeyError> {
        let line = line.trim();
        let (name, rest) = line.split_once([' ', '\t']).ok_or(KeyError::Format)?;
        let rest = rest.trim_start_matches([' ', '\t']);
        let (data, comment) = rest.split_once([' ', '\t']).unwrap_or((rest, ""));
        if ![ED25519, ECDSA_P256, RSA].contains(&name) {
            return Err(KeyError::Unsupported);
        }
        let blob = base64::decode(data.as_bytes()).ok_or(KeyError::Format)?;
        let key = PublicKey::from_blob(&blob)?;
        if key.algorithm != name {
            return Err(KeyError::Format);
        }
        Ok((key, comment.trim()))
    }

    /// Writes the public key line without a line feed. An empty comment is left out.
    pub fn to_line(&self, comment: &str) -> String {
        let mut line = self.algorithm.to_owned();
        line.push(' ');
        line.push_str(&base64::encode(&self.blob, true));
        if !comment.is_empty() {
            line.push(' ');
            // A line feed would start a second key.
            line.extend(comment.chars().filter(|c| !c.is_control()));
        }
        line
    }

    /// The key type: `ssh-ed25519`, `ecdsa-sha2-nistp256` or `ssh-rsa`.
    pub fn algorithm(&self) -> &'static str {
        self.algorithm
    }

    /// The binary form.
    pub fn blob(&self) -> &[u8] {
        &self.blob
    }

    /// `SHA256:` followed by the unpadded base64 digest, as `ssh-keygen -l` prints it.
    pub fn fingerprint(&self) -> String {
        let mut out = String::from("SHA256:");
        out.push_str(&base64::encode(&Sha256::digest(&self.blob), false));
        out
    }

    /// Checks `signature`, a signature blob that names its algorithm, over `data`.
    /// `algorithm` is the signature algorithm the peer announced.
    pub(crate) fn verify(&self, algorithm: &str, signature: &[u8], data: &[u8]) -> bool {
        self.try_verify(algorithm, signature, data).is_some()
    }

    fn try_verify(&self, algorithm: &str, signature: &[u8], data: &[u8]) -> Option<()> {
        let mut r = Reader::new(signature);
        if r.string().ok()? != algorithm.as_bytes() {
            return None;
        }
        let body = r.string().ok()?;
        r.end().ok()?;
        match parse_blob(&self.blob).ok()?.0 {
            Parsed::Ed25519(key) if algorithm == ED25519 => {
                let sig = ed25519_dalek::Signature::from_slice(body).ok()?;
                key.verify_strict(data, &sig).ok()
            }
            Parsed::EcdsaP256(key) if algorithm == ECDSA_P256 => {
                let mut inner = Reader::new(body);
                let r_part = scalar(inner.mpint().ok()?)?;
                let s_part = scalar(inner.mpint().ok()?)?;
                inner.end().ok()?;
                let sig = p256::ecdsa::Signature::from_scalars(r_part, s_part).ok()?;
                key.verify(data, &sig).ok()
            }
            Parsed::Rsa(key) => {
                // Leading zero bytes may have been dropped by the signer.
                let size = self.rsa_size()?;
                if body.len() > size {
                    return None;
                }
                let mut full = alloc::vec![0; size];
                full[size - body.len()..].copy_from_slice(body);
                let sig = pkcs1v15::Signature::try_from(full.as_slice()).ok()?;
                if algorithm == RSA_SHA256 {
                    pkcs1v15::VerifyingKey::<Sha256>::new(key)
                        .verify(data, &sig)
                        .ok()
                } else if algorithm == RSA_SHA512 {
                    pkcs1v15::VerifyingKey::<Sha512>::new(key)
                        .verify(data, &sig)
                        .ok()
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Length of the modulus in bytes.
    fn rsa_size(&self) -> Option<usize> {
        let mut r = Reader::new(&self.blob);
        r.string().ok()?;
        r.mpint().ok()?;
        Some(r.mpint().ok()?.len())
    }
}

/// Left pads an ECDSA integer to the size of the field.
fn scalar(value: &[u8]) -> Option<[u8; 32]> {
    let mut out = [0; 32];
    let start = 32usize.checked_sub(value.len())?;
    out[start..].copy_from_slice(value);
    Some(out)
}

/// True when a key of this type can produce signatures of this algorithm.
pub(crate) fn key_matches_algorithm(key: &PublicKey, algorithm: &str) -> bool {
    match algorithm {
        ED25519 | ECDSA_P256 => key.algorithm == algorithm,
        RSA_SHA256 | RSA_SHA512 => key.algorithm == RSA,
        _ => false,
    }
}

/// The Ed25519 key that identifies the server. The secret is wiped when the
/// value is dropped.
#[derive(Clone)]
pub struct HostKey {
    signing: SigningKey,
}

impl fmt::Debug for HostKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HostKey({})", self.public().fingerprint())
    }
}

impl HostKey {
    /// Makes a new key from fresh randomness.
    pub fn generate(rng: &mut dyn Random) -> HostKey {
        let mut seed = Zeroizing::new([0u8; 32]);
        rng.fill(seed.as_mut_slice());
        HostKey::from_seed(&seed)
    }

    /// The key that belongs to a 32 byte seed. The seed has to be random and secret.
    pub fn from_seed(seed: &[u8; 32]) -> HostKey {
        HostKey {
            signing: SigningKey::from_bytes(seed),
        }
    }

    /// The public half.
    pub fn public(&self) -> PublicKey {
        let mut blob = Vec::new();
        blob.put_string(ED25519);
        blob.put_string(self.signing.verifying_key().as_bytes());
        PublicKey {
            algorithm: ED25519,
            blob,
        }
    }

    /// Signature blob over `data`.
    pub(crate) fn sign(&self, data: &[u8]) -> Vec<u8> {
        let signature = self.signing.sign(data);
        let mut blob = Vec::new();
        blob.put_string(ED25519);
        blob.put_string(signature.to_bytes());
        blob
    }

    /// Reads an unencrypted private key file in the OpenSSH format, as written
    /// by `ssh-keygen -t ed25519 -N ''` or by [`HostKey::to_openssh`].
    pub fn from_openssh(text: &str) -> Result<HostKey, KeyError> {
        let start = text.find(PEM_BEGIN).ok_or(KeyError::Format)? + PEM_BEGIN.len();
        let length = text[start..].find(PEM_END).ok_or(KeyError::Format)?;
        // Room for everything at once, so that no copy of the secret is left
        // behind by a reallocation.
        let mut body = Zeroizing::new(Vec::with_capacity(length));
        body.extend(
            text[start..start + length]
                .bytes()
                .filter(|b| !b.is_ascii_whitespace()),
        );
        let data = Zeroizing::new(base64::decode(&body).ok_or(KeyError::Format)?);
        let format = |_| KeyError::Format;

        let mut r = Reader::new(&data);
        if r.bytes(MAGIC.len()).map_err(format)? != MAGIC {
            return Err(KeyError::Format);
        }
        let cipher = r.string().map_err(format)?;
        let kdf = r.string().map_err(format)?;
        r.string().map_err(format)?;
        if cipher != b"none" || kdf != b"none" {
            return Err(KeyError::Encrypted);
        }
        if r.u32().map_err(format)? != 1 {
            return Err(KeyError::Unsupported);
        }
        r.string().map_err(format)?;
        let mut private = Reader::new(r.string().map_err(format)?);
        r.end().map_err(format)?;

        let check1 = private.u32().map_err(format)?;
        let check2 = private.u32().map_err(format)?;
        if check1 != check2 {
            return Err(KeyError::Format);
        }
        if private.string().map_err(format)? != ED25519.as_bytes() {
            return Err(KeyError::Unsupported);
        }
        let public = private.string().map_err(format)?;
        let pair = private.string().map_err(format)?;
        private.string().map_err(format)?;
        if private
            .rest()
            .iter()
            .enumerate()
            .any(|(i, &b)| usize::from(b) != i + 1)
        {
            return Err(KeyError::Format);
        }
        if pair.len() != 64 || &pair[32..] != public {
            return Err(KeyError::Format);
        }
        let seed: Zeroizing<[u8; 32]> =
            Zeroizing::new(pair[..32].try_into().map_err(|_| KeyError::Format)?);
        let key = HostKey::from_seed(&seed);
        if key.signing.verifying_key().as_bytes() != public {
            return Err(KeyError::Format);
        }
        Ok(key)
    }

    /// Writes the private key file without a passphrase. The application must
    /// store it readable for its owner only.
    pub fn to_openssh(&self, comment: &str, rng: &mut dyn Random) -> Zeroizing<String> {
        let public = self.signing.verifying_key().to_bytes();
        let mut check = [0; 4];
        rng.fill(&mut check);

        // The capacities keep the secret from being copied around by reallocation.
        let mut private = Zeroizing::new(Vec::with_capacity(160 + comment.len()));
        private.put_bytes(&check);
        private.put_bytes(&check);
        private.put_string(ED25519);
        private.put_string(public);
        let mut pair = Zeroizing::new([0u8; 64]);
        pair[..32].copy_from_slice(&*Zeroizing::new(self.signing.to_bytes()));
        pair[32..].copy_from_slice(&public);
        private.put_string(pair.as_slice());
        private.put_string(comment);
        for pad in 1u8.. {
            if private.len().is_multiple_of(8) {
                break;
            }
            private.push(pad);
        }

        let mut data = Zeroizing::new(Vec::with_capacity(private.len() + 128));
        data.put_bytes(MAGIC);
        data.put_string("none");
        data.put_string("none");
        data.put_string("");
        data.put_u32(1);
        data.put_string(self.public().blob());
        data.put_string(&*private);

        let body = Zeroizing::new(base64::encode(&data, true));
        let mut text = Zeroizing::new(String::with_capacity(body.len() + body.len() / 70 + 80));
        text.push_str(PEM_BEGIN);
        text.push('\n');
        for (i, c) in body.chars().enumerate() {
            text.push(c);
            if i % 70 == 69 {
                text.push('\n');
            }
        }
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(PEM_END);
        text.push('\n');
        text
    }
}

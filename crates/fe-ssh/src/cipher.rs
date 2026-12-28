//! The binary packet protocol of RFC 4253 section 6 with the supported ciphers.
//!
//! One [`Cipher`] protects one direction. The same value type both seals and
//! opens, which keeps the two sides of each algorithm next to each other.

use alloc::vec::Vec;

use aes::{Aes128, Aes256};
use aes_gcm::aead::AeadInOut;
use aes_gcm::{Aes128Gcm, Aes256Gcm, AesGcm};
use chacha20::ChaCha20Legacy;
use chacha20::cipher::{KeyIvInit, StreamCipher, StreamCipherSeek};
use ctr::Ctr128BE;
use hmac::{Hmac, KeyInit, Mac};
use poly1305::Poly1305;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::Error;

/// The largest value of the packet length field that is accepted.
pub(crate) const MAX_PACKET_LENGTH: usize = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CipherAlg {
    ChaCha20Poly1305,
    Aes256Gcm,
    Aes128Gcm,
    Aes256Ctr,
}

pub(crate) const MAC_NAME: &str = "hmac-sha2-256-etm@openssh.com";

impl CipherAlg {
    /// In the order of preference.
    pub const ALL: [CipherAlg; 4] = [
        CipherAlg::ChaCha20Poly1305,
        CipherAlg::Aes256Gcm,
        CipherAlg::Aes128Gcm,
        CipherAlg::Aes256Ctr,
    ];

    pub fn name(self) -> &'static str {
        match self {
            CipherAlg::ChaCha20Poly1305 => "chacha20-poly1305@openssh.com",
            CipherAlg::Aes256Gcm => "aes256-gcm@openssh.com",
            CipherAlg::Aes128Gcm => "aes128-gcm@openssh.com",
            CipherAlg::Aes256Ctr => "aes256-ctr",
        }
    }

    pub fn key_len(self) -> usize {
        match self {
            CipherAlg::ChaCha20Poly1305 => 64,
            CipherAlg::Aes256Gcm | CipherAlg::Aes256Ctr => 32,
            CipherAlg::Aes128Gcm => 16,
        }
    }

    pub fn iv_len(self) -> usize {
        match self {
            CipherAlg::ChaCha20Poly1305 => 0,
            CipherAlg::Aes256Gcm | CipherAlg::Aes128Gcm => 12,
            CipherAlg::Aes256Ctr => 16,
        }
    }

    pub fn mac_key_len(self) -> usize {
        match self {
            CipherAlg::Aes256Ctr => 32,
            _ => 0,
        }
    }

    /// True when the cipher needs a separate MAC to be negotiated.
    pub fn needs_mac(self) -> bool {
        self == CipherAlg::Aes256Ctr
    }
}

/// The nonce of `aes*-gcm@openssh.com`: a fixed part and a counter that
/// advances with every packet.
pub(crate) struct GcmNonce([u8; 12]);

impl GcmNonce {
    fn next(&mut self) -> [u8; 12] {
        let current = self.0;
        let mut counter = [0; 8];
        counter.copy_from_slice(&self.0[4..]);
        let next = u64::from_be_bytes(counter).wrapping_add(1);
        self.0[4..].copy_from_slice(&next.to_be_bytes());
        current
    }
}

/// Protection of one direction.
#[allow(clippy::large_enum_variant)]
pub(crate) enum Cipher {
    /// Before the first `NEWKEYS`.
    None,
    ChaCha {
        payload_key: Zeroizing<[u8; 32]>,
        length_key: Zeroizing<[u8; 32]>,
    },
    Gcm256(Aes256Gcm, GcmNonce),
    Gcm128(Aes128Gcm, GcmNonce),
    CtrEtm {
        stream: Ctr128BE<Aes256>,
        mac: Hmac<Sha256>,
    },
}

fn chacha(key: &[u8; 32], seq: u32) -> ChaCha20Legacy {
    let nonce = u64::from(seq).to_be_bytes();
    ChaCha20Legacy::new(key.into(), &nonce.into())
}

/// Poly1305 keyed with the first block of the payload stream.
fn poly_tag(payload_key: &[u8; 32], seq: u32, data: &[u8]) -> [u8; 16] {
    let mut key = Zeroizing::new([0u8; 32]);
    chacha(payload_key, seq).apply_keystream(key.as_mut_slice());
    Poly1305::new((&*key).into()).compute_unpadded(data).into()
}

fn gcm_seal<A>(
    cipher: &AesGcm<A, aes_gcm::aead::consts::U12>,
    nonce: &mut GcmNonce,
    packet: &mut [u8],
) -> [u8; 16]
where
    AesGcm<A, aes_gcm::aead::consts::U12>:
        AeadInOut<NonceSize = aes_gcm::aead::consts::U12, TagSize = aes_gcm::aead::consts::U16>,
{
    let (aad, body) = packet.split_at_mut(4);
    match cipher.encrypt_inout_detached(&nonce.next().into(), aad, body.into()) {
        Ok(tag) => tag.into(),
        // GCM only refuses data of many gigabytes.
        Err(_) => unreachable!("packet too long for GCM"),
    }
}

fn gcm_open<A>(
    cipher: &AesGcm<A, aes_gcm::aead::consts::U12>,
    nonce: &mut GcmNonce,
    aad: &[u8],
    body: &mut [u8],
    tag: &[u8],
) -> Result<(), Error>
where
    AesGcm<A, aes_gcm::aead::consts::U12>:
        AeadInOut<NonceSize = aes_gcm::aead::consts::U12, TagSize = aes_gcm::aead::consts::U16>,
{
    let tag: [u8; 16] = tag.try_into().map_err(|_| Error::Integrity)?;
    cipher
        .decrypt_inout_detached(&nonce.next().into(), aad, body.into(), &tag.into())
        .map_err(|_| Error::Integrity)
}

impl Cipher {
    /// `key`, `iv` and `mac_key` have the lengths that `alg` asks for.
    pub fn new(alg: CipherAlg, key: &[u8], iv: &[u8], mac_key: &[u8]) -> Result<Cipher, Error> {
        let bad = |_| Error::KeyExchange;
        Ok(match alg {
            CipherAlg::ChaCha20Poly1305 => {
                let (payload, length) = key.split_at_checked(32).ok_or(Error::KeyExchange)?;
                let mut payload_key = Zeroizing::new([0; 32]);
                let mut length_key = Zeroizing::new([0; 32]);
                if length.len() != 32 {
                    return Err(Error::KeyExchange);
                }
                payload_key.copy_from_slice(payload);
                length_key.copy_from_slice(length);
                Cipher::ChaCha {
                    payload_key,
                    length_key,
                }
            }
            CipherAlg::Aes256Gcm => Cipher::Gcm256(
                Aes256Gcm::new_from_slice(key).map_err(bad)?,
                GcmNonce(iv.try_into().map_err(|_| Error::KeyExchange)?),
            ),
            CipherAlg::Aes128Gcm => Cipher::Gcm128(
                Aes128Gcm::new_from_slice(key).map_err(bad)?,
                GcmNonce(iv.try_into().map_err(|_| Error::KeyExchange)?),
            ),
            CipherAlg::Aes256Ctr => Cipher::CtrEtm {
                stream: Ctr128BE::<Aes256>::new_from_slices(key, iv).map_err(bad)?,
                mac: <Hmac<Sha256> as KeyInit>::new_from_slice(mac_key).map_err(bad)?,
            },
        })
    }

    fn block(&self) -> usize {
        match self {
            Cipher::None | Cipher::ChaCha { .. } => 8,
            _ => 16,
        }
    }

    fn tag_len(&self) -> usize {
        match self {
            Cipher::None => 0,
            Cipher::ChaCha { .. } | Cipher::Gcm256(..) | Cipher::Gcm128(..) => 16,
            Cipher::CtrEtm { .. } => 32,
        }
    }

    /// Bytes of the length field that count towards the block alignment.
    fn aligned_prefix(&self) -> usize {
        match self {
            Cipher::None => 4,
            _ => 0,
        }
    }

    /// Appends the packet that carries `payload` to `out`. `padding` fills the
    /// padding with random bytes.
    pub fn seal(
        &mut self,
        seq: u32,
        payload: &[u8],
        padding: &mut dyn FnMut(&mut [u8]),
        out: &mut Vec<u8>,
    ) {
        let block = self.block();
        let unpadded = self.aligned_prefix() + 1 + payload.len();
        let mut pad = block - unpadded % block;
        if pad < 4 {
            pad += block;
        }
        let length = 1 + payload.len() + pad;
        let start = out.len();
        out.reserve(4 + length + self.tag_len());
        // Payloads are built by this crate and are far below the limit.
        out.extend_from_slice(&(length as u32).to_be_bytes());
        out.push(pad as u8);
        out.extend_from_slice(payload);
        let pad_at = out.len();
        out.resize(pad_at + pad, 0);
        padding(&mut out[pad_at..]);

        let packet = &mut out[start..];
        match self {
            Cipher::None => {}
            Cipher::ChaCha {
                payload_key,
                length_key,
            } => {
                chacha(length_key, seq).apply_keystream(&mut packet[..4]);
                let mut stream = chacha(payload_key, seq);
                stream.seek(64u64);
                stream.apply_keystream(&mut packet[4..]);
                let tag = poly_tag(payload_key, seq, packet);
                out.extend_from_slice(&tag);
            }
            Cipher::Gcm256(cipher, nonce) => {
                let tag = gcm_seal(cipher, nonce, packet);
                out.extend_from_slice(&tag);
            }
            Cipher::Gcm128(cipher, nonce) => {
                let tag = gcm_seal(cipher, nonce, packet);
                out.extend_from_slice(&tag);
            }
            Cipher::CtrEtm { stream, mac } => {
                stream.apply_keystream(&mut packet[4..]);
                let mut mac = mac.clone();
                mac.update(&seq.to_be_bytes());
                mac.update(packet);
                out.extend_from_slice(&mac.finalize().into_bytes());
            }
        }
    }

    /// The number of bytes of the whole packet, tag included, that starts with
    /// `head`. Does not change any state.
    pub fn packet_size(&self, seq: u32, head: [u8; 4]) -> Result<usize, Error> {
        let mut head = head;
        if let Cipher::ChaCha { length_key, .. } = self {
            chacha(length_key, seq).apply_keystream(&mut head);
        }
        let length = u32::from_be_bytes(head) as usize;
        // One byte of padding length, one of message type and four of padding.
        if !(6..=MAX_PACKET_LENGTH).contains(&length)
            || !(length + self.aligned_prefix()).is_multiple_of(self.block())
        {
            return Err(Error::PacketSize);
        }
        Ok(4 + length + self.tag_len())
    }

    /// Checks and decrypts one packet of the size that [`Cipher::packet_size`]
    /// gave and returns its payload, which is never empty.
    pub fn open(&mut self, seq: u32, packet: &[u8]) -> Result<Zeroizing<Vec<u8>>, Error> {
        let body_end = packet
            .len()
            .checked_sub(self.tag_len())
            .filter(|&end| end > 4)
            .ok_or(Error::PacketSize)?;
        let (body, tag) = packet.split_at(body_end);
        let mut data = Zeroizing::new(body[4..].to_vec());
        // Every mode checks the tag before it uses the decrypted bytes.
        match self {
            Cipher::None => {}
            Cipher::ChaCha { payload_key, .. } => {
                let expected = poly_tag(payload_key, seq, body);
                if !bool::from(expected.ct_eq(tag)) {
                    return Err(Error::Integrity);
                }
                let mut stream = chacha(payload_key, seq);
                stream.seek(64u64);
                stream.apply_keystream(&mut data);
            }
            Cipher::Gcm256(cipher, nonce) => {
                gcm_open(cipher, nonce, &body[..4], &mut data, tag)?;
            }
            Cipher::Gcm128(cipher, nonce) => {
                gcm_open(cipher, nonce, &body[..4], &mut data, tag)?;
            }
            Cipher::CtrEtm { stream, mac } => {
                let mut mac = mac.clone();
                mac.update(&seq.to_be_bytes());
                mac.update(body);
                mac.verify_slice(tag).map_err(|_| Error::Integrity)?;
                stream.apply_keystream(&mut data);
            }
        }
        let padding = usize::from(*data.first().ok_or(Error::PacketSize)?);
        let end = data
            .len()
            .checked_sub(padding)
            .filter(|&end| padding >= 4 && end > 1)
            .ok_or(Error::PacketSize)?;
        data.truncate(end);
        data.remove(0);
        Ok(data)
    }
}

// Round keys have to be wiped on drop. This stops compiling when the `zeroize`
// feature of `aes` gets lost.
const _: fn() = || {
    fn wiped<T: zeroize::ZeroizeOnDrop>() {}
    wiped::<Aes128>();
    wiped::<Aes256>();
    // The counter mode keeps unused key stream in a buffer.
    wiped::<Ctr128BE<Aes256>>();
};

#[cfg(test)]
#[path = "tests/cipher.rs"]
mod tests;

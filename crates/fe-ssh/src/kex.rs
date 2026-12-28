//! Algorithm negotiation, the key exchange methods and key derivation
//! (RFC 4253 sections 7 and 8, RFC 8731 and the ML-KEM hybrid of
//! draft-ietf-sshm-mlkem-hybrid-kex).

use alloc::vec::Vec;

use ml_kem::kem::Encapsulate;
use ml_kem::{EncapsulationKey, MlKem768};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as X25519Public, StaticSecret};
use zeroize::Zeroizing;

use crate::Error;
use crate::cipher::{CipherAlg, MAC_NAME};
use crate::key::ED25519;
use crate::msg;
use crate::random::{Adapter, Random};
use crate::wire::{Put, Reader};

const STRICT_CLIENT: &str = "kex-strict-c-v00@openssh.com";
const STRICT_SERVER: &str = "kex-strict-s-v00@openssh.com";
const EXT_INFO_CLIENT: &str = "ext-info-c";

/// Bytes of an ML-KEM-768 encapsulation key.
pub(crate) const MLKEM_KEY_LEN: usize = 1184;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum KexAlg {
    MlKem768X25519,
    Curve25519,
    Curve25519LibSsh,
}

impl KexAlg {
    /// In the order of preference.
    pub const ALL: [KexAlg; 3] = [
        KexAlg::MlKem768X25519,
        KexAlg::Curve25519,
        KexAlg::Curve25519LibSsh,
    ];

    pub fn name(self) -> &'static str {
        match self {
            KexAlg::MlKem768X25519 => "mlkem768x25519-sha256",
            KexAlg::Curve25519 => "curve25519-sha256",
            KexAlg::Curve25519LibSsh => "curve25519-sha256@libssh.org",
        }
    }
}

/// The outcome of comparing the two `KEXINIT` messages.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Negotiated {
    pub kex: KexAlg,
    pub client_to_server: CipherAlg,
    pub server_to_client: CipherAlg,
    /// Both sides want strict key exchange.
    pub strict: bool,
    /// The client accepts `EXT_INFO`.
    pub ext_info: bool,
    /// The client sent a guessed first packet that has to be dropped.
    pub skip_guess: bool,
}

/// Our `KEXINIT` payload.
pub(crate) fn server_kexinit(cookie: [u8; 16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(512);
    out.put_u8(msg::KEXINIT);
    out.put_bytes(&cookie);
    let mut kex: Vec<&str> = KexAlg::ALL.iter().map(|k| k.name()).collect();
    kex.push(STRICT_SERVER);
    out.put_name_list(&kex);
    out.put_name_list(&[ED25519]);
    let ciphers: Vec<&str> = CipherAlg::ALL.iter().map(|c| c.name()).collect();
    out.put_name_list(&ciphers);
    out.put_name_list(&ciphers);
    out.put_name_list(&[MAC_NAME]);
    out.put_name_list(&[MAC_NAME]);
    out.put_name_list(&["none"]);
    out.put_name_list(&["none"]);
    out.put_name_list(&[]);
    out.put_name_list(&[]);
    out.put_bool(false);
    out.put_u32(0);
    out
}

fn has(list: &str, name: &str) -> bool {
    list.split(',').any(|item| item == name)
}

/// The first name on the client's list that we also support.
fn choose<T: Copy>(
    client: &str,
    ours: &[T],
    name: impl Fn(T) -> &'static str,
    kind: &'static str,
) -> Result<T, Error> {
    client
        .split(',')
        .find_map(|wanted| ours.iter().copied().find(|&item| name(item) == wanted))
        .ok_or(Error::NoCommonAlgorithm(kind))
}

/// Applies the rules of RFC 4253 section 7.1 to the client's `KEXINIT`.
pub(crate) fn negotiate(payload: &[u8]) -> Result<Negotiated, Error> {
    let mut r = Reader::new(payload);
    if r.u8()? != msg::KEXINIT {
        return Err(Error::Protocol("expected KEXINIT"));
    }
    r.bytes(16)?;
    let mut lists = [""; 10];
    for list in &mut lists {
        *list = r.utf8()?;
    }
    let guess_follows = r.boolean()?;
    r.u32()?;
    let [
        kex_list,
        hostkey_list,
        enc_cs,
        enc_sc,
        mac_cs,
        mac_sc,
        comp_cs,
        comp_sc,
        _,
        _,
    ] = lists;

    let kex = choose(kex_list, &KexAlg::ALL, KexAlg::name, "key exchange")?;
    choose(hostkey_list, &[ED25519], |name| name, "host key")?;
    let client_to_server = choose(enc_cs, &CipherAlg::ALL, CipherAlg::name, "cipher")?;
    let server_to_client = choose(enc_sc, &CipherAlg::ALL, CipherAlg::name, "cipher")?;
    for (cipher, macs) in [(client_to_server, mac_cs), (server_to_client, mac_sc)] {
        if cipher.needs_mac() && !has(macs, MAC_NAME) {
            return Err(Error::NoCommonAlgorithm("MAC"));
        }
    }
    if !has(comp_cs, "none") || !has(comp_sc, "none") {
        return Err(Error::NoCommonAlgorithm("compression"));
    }

    let guess_right = kex_list.split(',').next() == Some(KexAlg::ALL[0].name())
        && hostkey_list.split(',').next() == Some(ED25519);
    Ok(Negotiated {
        kex,
        client_to_server,
        server_to_client,
        strict: has(kex_list, STRICT_CLIENT),
        ext_info: has(kex_list, EXT_INFO_CLIENT),
        skip_guess: guess_follows && !guess_right,
    })
}

/// X25519 with a fresh key. Returns our public key and the shared secret.
fn x25519(peer: &[u8], rng: &mut dyn Random) -> Result<([u8; 32], Zeroizing<[u8; 32]>), Error> {
    let peer: [u8; 32] = peer.try_into().map_err(|_| Error::KeyExchange)?;
    let mut seed = Zeroizing::new([0u8; 32]);
    rng.fill(seed.as_mut_slice());
    let secret = StaticSecret::from(*seed);
    let public = X25519Public::from(&secret);
    let shared = secret.diffie_hellman(&X25519Public::from(peer));
    // An all zero result means the peer sent a point of small order.
    if !shared.was_contributory() {
        return Err(Error::KeyExchange);
    }
    Ok((public.to_bytes(), Zeroizing::new(shared.to_bytes())))
}

/// The server's half of a key exchange.
pub(crate) struct Exchange {
    /// `Q_S` or `S_REPLY` for the reply message.
    pub server_value: Vec<u8>,
    /// The shared secret `K` in the encoding that hashes use: an mpint for
    /// Curve25519, a string for the hybrid method.
    pub secret: Zeroizing<Vec<u8>>,
}

pub(crate) fn exchange(
    alg: KexAlg,
    client_value: &[u8],
    rng: &mut dyn Random,
) -> Result<Exchange, Error> {
    // Room for the longest encoding, so that the secret is never reallocated.
    let mut secret = Zeroizing::new(Vec::with_capacity(40));
    let server_value = match alg {
        KexAlg::Curve25519 | KexAlg::Curve25519LibSsh => {
            let (public, shared) = x25519(client_value, rng)?;
            secret.put_mpint(shared.as_slice());
            public.to_vec()
        }
        KexAlg::MlKem768X25519 => {
            let (pq, classical) = client_value
                .split_at_checked(MLKEM_KEY_LEN)
                .ok_or(Error::KeyExchange)?;
            let pq = pq.try_into().map_err(|_| Error::KeyExchange)?;
            // Also does the input check that FIPS 203 requires.
            let key = EncapsulationKey::<MlKem768>::new(pq).map_err(|_| Error::KeyExchange)?;
            let (public, shared) = x25519(classical, rng)?;
            let (ciphertext, mut pq_shared) = key.encapsulate_with_rng(&mut Adapter(rng));
            let mut hash = Sha256::new();
            hash.update(pq_shared);
            hash.update(*shared);
            zeroize::Zeroize::zeroize(pq_shared.as_mut_slice());
            let key = Zeroizing::new(<[u8; 32]>::from(hash.finalize()));
            secret.put_string(key.as_slice());
            let mut reply = ciphertext.to_vec();
            reply.extend_from_slice(&public);
            reply
        }
    };
    Ok(Exchange {
        server_value,
        secret,
    })
}

/// The exchange hash `H`. `parts` are `V_C`, `V_S`, `I_C`, `I_S`, `K_S`, the
/// client value and the server value, each hashed as a string. `secret` is
/// already encoded.
pub(crate) fn exchange_hash(parts: [&[u8]; 7], secret: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        // Every part is far shorter than 4 GiB.
        hash.update((part.len() as u32).to_be_bytes());
        hash.update(part);
    }
    hash.update(secret);
    hash.finalize().into()
}

/// Key material of RFC 4253 section 7.2. `letter` is `b'A'` to `b'F'`.
pub(crate) fn derive(
    secret: &[u8],
    hash: &[u8; 32],
    session_id: &[u8; 32],
    letter: u8,
    len: usize,
) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(len.next_multiple_of(32)));
    while out.len() < len {
        let mut h = Sha256::new();
        h.update(secret);
        h.update(hash);
        if out.is_empty() {
            h.update([letter]);
            h.update(session_id);
        } else {
            h.update(&out);
        }
        let block = Zeroizing::new(<[u8; 32]>::from(h.finalize()));
        out.extend_from_slice(block.as_slice());
    }
    out.truncate(len);
    out
}

#[cfg(test)]
#[path = "tests/kex.rs"]
mod tests;

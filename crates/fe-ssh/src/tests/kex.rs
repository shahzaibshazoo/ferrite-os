//! Known answer tests, with expected values from an independent implementation.

use alloc::vec::Vec;

use super::*;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// A shared secret with its top bit set, encoded as an mpint.
fn secret() -> Vec<u8> {
    let mut value = [0; 32];
    value[0] = 0x80;
    for (i, b) in value.iter_mut().enumerate().skip(1) {
        *b = i as u8 - 1;
    }
    let mut out = Vec::new();
    out.put_mpint(&value);
    assert_eq!(out[..5], [0, 0, 0, 33, 0]);
    out
}

#[test]
fn key_derivation() {
    let hash = [0x11; 32];
    let session = [0x22; 32];
    assert_eq!(
        *derive(&secret(), &hash, &session, b'C', 64),
        hex(
            "3cb419dfcbf15bb89b5d8b0372aea16b633d872ccab114ec3d6a0aadd8bee7343426a3c956a5f9a9\
             97be5063c927ecbe488c3bb78a5768edc94b4cfe9ef26289"
        )
    );
    assert_eq!(
        *derive(&secret(), &hash, &session, b'F', 100),
        hex(
            "c7dd39a59b850735548a75353fbb9fd88ef8a28e547eddcd847cc1fb7ae00362c1ebb2e0db6ad0d4\
             e2104883f195f54dcf6c637380f59eea89e0336ff5e6ea0cb14b01f427b5e83f7993125ec1d769e5\
             6c8f71cb6729e3892ebd7fabfac05e2ec3754ca0"
        )
    );
    // Shorter keys are a prefix of longer ones.
    assert_eq!(
        *derive(&secret(), &hash, &session, b'C', 12),
        derive(&secret(), &hash, &session, b'C', 64)[..12]
    );
}

#[test]
fn exchange_hash_layout() {
    let hash = exchange_hash(
        [
            b"SSH-2.0-client",
            b"SSH-2.0-server",
            b"IC",
            b"IS",
            b"KS",
            b"QC",
            b"QS",
        ],
        &secret(),
    );
    assert_eq!(
        hash.as_slice(),
        hex("0c8bb980e75150cc848e21ab6ac3a3e00693bab0a4be87f959fc75945cc919f1")
    );
}

#[test]
fn x25519_matches_rfc7748() {
    let bob_public = hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
    let alice_private = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
    let mut rng = move |out: &mut [u8]| out.copy_from_slice(&alice_private);
    let (public, shared) = x25519(&bob_public, &mut rng).unwrap();
    assert_eq!(
        public.as_slice(),
        hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
    );
    assert_eq!(
        shared.as_slice(),
        hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
    );
}

#[test]
fn bad_client_values_are_refused() {
    let mut rng = |out: &mut [u8]| out.fill(3);
    for alg in KexAlg::ALL {
        for len in [0, 31, 33, 1215, 1217] {
            assert!(
                exchange(alg, &alloc::vec![9; len], &mut rng).is_err(),
                "{alg:?} {len}"
            );
        }
        // The all zero point gives an all zero secret.
        assert!(exchange(alg, &[0; 32], &mut rng).is_err());
    }
    // Coefficients of an ML-KEM key have to be below 3329 (FIPS 203 section 7.2).
    let hybrid = KexAlg::MlKem768X25519;
    let mut value = alloc::vec![9; MLKEM_KEY_LEN + 32];
    assert!(exchange(hybrid, &value, &mut rng).is_ok());
    value[..2].copy_from_slice(&[0xff, 0x0f]);
    assert!(exchange(hybrid, &value, &mut rng).is_err());
    // A good ML-KEM key with a point of small order.
    let mut value = alloc::vec![9; MLKEM_KEY_LEN + 32];
    value[MLKEM_KEY_LEN..].fill(0);
    assert!(exchange(hybrid, &value, &mut rng).is_err());
}

fn kexinit(lists: [&str; 8], guess: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.put_u8(msg::KEXINIT);
    out.put_bytes(&[0; 16]);
    for list in lists {
        out.put_string(list);
    }
    out.put_string("");
    out.put_string("");
    out.put_bool(guess);
    out.put_u32(0);
    out
}

const OPENSSH: [&str; 8] = [
    "sntrup761x25519-sha512,mlkem768x25519-sha256,curve25519-sha256,ext-info-c,\
     kex-strict-c-v00@openssh.com",
    "ecdsa-sha2-nistp256,ssh-ed25519",
    "aes128-ctr,aes256-gcm@openssh.com,chacha20-poly1305@openssh.com",
    "chacha20-poly1305@openssh.com",
    "umac-64-etm@openssh.com",
    "umac-64-etm@openssh.com",
    "none,zlib@openssh.com",
    "none",
];

#[test]
fn the_client_order_decides() {
    let n = negotiate(&kexinit(OPENSSH, false)).unwrap();
    assert_eq!(n.kex, KexAlg::MlKem768X25519);
    assert_eq!(n.client_to_server, CipherAlg::Aes256Gcm);
    assert_eq!(n.server_to_client, CipherAlg::ChaCha20Poly1305);
    assert!(n.strict && n.ext_info && !n.skip_guess);
}

#[test]
fn missing_algorithms_are_named() {
    for (at, value, kind) in [
        (0, "diffie-hellman-group14-sha256", "key exchange"),
        (1, "ssh-rsa", "host key"),
        (2, "aes128-cbc", "cipher"),
        (3, "", "cipher"),
        (6, "zlib", "compression"),
        (7, "zlib", "compression"),
    ] {
        let mut lists = OPENSSH;
        lists[at] = value;
        assert_eq!(
            negotiate(&kexinit(lists, false)).unwrap_err(),
            Error::NoCommonAlgorithm(kind)
        );
    }
    // The MAC only matters for the cipher that uses one.
    let mut lists = OPENSSH;
    lists[2] = "aes256-ctr";
    assert_eq!(
        negotiate(&kexinit(lists, false)).unwrap_err(),
        Error::NoCommonAlgorithm("MAC")
    );
    lists[4] = "hmac-sha2-256-etm@openssh.com";
    assert!(negotiate(&kexinit(lists, false)).is_ok());
}

#[test]
fn a_wrong_guess_is_skipped() {
    assert!(negotiate(&kexinit(OPENSSH, true)).unwrap().skip_guess);
    let mut lists = OPENSSH;
    lists[0] = "mlkem768x25519-sha256";
    // The host key guess still differs.
    assert!(negotiate(&kexinit(lists, true)).unwrap().skip_guess);
    lists[1] = "ssh-ed25519";
    assert!(!negotiate(&kexinit(lists, true)).unwrap().skip_guess);
}

#[test]
fn truncated_kexinit_is_an_error() {
    let full = kexinit(OPENSSH, false);
    for cut in 0..full.len() {
        assert!(negotiate(&full[..cut]).is_err(), "{cut}");
    }
}

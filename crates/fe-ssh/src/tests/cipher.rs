//! Known answer tests. The expected packets were computed with an independent
//! implementation (Python `cryptography`, which uses OpenSSL), with zero based
//! keys and padding bytes of 0xAB.

use alloc::vec;
use alloc::vec::Vec;

use super::*;

const PAYLOAD_1: &[u8] = b"\x5e\x00\x00\x00\x00\x00\x00\x00\x0bhello world";

fn payload_2() -> Vec<u8> {
    (0..40).collect()
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn pad(out: &mut [u8]) {
    out.fill(0xab);
}

/// Seals the payloads in order with a fresh cipher, compares with `expected`
/// and opens them again with another fresh cipher.
fn check(make: impl Fn() -> Cipher, first_seq: u32, packets: &[(&[u8], &str)]) {
    let mut sealer = make();
    let mut opener = make();
    for (i, (payload, expected)) in packets.iter().enumerate() {
        let seq = first_seq.wrapping_add(i as u32);
        let mut out = vec![0x77; 3];
        sealer.seal(seq, payload, &mut pad, &mut out);
        assert_eq!(out[..3], [0x77; 3], "output is appended");
        assert_eq!(out[3..], hex(expected), "packet {i}");
        let packet = &out[3..];
        let head = *packet.first_chunk::<4>().unwrap();
        assert_eq!(opener.packet_size(seq, head), Ok(packet.len()));
        assert_eq!(opener.open(seq, packet).unwrap().as_slice(), *payload);
    }
}

fn counting(n: u8) -> Vec<u8> {
    (0..n).collect()
}

fn gcm_iv() -> [u8; 12] {
    // The invocation counter is about to wrap, the fixed part must not change.
    let mut iv = [0xff; 12];
    iv[..4].copy_from_slice(&[0, 0, 0, 9]);
    iv
}

fn make(alg: CipherAlg) -> Cipher {
    let (key, iv, mac) = match alg {
        CipherAlg::ChaCha20Poly1305 => (counting(64), vec![], vec![]),
        CipherAlg::Aes128Gcm => (counting(16), gcm_iv().to_vec(), vec![]),
        CipherAlg::Aes256Gcm => (counting(32), gcm_iv().to_vec(), vec![]),
        CipherAlg::Aes256Ctr => (counting(32), vec![0xff; 16], (100..132).collect()),
    };
    assert_eq!(key.len(), alg.key_len());
    assert_eq!(iv.len(), alg.iv_len());
    assert_eq!(mac.len(), alg.mac_key_len());
    Cipher::new(alg, &key, &iv, &mac).unwrap()
}

#[test]
fn chacha20_poly1305_openssh() {
    check(
        || make(CipherAlg::ChaCha20Poly1305),
        7,
        &[(
            PAYLOAD_1,
            "a39afc8a231815434e832a5e6c66d395bbe3bc0c43dd425a1a489628ebc1b0742bf8a8ffd0c98cb5\
             481465d21487a355e0f3d535",
        )],
    );
    check(
        || make(CipherAlg::ChaCha20Poly1305),
        u32::MAX,
        &[(
            &payload_2(),
            "b90ee4800e920d99ad00d1e4913ea2b8798a0fa019aa2804dc3bce6e453cff5a35fb0b25df7af8af\
             d871689ec5eb8959bdb45a330b299608afbde1421930a7800593e5e6",
        )],
    );
}

#[test]
fn aes128_gcm_openssh() {
    check(
        || make(CipherAlg::Aes128Gcm),
        0,
        &[
            (
                PAYLOAD_1,
                "000000205c2c93495536e5610374f9dd4d9b9559ff2718cfb4b63d03b7b0866f9baef7b5cc80cc98\
                 51c810c276f0ede65719db68",
            ),
            (
                &payload_2(),
                "0000003037c921aff6c9104bfee12f52f1cad9816e0361d10fa2216ad01e8fc76a83212c16889e9a\
                 f49c46a62a55a90d7d0ad1c31b26971bd04bd90ad77c15ae0150bf26",
            ),
        ],
    );
}

#[test]
fn aes256_gcm_openssh() {
    check(
        || make(CipherAlg::Aes256Gcm),
        0,
        &[
            (
                PAYLOAD_1,
                "00000020cf840224ee79413baa5eb09488ebd7fdc5e02864c5da870518ff2d5b8cd9840b6ca074cd\
                 4152a17cc902e924774bd4ab",
            ),
            (
                &payload_2(),
                "0000003076591efc883e0ecfbccb1b1d0b2e8f0758eb8230e6b34480a0726ebda3ecc7b664905d35\
                 833645f1bcaae1167f15c0b188bbb7db646c92dcce7910bc5ceeac2d",
            ),
        ],
    );
}

#[test]
fn aes256_ctr_with_etm_mac() {
    check(
        || make(CipherAlg::Aes256Ctr),
        3,
        &[
            (
                PAYLOAD_1,
                "00000020e2c7e41d4ca770da538c791e31e338ce85ff72da4ee2347b025831c17685dc2b7de86f59\
                 78ae9ac402a6a1192e85dfc42db36b4fbc04b3fe9e1890e4607620bb",
            ),
            (
                &payload_2(),
                "00000030f75d77ac49bd9ae3a1fe923b43ce3b3301aca4cca63896ab1fb0b02f03308c87cd637771\
                 0ba54509a73518286e54f6fdfc19c11938a838a9af1eb56f1c29d4d077bdd22902e11dfab1dddb9c\
                 5c619306",
            ),
        ],
    );
}

#[test]
fn packets_before_the_first_keys() {
    check(
        || Cipher::None,
        0,
        &[(
            PAYLOAD_1,
            "0000001c075e000000000000000b68656c6c6f20776f726c64ababababababab",
        )],
    );
}

#[test]
fn every_payload_length_is_padded_correctly() {
    for alg in CipherAlg::ALL {
        let mut sealer = make(alg);
        let mut opener = make(alg);
        for len in 1..80usize {
            let payload = vec![len as u8; len];
            let mut out = Vec::new();
            sealer.seal(len as u32, &payload, &mut pad, &mut out);
            let head = *out.first_chunk::<4>().unwrap();
            assert_eq!(opener.packet_size(len as u32, head), Ok(out.len()));
            assert_eq!(
                opener.open(len as u32, &out).unwrap().as_slice(),
                payload.as_slice()
            );
        }
    }
}

#[test]
fn any_changed_bit_is_noticed() {
    for alg in CipherAlg::ALL {
        let mut out = Vec::new();
        make(alg).seal(5, PAYLOAD_1, &mut pad, &mut out);
        for at in 0..out.len() {
            for bit in [1, 0x80] {
                let mut bad = out.clone();
                bad[at] ^= bit;
                let mut opener = make(alg);
                let head = *bad.first_chunk::<4>().unwrap();
                let opened = match opener.packet_size(5, head) {
                    // A changed length asks for another number of bytes.
                    Ok(size) if size != bad.len() => continue,
                    Ok(_) => opener.open(5, &bad),
                    Err(e) => Err(e),
                };
                assert!(opened.is_err(), "{alg:?} byte {at} bit {bit}");
            }
        }
    }
}

#[test]
fn wrong_sequence_number_fails() {
    for alg in [CipherAlg::ChaCha20Poly1305, CipherAlg::Aes256Ctr] {
        let mut out = Vec::new();
        make(alg).seal(5, PAYLOAD_1, &mut pad, &mut out);
        assert!(make(alg).open(6, &out).is_err(), "{alg:?}");
    }
}

#[test]
fn impossible_lengths_are_refused_at_once() {
    let none = Cipher::None;
    for length in [0u32, 4, 5, 13, MAX_PACKET_LENGTH as u32 + 4, u32::MAX] {
        assert_eq!(
            none.packet_size(0, length.to_be_bytes()),
            Err(Error::PacketSize),
            "{length}"
        );
    }
    assert_eq!(none.packet_size(0, 12u32.to_be_bytes()), Ok(16));
    let largest = MAX_PACKET_LENGTH as u32 - 4;
    assert!(none.packet_size(0, largest.to_be_bytes()).is_ok());
}

#[test]
fn bad_padding_is_refused() {
    // Length 12: padding length byte, then 11 bytes.
    for padding in [0u8, 3, 11, 12, 200] {
        let mut packet = vec![0, 0, 0, 12, padding];
        packet.resize(16, 1);
        assert_eq!(
            Cipher::None.open(0, &packet).unwrap_err(),
            Error::PacketSize,
            "{padding}"
        );
    }
}

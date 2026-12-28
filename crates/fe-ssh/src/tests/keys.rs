//! Key files, fingerprints and signatures. The keys were made for these tests
//! with `ssh-keygen`, the RSA and ECDSA signatures with OpenSSL.

use alloc::vec::Vec;

use super::client::rng;
use crate::wire::Put;
use crate::{HostKey, KeyError, PublicKey};

const DATA: &[u8] = b"data to be signed";
const ED_PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\nQyNTUxOQAAACBo1UPX7W+vpw6BoxMvGlym9Je4qY6NJqQVVBue+9KhgwAAAJDHFFplxxRa\nZQAAAAtzc2gtZWQyNTUxOQAAACBo1UPX7W+vpw6BoxMvGlym9Je4qY6NJqQVVBue+9Khgw\nAAAEDYjzsGoKliIrBqyZAcJu2J03uL9WVWS3YwlnXcjBhlWmjVQ9ftb6+nDoGjEy8aXKb0\nl7ipjo0mpBVUG5770qGDAAAACHRlc3Qga2V5AQIDBAU=\n-----END OPENSSH PRIVATE KEY-----\n";
const ED_PUBLIC: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGjVQ9ftb6+nDoGjEy8aXKb0l7ipjo0mpBVUG5770qGD test key";
const ED_FINGERPRINT: &str = "SHA256:VAQYoNPlkHdBb+d0yiSeySjbsXxhwmNcqgvz7rrHDI4";
const ENCRYPTED_PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABALmWxsMS\nUv267K7JEJftE+AAAAIAAAAAEAAAAzAAAAC3NzaC1lZDI1NTE5AAAAIA71b3CUZHjNZVqW\n0l1o9bIL624PiTKCK7YS1aTJPj9cAAAAkEE0+dSVO5FmXlmQNeTIHZaI2NDwQP8TctMmxr\n3bjneTBiqsQJOQkq26EfKwH4KSFVtLnmtv+6TRUmMwxLL9tGEycMV98gRw9i+qOc7m/WEm\nVVzIBTUbbubI/7ofQ5d5lntJg4pSTFv0Uju9iw37VhwtuUst53iWLabIidgiEhTkdE67PF\nnFAsxuF7nzh1rTjA==\n-----END OPENSSH PRIVATE KEY-----\n";
const RSA_PUBLIC: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCxtNeT5Lbc6NwQSZ24A8C4YJPNCN6kTEubpXP5ksPWRIFgG075Pj5XhBGEZiRt4yCCQkCqdmpbR555ZjM1c+BAWKaSeegxZ7pMkVKquChqdR2830YNlNaH6fUz0n6BlptEUsJwVXLq0aNL0vSuF37ezAsWLoelMUH9fbpAqInbJA6BuzcdhANOcNZZlcjAe43ZGFxnLrUAM4POuo5LlrsQY7cEX0+43+mIpClzebRI5rgLBaXkFQLwuLSQheuRwYvzdtwVb90EIjS2Ua74cEA1S25JbuJTm9o7JqnXwoi8kxgBQwS/WP4rOgxYKRiuLQLEhfVU324Minqq8aiwDMvX rsa test";
const RSA_FINGERPRINT: &str = "SHA256:JWo1G19IDeBleS6c68dOhWxAHr1/BjJTA73FYnTvOxM";
const RSA_SHORT_PUBLIC: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQDuowJQoEbAwHT0c9F0MFk3COjBFEp0MBvLaZP2jLFN25dlM7WLnRyV60ZQ0NU1bh9mRwq9sf+h6VjGxcGcQBcS5qtiFaXe2PJ5uYvbQNvh4YH2UrELYKxgttJU6Wn6fodvOkHK2Su8whFrBh3axE5wiMrS64uBwpciSEXta4gEdw== short";
const EC_PUBLIC: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBGdMM5FL6sLKXz6mgnlunZSKwUIyK0moa2tTsFkfUcNUDnWIyfxho7Gm6u7qihSebobeaAb++xQYDRnekWC2R/k= ec test";
const EC_FINGERPRINT: &str = "SHA256:9WEirhhDOtdEF/0rN/ju6PY7Dr1RPVwMkRvJP9Y8K9M";
const RSA_SHA256_SIGNATURE: &str = "9bb5831ef5e051bf7ddc24c0739b8955416d786e1787edea040b5602bad58d2f03a029dd37da6bdb8535d5f904decc4d28780b41bd7a1d8831a87916e21ac71b866c67ec7614ccd266a091abc8c9a72562f617f7404f061c4822d5c16b7a938e8908bd47276ad65f75da800ad838f8b57d139b992b88e095862888e09a7a321d6a9e84589d1c73aa6e3ed154cc3b4d2a6cd6d52933c3e0371725dcad4f4e84627ed15d082652b412b19789bded95d1b4456accc78a3a9dbdf6ff71e9e800feed304a4078d90b42949795d10bc6244d389c1601b5724c8bc2ab6af6cdcdb80b4f2fa33180a29b18d61036e56e76315cb82e3fc9d9102f9109819c581ef80b85ab";
const RSA_SHA512_SIGNATURE: &str = "182640d8be4da21016c194fff6e586da44edefaa8098ea060f5123f2dc86e15d5e125ddd4250b15a6e79b0f86ec495109f4beb731da44658d725ff4db021e4565e822be6c389b7a7adfc7973b649468491aa1383c698f4504259792e3c5f70e0b2898efe8f3db3daacbbc19ecee916191c69ede53fed69c66bdd799f303f3f6a67e6908a3771c6d490a5b043bdc733b85552ad95982cd8d6e2bbe4ddd59d4f687cf039b789d489b26de3e94712a2d5abbe085d4b69803425958ca6567d130b58218a87b7070a4ac2416971414463a2f9f99db140d8f9b1e68a41450ef1c1d321babbd8b23f1650b9a473daa21c20c663bbc54d636d94406a7a5c58dec22be86d";
const EC_R: &str = "f3d3557fc48cd8343d6d37c154a048057bc51f6a53bbf194aa6a3ba2ccaeae0b";
const EC_S: &str = "82aca95a0950f67a5597d96286098e2bf922c70867170d53189a6d3c1a4ff90f";

fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn signature(algorithm: &str, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.put_string(algorithm);
    out.put_string(body);
    out
}

/// Every single bit of the body matters, and so does every byte of the data.
fn verifies_exactly(key: &PublicKey, algorithm: &str, good: &[u8]) {
    assert!(key.verify(algorithm, good, DATA), "{algorithm}");
    assert!(!key.verify(algorithm, good, b"data to be signeD"));
    assert!(!key.verify(algorithm, good, b""));
    for at in (0..good.len()).step_by(3) {
        let mut bad = good.to_vec();
        bad[at] ^= 0x10;
        assert!(!key.verify(algorithm, &bad, DATA), "{algorithm} {at}");
    }
    for cut in 0..good.len() {
        assert!(!key.verify(algorithm, &good[..cut], DATA));
    }
    let mut long = good.to_vec();
    long.push(0);
    assert!(!key.verify(algorithm, &long, DATA));
}

#[test]
fn private_key_from_ssh_keygen() {
    let key = HostKey::from_openssh(ED_PRIVATE).unwrap();
    let (public, comment) = PublicKey::from_line(ED_PUBLIC).unwrap();
    assert_eq!(comment, "test key");
    assert_eq!(key.public(), public);
    assert_eq!(public.fingerprint(), ED_FINGERPRINT);
    assert_eq!(public.to_line(comment), ED_PUBLIC);
    let signature = key.sign(DATA);
    verifies_exactly(&public, "ssh-ed25519", &signature);
}

#[test]
fn written_private_keys_can_be_read_again() {
    for comment in ["", "host@ferrite", "a comment that makes padding differ"] {
        let key = HostKey::generate(&mut rng(9));
        let text = key.to_openssh(comment, &mut rng(2));
        assert!(text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
        assert!(text.ends_with("-----END OPENSSH PRIVATE KEY-----\n"));
        assert!(text.lines().all(|line| line.len() <= 70));
        let read = HostKey::from_openssh(&text).unwrap();
        assert_eq!(read.public(), key.public());
    }
}

#[test]
fn broken_and_protected_private_keys_are_refused() {
    assert_eq!(
        HostKey::from_openssh(ENCRYPTED_PRIVATE).unwrap_err(),
        KeyError::Encrypted
    );
    assert_eq!(HostKey::from_openssh("").unwrap_err(), KeyError::Format);
    // Every cut of the file fails without a panic.
    for cut in 0..ED_PRIVATE.len() - 1 {
        assert!(HostKey::from_openssh(&ED_PRIVATE[..cut]).is_err(), "{cut}");
    }
    // A changed public key inside the private part is noticed.
    let body_at = ED_PRIVATE.find('\n').unwrap() + 1;
    for at in (body_at + 200..body_at + 300).step_by(7) {
        let mut bytes = ED_PRIVATE.as_bytes().to_vec();
        if bytes[at] == b'\n' {
            continue;
        }
        bytes[at] = if bytes[at] == b'A' { b'B' } else { b'A' };
        let text = alloc::string::String::from_utf8(bytes).unwrap();
        // Either refused or, when only the comment changed, the same key.
        if let Ok(key) = HostKey::from_openssh(&text) {
            assert_eq!(
                key.public(),
                HostKey::from_openssh(ED_PRIVATE).unwrap().public()
            );
        }
    }
}

#[test]
fn rsa_keys_and_signatures() {
    let (key, comment) = PublicKey::from_line(RSA_PUBLIC).unwrap();
    assert_eq!(comment, "rsa test");
    assert_eq!(key.algorithm(), "ssh-rsa");
    assert_eq!(key.fingerprint(), RSA_FINGERPRINT);
    assert_eq!(key.to_line(comment), RSA_PUBLIC);
    for (algorithm, body) in [
        ("rsa-sha2-256", RSA_SHA256_SIGNATURE),
        ("rsa-sha2-512", RSA_SHA512_SIGNATURE),
    ] {
        verifies_exactly(&key, algorithm, &signature(algorithm, &hex(body)));
    }
    // The hash has to be the announced one.
    let wrong = signature("rsa-sha2-512", &hex(RSA_SHA256_SIGNATURE));
    assert!(!key.verify("rsa-sha2-512", &wrong, DATA));
    // SHA-1 signatures are not accepted under any name.
    let sha1 = signature("ssh-rsa", &hex(RSA_SHA256_SIGNATURE));
    assert!(!key.verify("ssh-rsa", &sha1, DATA));
    assert_eq!(
        PublicKey::from_line(RSA_SHORT_PUBLIC).unwrap_err(),
        KeyError::TooShort
    );
}

#[test]
fn ecdsa_keys_and_signatures() {
    let (key, _) = PublicKey::from_line(EC_PUBLIC).unwrap();
    assert_eq!(key.algorithm(), "ecdsa-sha2-nistp256");
    assert_eq!(key.fingerprint(), EC_FINGERPRINT);
    let mut body = Vec::new();
    body.put_mpint(&hex(EC_R));
    body.put_mpint(&hex(EC_S));
    let good = signature("ecdsa-sha2-nistp256", &body);
    verifies_exactly(&key, "ecdsa-sha2-nistp256", &good);
    assert!(!key.verify("ssh-ed25519", &good, DATA));
}

#[test]
fn public_key_lines_that_are_wrong() {
    let data = ED_PUBLIC.split(' ').nth(1).unwrap();
    for (line, error) in [
        ("", KeyError::Format),
        ("ssh-ed25519", KeyError::Format),
        ("ssh-ed25519 !!!!", KeyError::Format),
        ("ssh-dss AAAA", KeyError::Unsupported),
        (&alloc::format!("ssh-rsa {data}"), KeyError::Format),
        (
            &alloc::format!("ssh-ed25519 {}", &data[..40]),
            KeyError::Format,
        ),
        (&alloc::format!("ssh-ed25519 {data}AAAA"), KeyError::Format),
    ] {
        assert_eq!(PublicKey::from_line(line).unwrap_err(), error, "{line}");
    }
}

#[test]
fn any_damage_to_a_key_blob_is_survived() {
    for line in [ED_PUBLIC, RSA_PUBLIC, EC_PUBLIC] {
        let blob = PublicKey::from_line(line).unwrap().0.blob().to_vec();
        for cut in 0..blob.len() {
            assert!(PublicKey::from_blob(&blob[..cut]).is_err());
        }
        for at in 0..blob.len() {
            let mut bad = blob.clone();
            bad[at] ^= 0xff;
            let _ = PublicKey::from_blob(&bad);
        }
    }
}

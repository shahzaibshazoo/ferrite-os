//! Base64, hexadecimal and percent encoding.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// The text was not validly encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError {
    /// Byte offset of the problem.
    pub position: usize,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid input at byte {}", self.position)
    }
}

impl core::error::Error for DecodeError {}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode_with(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut bits = 0u32;
        for (i, &b) in chunk.iter().enumerate() {
            bits |= u32::from(b) << (16 - 8 * i);
        }
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(alphabet[(bits >> (18 - 6 * i)) as usize & 63]));
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

fn decode_with(text: &str, alphabet: &[u8; 64]) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut bits = 0u32;
    let mut count = 0;
    let mut padding = 0;
    for (position, b) in text.bytes().enumerate() {
        if b.is_ascii_whitespace() {
            continue;
        }
        let error = DecodeError { position };
        if b == b'=' {
            padding += 1;
            if count < 2 || count + padding > 4 {
                return Err(error);
            }
            continue;
        }
        if padding > 0 {
            return Err(error);
        }
        let value = alphabet.iter().position(|&a| a == b).ok_or(error)?;
        bits = bits << 6 | value as u32;
        count += 1;
        if count == 4 {
            out.extend_from_slice(&bits.to_be_bytes()[1..]);
            bits = 0;
            count = 0;
        }
    }
    let error = DecodeError {
        position: text.len(),
    };
    if padding > 0 && count + padding != 4 {
        return Err(error);
    }
    match count {
        0 => {}
        // The unused low bits must be zero, so that each value has one spelling.
        2 if bits & 0xF == 0 => out.push((bits >> 4) as u8),
        3 if bits & 0x3 == 0 => out.extend_from_slice(&((bits >> 2) as u16).to_be_bytes()),
        _ => return Err(error),
    }
    Ok(out)
}

/// Standard Base64 with padding, on one line.
pub fn base64_encode(data: &[u8]) -> String {
    encode_with(data, STANDARD, true)
}

/// Reads standard Base64. White space is ignored and padding may be left out.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    decode_with(text, STANDARD)
}

/// The URL safe alphabet of RFC 4648, without padding.
pub fn base64url_encode(data: &[u8]) -> String {
    encode_with(data, URL, false)
}

/// Reads URL safe Base64.
pub fn base64url_decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    decode_with(text, URL)
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Two lower case digits for each byte.
pub fn hex_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for &b in data {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 15)]));
    }
    out
}

fn hex_digit(b: u8) -> Option<u8> {
    char::from(b).to_digit(16).map(|d| d as u8)
}

/// Reads hexadecimal digits of either case, without separators.
pub fn hex_decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for (i, pair) in bytes.chunks(2).enumerate() {
        let error = |position| DecodeError { position };
        let high = hex_digit(pair[0]).ok_or(error(2 * i))?;
        let low = *pair.get(1).ok_or(error(2 * i + 1))?;
        let low = hex_digit(low).ok_or(error(2 * i + 1))?;
        out.push(high << 4 | low);
    }
    Ok(out)
}

fn percent_with(data: &[u8], keep: &[u8], plus_for_space: bool) -> String {
    let mut out = String::with_capacity(data.len());
    for &b in data {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || keep.contains(&b) {
            out.push(char::from(b));
        } else if b == b' ' && plus_for_space {
            out.push('+');
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)].to_ascii_uppercase()));
            out.push(char::from(HEX[usize::from(b & 15)].to_ascii_uppercase()));
        }
    }
    out
}

/// Encodes everything but letters, digits and `-._~`, for one part of a URL.
pub fn percent_encode(data: &[u8]) -> String {
    percent_with(data, b"", false)
}

/// Encodes a path, keeping `/` and the other characters a path may hold.
pub fn percent_encode_path(path: &str) -> String {
    percent_with(path.as_bytes(), b"/!$&'()*+,;=:@", false)
}

/// Encodes a form field, where a space becomes `+`.
pub fn form_encode(data: &[u8]) -> String {
    percent_with(data, b"*", true)
}

fn percent_decode_with(text: &str, plus_is_space: bool) -> Result<Vec<u8>, DecodeError> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let high = bytes.get(i + 1).copied().and_then(hex_digit);
                let low = bytes.get(i + 2).copied().and_then(hex_digit);
                let (Some(high), Some(low)) = (high, low) else {
                    return Err(DecodeError { position: i });
                };
                out.push(high << 4 | low);
                i += 2;
            }
            b'+' if plus_is_space => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    Ok(out)
}

/// Undoes `%XX`. A `%` without two digits after it is an error.
pub fn percent_decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    percent_decode_with(text, false)
}

/// Undoes the form encoding, where `+` is a space.
pub fn form_decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    percent_decode_with(text, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn base64_known_values() {
        // The test vectors of RFC 4648.
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(plain.as_bytes()), coded);
            assert_eq!(base64_decode(coded).unwrap(), plain.as_bytes());
            let bare = coded.trim_end_matches('=');
            assert_eq!(base64_decode(bare).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64_encode(&[0xfb, 0xff]), "+/8=");
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64url_decode("-_8").unwrap(), [0xfb, 0xff]);
        assert_eq!(base64_decode("Zm9v\n YmFy\n").unwrap(), b"foobar");
    }

    #[test]
    fn base64_round_trips() {
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        for len in (0..64).chain([255, 256, 257, 1000]) {
            let part = &data[..len];
            assert_eq!(base64_decode(&base64_encode(part)).unwrap(), part);
            assert_eq!(base64url_decode(&base64url_encode(part)).unwrap(), part);
        }
    }

    #[test]
    fn base64_rejects_bad_input() {
        for bad in [
            "Z", "Zg=", "Zg===", "=", "Z===", "Zm9v=", "Zg==Zg==", "Zm 9v!", "Zh==", "Zm9=", "-_8",
        ] {
            assert!(base64_decode(bad).is_err(), "{bad}");
        }
        assert_eq!(base64_decode("ab*d"), Err(DecodeError { position: 2 }));
    }

    #[test]
    fn hex() {
        assert_eq!(hex_encode(&[0, 1, 0xab, 0xff]), "0001abff");
        assert_eq!(hex_decode("0001ABff").unwrap(), [0, 1, 0xab, 0xff]);
        assert_eq!(hex_decode("").unwrap(), vec![0u8; 0]);
        assert_eq!(hex_decode("abc"), Err(DecodeError { position: 3 }));
        assert_eq!(hex_decode("ag"), Err(DecodeError { position: 1 }));
        assert_eq!(hex_decode("é"), Err(DecodeError { position: 0 }));
    }

    #[test]
    fn percent() {
        assert_eq!(percent_encode(b"a b&c=d/~"), "a%20b%26c%3Dd%2F~");
        assert_eq!(percent_encode_path("/a b/c?#%é"), "/a%20b/c%3F%23%25%C3%A9");
        assert_eq!(form_encode(b"a b+c"), "a+b%2Bc");
        assert_eq!(percent_decode("a%20b+%c3%A9").unwrap(), "a b+é".as_bytes());
        assert_eq!(form_decode("a+b%2B").unwrap(), b"a b+");
        for bad in ["%", "%2", "%zz", "a%é"] {
            assert!(percent_decode(bad).is_err(), "{bad}");
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(percent_decode(&percent_encode(&all)).unwrap(), all);
        assert_eq!(form_decode(&form_encode(&all)).unwrap(), all);
    }
}

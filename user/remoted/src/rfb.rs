//! RFB 3.3 / 3.7 / 3.8 wire protocol, strict incremental client parser,
//! server message builders, and Extended Clipboard support.

use core::fmt;

use fe_display::MAX_CLIPBOARD;
use fe_ulib::prelude::*;

use crate::pixel::PixelFormat;
use crate::zlib::{ZlibDecoder, ZlibEncoder};

/// RFB server protocol banner (`RFB 003.008\n`).
pub const SERVER_BANNER: &[u8; 12] = b"RFB 003.008\n";

/// RFB security type: Invalid / failed.
pub const SEC_INVALID: u8 = 0;
/// RFB security type: None (offered ONLY on loopback 127.0.0.1).
pub const SEC_NONE: u8 = 1;

/// Encoding: Raw pixels.
pub const ENC_RAW: i32 = 0;
/// Encoding: CopyRect.
pub const ENC_COPY_RECT: i32 = 1;
/// Encoding: Hextile.
pub const ENC_HEXTILE: i32 = 5;
/// Encoding: Zlib.
pub const ENC_ZLIB: i32 = 6;
/// Encoding: ZRLE.
pub const ENC_ZRLE: i32 = 16;

/// Pseudo-encoding: Rich Cursor.
pub const PSEUDO_CURSOR: i32 = -239;
/// Pseudo-encoding: DesktopSize.
pub const PSEUDO_DESKTOP_SIZE: i32 = -223;
/// Pseudo-encoding: LastRect.
pub const PSEUDO_LAST_RECT: i32 = -224;
/// Pseudo-encoding: ExtendedDesktopSize.
pub const PSEUDO_EXTENDED_DESKTOP_SIZE: i32 = -308;
/// Pseudo-encoding: Extended Clipboard (`0xC0A1E5CE` as signed i32).
pub const PSEUDO_EXTENDED_CLIPBOARD: i32 = -1_063_131_698;

/// Extended Clipboard format flag: UTF-8 plain text.
pub const EXT_CLIP_TEXT: u32 = 1 << 0;
/// Extended Clipboard action flag: capability exchange.
pub const EXT_CLIP_CAPS: u32 = 1 << 24;
/// Extended Clipboard action flag: request clipboard data.
pub const EXT_CLIP_REQUEST: u32 = 1 << 25;
/// Extended Clipboard action flag: peek available formats.
pub const EXT_CLIP_PEEK: u32 = 1 << 26;
/// Extended Clipboard action flag: notify formats available.
pub const EXT_CLIP_NOTIFY: u32 = 1 << 27;
/// Extended Clipboard action flag: provide compressed clipboard data.
pub const EXT_CLIP_PROVIDE: u32 = 1 << 28;
/// Mask of all Extended Clipboard action bits (bits 24..31).
pub const EXT_CLIP_ACTION_MASK: u32 = 0xFF00_0000;

/// Maximum encodings accepted in one `SetEncodings` message.
pub const MAX_CLIENT_ENCODINGS: usize = 256;
/// Maximum screens accepted in `SetDesktopSize`.
pub const MAX_CLIENT_SCREENS: usize = 16;
/// Maximum compressed/raw wire payload accepted in `ClientCutText`.
pub const MAX_CUT_TEXT_WIRE: usize = MAX_CLIPBOARD + 64;
/// Maximum buffered unread bytes per client before disconnecting.
pub const MAX_CLIENT_READ_BUFFER: usize = MAX_CUT_TEXT_WIRE + 4096;

/// Server-to-client message type IDs.
pub mod s2c {
    /// FramebufferUpdate.
    pub const FRAMEBUFFER_UPDATE: u8 = 0;
    /// SetColourMapEntries.
    pub const SET_COLOUR_MAP_ENTRIES: u8 = 1;
    /// Bell.
    pub const BELL: u8 = 2;
    /// ServerCutText (standard and Extended Clipboard).
    pub const SERVER_CUT_TEXT: u8 = 3;
}

/// Client-to-server message type IDs.
pub mod c2s {
    /// SetPixelFormat.
    pub const SET_PIXEL_FORMAT: u8 = 0;
    /// SetEncodings.
    pub const SET_ENCODINGS: u8 = 2;
    /// FramebufferUpdateRequest.
    pub const FRAMEBUFFER_UPDATE_REQUEST: u8 = 3;
    /// KeyEvent.
    pub const KEY_EVENT: u8 = 4;
    /// PointerEvent.
    pub const POINTER_EVENT: u8 = 5;
    /// ClientCutText (standard and Extended Clipboard).
    pub const CLIENT_CUT_TEXT: u8 = 6;
    /// SetDesktopSize (ExtendedDesktopSize client request).
    pub const SET_DESKTOP_SIZE: u8 = 251;
}

/// Negotiated RFB protocol version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RfbVersion {
    /// RFB 3.3.
    V3_3,
    /// RFB 3.7.
    V3_7,
    /// RFB 3.8.
    V3_8,
}

/// Protocol error returned when a client sends invalid or hostile bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RfbError {
    /// Malformed or unsupported version banner.
    BadVersion,
    /// Unsupported security type selected by client.
    BadSecurityType(u8),
    /// Unknown client-to-server message type.
    UnknownMessage(u8),
    /// Invalid `PIXEL_FORMAT` fields.
    InvalidPixelFormat,
    /// Message field or payload exceeds safety limits.
    LimitExceeded(&'static str),
    /// Malformed Extended Clipboard message or corrupt compressed data.
    BadExtendedClipboard,
}

impl fmt::Display for RfbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RfbError::BadVersion => f.write_str("invalid or unsupported RFB version banner"),
            RfbError::BadSecurityType(t) => write!(f, "unsupported RFB security type {t}"),
            RfbError::UnknownMessage(m) => write!(f, "unknown RFB client message {m}"),
            RfbError::InvalidPixelFormat => f.write_str("invalid RFB pixel format"),
            RfbError::LimitExceeded(what) => write!(f, "RFB limit exceeded: {what}"),
            RfbError::BadExtendedClipboard => f.write_str("malformed extended clipboard payload"),
        }
    }
}

/// Parse a 12-byte client RFB version string (`RFB XXX.YYY\n`).
pub fn parse_client_version(banner: &[u8; 12]) -> Result<RfbVersion, RfbError> {
    if &banner[0..4] != b"RFB " || banner[7] != b'.' || banner[11] != b'\n' {
        return Err(RfbError::BadVersion);
    }
    let major = parse_3digits(&banner[4..7]).ok_or(RfbError::BadVersion)?;
    let minor = parse_3digits(&banner[8..11]).ok_or(RfbError::BadVersion)?;
    if major < 3 || (major == 3 && minor < 3) {
        return Err(RfbError::BadVersion);
    }
    if major == 3 && minor < 7 {
        Ok(RfbVersion::V3_3)
    } else if major == 3 && minor == 7 {
        Ok(RfbVersion::V3_7)
    } else {
        Ok(RfbVersion::V3_8)
    }
}

fn parse_3digits(b: &[u8]) -> Option<u32> {
    if b.len() != 3 || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(u32::from(b[0] - b'0') * 100 + u32::from(b[1] - b'0') * 10 + u32::from(b[2] - b'0'))
}

/// Decoded Extended Clipboard sub-message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtendedClipboard {
    /// Peer advertises capabilities (`flags` includes `EXT_CLIP_CAPS`).
    Caps {
        /// Supported format and action flags.
        flags: u32,
        /// Maximum uncompressed text size advertised (if `EXT_CLIP_TEXT` set).
        max_text_size: u32,
    },
    /// Peer requests clipboard content for `formats`.
    Request {
        /// Requested format bitmask.
        formats: u32,
    },
    /// Peer peeks which clipboard formats are available.
    Peek,
    /// Peer notifies that clipboard formats are available.
    Notify {
        /// Available format bitmask.
        formats: u32,
    },
    /// Peer provides UTF-8 clipboard text.
    ProvideText(String),
    /// Peer provided clipboard data without `EXT_CLIP_TEXT` (non-text format, ignored).
    ProvideOther {
        /// Format bitmask carried by the frame.
        formats: u32,
    },
}

/// Screen descriptor inside `SetDesktopSize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenInfo {
    /// Screen ID.
    pub id: u32,
    /// X offset.
    pub x: u16,
    /// Y offset.
    pub y: u16,
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
    /// Flags.
    pub flags: u32,
}

/// Decoded client-to-server RFB message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMessage {
    /// Client requested a new pixel format.
    SetPixelFormat(PixelFormat),
    /// Client sent its preferred encoding and pseudo-encoding list.
    SetEncodings(Vec<i32>),
    /// Client requested a framebuffer update.
    FramebufferUpdateRequest {
        /// Incremental update when `true`, full refresh when `false`.
        incremental: bool,
        /// Requested X origin.
        x: u16,
        /// Requested Y origin.
        y: u16,
        /// Requested width.
        width: u16,
        /// Requested height.
        height: u16,
    },
    /// Keyboard event.
    KeyEvent {
        /// Key pressed (`true`) or released (`false`).
        down: bool,
        /// X11 keysym.
        keysym: u32,
    },
    /// Pointer motion, buttons, and wheel.
    PointerEvent {
        /// 8-bit RFB button mask.
        button_mask: u8,
        /// X position in framebuffer pixels.
        x: u16,
        /// Y position in framebuffer pixels.
        y: u16,
    },
    /// Standard RFB `ClientCutText` decoded to UTF-8.
    ClientCutText(String),
    /// Extended Clipboard message carried inside negative-length `ClientCutText`.
    ExtendedClipboard(ExtendedClipboard),
    /// Client requested a desktop resize (`SetDesktopSize`, msg 251).
    SetDesktopSize {
        /// Requested width.
        width: u16,
        /// Requested height.
        height: u16,
        /// Screen layout entries.
        screens: Vec<ScreenInfo>,
    },
}

/// Parse one complete client-to-server RFB message from `buf`.
///
/// Returns `Ok(None)` when more bytes are needed, `Ok(Some((msg, consumed)))`
/// when a complete message was parsed, or `Err(RfbError)` on malformed or
/// out-of-bounds input.
pub fn parse_client_message(buf: &[u8]) -> Result<Option<(ClientMessage, usize)>, RfbError> {
    let Some(&msg_type) = buf.first() else {
        return Ok(None);
    };
    match msg_type {
        c2s::SET_PIXEL_FORMAT => {
            if buf.len() < 20 {
                return Ok(None);
            }
            let pf_bytes: [u8; 16] = buf[4..20].try_into().expect("slice len 16");
            let pf = PixelFormat::from_bytes(&pf_bytes).ok_or(RfbError::InvalidPixelFormat)?;
            Ok(Some((ClientMessage::SetPixelFormat(pf), 20)))
        }
        c2s::SET_ENCODINGS => {
            if buf.len() < 4 {
                return Ok(None);
            }
            let count = usize::from(u16::from_be_bytes([buf[2], buf[3]]));
            if count > MAX_CLIENT_ENCODINGS {
                return Err(RfbError::LimitExceeded("too many encodings"));
            }
            let total = 4 + count * 4;
            if buf.len() < total {
                return Ok(None);
            }
            let mut encodings = Vec::with_capacity(count);
            for i in 0..count {
                let off = 4 + i * 4;
                encodings.push(i32::from_be_bytes([
                    buf[off],
                    buf[off + 1],
                    buf[off + 2],
                    buf[off + 3],
                ]));
            }
            Ok(Some((ClientMessage::SetEncodings(encodings), total)))
        }
        c2s::FRAMEBUFFER_UPDATE_REQUEST => {
            if buf.len() < 10 {
                return Ok(None);
            }
            let incremental = buf[1] != 0;
            let x = u16::from_be_bytes([buf[2], buf[3]]);
            let y = u16::from_be_bytes([buf[4], buf[5]]);
            let width = u16::from_be_bytes([buf[6], buf[7]]);
            let height = u16::from_be_bytes([buf[8], buf[9]]);
            Ok(Some((
                ClientMessage::FramebufferUpdateRequest {
                    incremental,
                    x,
                    y,
                    width,
                    height,
                },
                10,
            )))
        }
        c2s::KEY_EVENT => {
            if buf.len() < 8 {
                return Ok(None);
            }
            let down = buf[1] != 0;
            let keysym = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
            Ok(Some((ClientMessage::KeyEvent { down, keysym }, 8)))
        }
        c2s::POINTER_EVENT => {
            if buf.len() < 6 {
                return Ok(None);
            }
            let button_mask = buf[1];
            let x = u16::from_be_bytes([buf[2], buf[3]]);
            let y = u16::from_be_bytes([buf[4], buf[5]]);
            Ok(Some((ClientMessage::PointerEvent { button_mask, x, y }, 6)))
        }
        c2s::CLIENT_CUT_TEXT => {
            if buf.len() < 8 {
                return Ok(None);
            }
            let raw_len = i32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
            if raw_len >= 0 {
                let len = raw_len as usize;
                if len > MAX_CLIPBOARD {
                    return Err(RfbError::LimitExceeded(
                        "ClientCutText exceeds MAX_CLIPBOARD",
                    ));
                }
                let total = 8 + len;
                if buf.len() < total {
                    return Ok(None);
                }
                let text = decode_cut_text(&buf[8..total]);
                Ok(Some((ClientMessage::ClientCutText(text), total)))
            } else {
                // Extended Clipboard: negative length carries byte length of extended payload.
                let abs_len = raw_len.unsigned_abs() as usize;
                if !(4..=MAX_CUT_TEXT_WIRE).contains(&abs_len) {
                    return Err(RfbError::LimitExceeded(
                        "ExtendedClipboard payload out of bounds",
                    ));
                }
                let total = 8 + abs_len;
                if buf.len() < total {
                    return Ok(None);
                }
                let ext = parse_extended_clipboard(&buf[8..total])?;
                Ok(Some((ClientMessage::ExtendedClipboard(ext), total)))
            }
        }
        c2s::SET_DESKTOP_SIZE => {
            if buf.len() < 8 {
                return Ok(None);
            }
            let width = u16::from_be_bytes([buf[2], buf[3]]);
            let height = u16::from_be_bytes([buf[4], buf[5]]);
            let num_screens = usize::from(buf[6]);
            if num_screens > MAX_CLIENT_SCREENS {
                return Err(RfbError::LimitExceeded(
                    "too many screens in SetDesktopSize",
                ));
            }
            let total = 8 + num_screens * 16;
            if buf.len() < total {
                return Ok(None);
            }
            let mut screens = Vec::with_capacity(num_screens);
            for i in 0..num_screens {
                let off = 8 + i * 16;
                screens.push(ScreenInfo {
                    id: u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]),
                    x: u16::from_be_bytes([buf[off + 4], buf[off + 5]]),
                    y: u16::from_be_bytes([buf[off + 6], buf[off + 7]]),
                    width: u16::from_be_bytes([buf[off + 8], buf[off + 9]]),
                    height: u16::from_be_bytes([buf[off + 10], buf[off + 11]]),
                    flags: u32::from_be_bytes([
                        buf[off + 12],
                        buf[off + 13],
                        buf[off + 14],
                        buf[off + 15],
                    ]),
                });
            }
            Ok(Some((
                ClientMessage::SetDesktopSize {
                    width,
                    height,
                    screens,
                },
                total,
            )))
        }
        other => Err(RfbError::UnknownMessage(other)),
    }
}

/// Decode standard RFB `ClientCutText` bytes.
///
/// Modern viewers occasionally send UTF-8 directly, while RFC 6143 defines
/// ISO-8859-1 (Latin-1). If `bytes` is valid UTF-8 it is preserved directly;
/// otherwise each byte is mapped as ISO-8859-1 to its Unicode code point.
pub fn decode_cut_text(bytes: &[u8]) -> String {
    if let Ok(s) = core::str::from_utf8(bytes) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        out.push(char::from(b));
    }
    out
}

/// Encode UTF-8 text into ISO-8859-1 bytes for legacy `ServerCutText`.
pub fn encode_cut_text_latin1(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let cp = u32::from(ch);
        if cp <= 0xFF {
            out.push(cp as u8);
        } else {
            out.push(b'?');
        }
    }
    out
}

/// Parse an Extended Clipboard payload (`[u32 flags][body...]`).
pub fn parse_extended_clipboard(payload: &[u8]) -> Result<ExtendedClipboard, RfbError> {
    if payload.len() < 4 {
        return Err(RfbError::BadExtendedClipboard);
    }
    let flags = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let action = flags & EXT_CLIP_ACTION_MASK;
    let body = &payload[4..];

    if action & EXT_CLIP_CAPS != 0 {
        // Count how many format bits (bits 0..15) are set; each may carry a u32 max size.
        let mut max_text_size = 0u32;
        if flags & EXT_CLIP_TEXT != 0 && body.len() >= 4 {
            max_text_size = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        }
        return Ok(ExtendedClipboard::Caps {
            flags,
            max_text_size,
        });
    }
    if action & EXT_CLIP_REQUEST != 0 {
        return Ok(ExtendedClipboard::Request {
            formats: flags & 0xFFFF,
        });
    }
    if action & EXT_CLIP_PEEK != 0 {
        return Ok(ExtendedClipboard::Peek);
    }
    if action & EXT_CLIP_NOTIFY != 0 {
        return Ok(ExtendedClipboard::Notify {
            formats: flags & 0xFFFF,
        });
    }
    if action & EXT_CLIP_PROVIDE != 0 {
        if flags & EXT_CLIP_TEXT == 0 {
            return Ok(ExtendedClipboard::ProvideOther {
                formats: flags & 0xFFFF,
            });
        }
        let decompressed = ZlibDecoder::decompress_oneshot(body, MAX_CLIPBOARD + 8)
            .map_err(|_| RfbError::BadExtendedClipboard)?;
        if decompressed.len() < 4 {
            return Err(RfbError::BadExtendedClipboard);
        }
        let text_len = u32::from_be_bytes([
            decompressed[0],
            decompressed[1],
            decompressed[2],
            decompressed[3],
        ]) as usize;
        if text_len > MAX_CLIPBOARD + 1 || decompressed.len() < 4 + text_len {
            return Err(RfbError::BadExtendedClipboard);
        }
        let mut slice = &decompressed[4..4 + text_len];
        // Strip optional trailing NUL byte per TigerVNC Extended Clipboard convention.
        if slice.last() == Some(&0) {
            slice = &slice[..slice.len() - 1];
        }
        let text = core::str::from_utf8(slice)
            .map_err(|_| RfbError::BadExtendedClipboard)?
            .to_owned();
        return Ok(ExtendedClipboard::ProvideText(text));
    }

    Err(RfbError::BadExtendedClipboard)
}

/// Truncate a UTF-8 string to at most `max_bytes` bytes on a valid char boundary.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Write `ServerInit` message to `out`.
pub fn write_server_init(
    width: u16,
    height: u16,
    pixel_format: PixelFormat,
    name: &str,
    out: &mut Vec<u8>,
) {
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.extend_from_slice(&pixel_format.to_bytes());
    let name_bytes = truncate_utf8(name, 256).as_bytes();
    out.extend_from_slice(&(name_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(name_bytes);
}

/// Write `SetColourMapEntries` message for 8-bit indexed color mode.
pub fn write_colour_map_entries(out: &mut Vec<u8>) {
    let entries = PixelFormat::default_colour_map_rgb16();
    out.push(s2c::SET_COLOUR_MAP_ENTRIES);
    out.push(0); // padding
    out.extend_from_slice(&0u16.to_be_bytes()); // first_colour = 0
    out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
    for (r, g, b) in entries {
        out.extend_from_slice(&r.to_be_bytes());
        out.extend_from_slice(&g.to_be_bytes());
        out.extend_from_slice(&b.to_be_bytes());
    }
}

/// Write standard `ServerCutText` message.
pub fn write_server_cut_text(text: &str, out: &mut Vec<u8>) {
    let encoded = encode_cut_text_latin1(text);
    let len = encoded.len().min(MAX_CLIPBOARD);
    out.push(s2c::SERVER_CUT_TEXT);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.extend_from_slice(&encoded[..len]);
}

/// Write an Extended Clipboard message framed as negative-length `ServerCutText`.
fn write_ext_clipboard_frame(flags: u32, body: &[u8], out: &mut Vec<u8>) {
    let payload_len = 4 + body.len();
    let neg_len = -(payload_len as i32);
    out.push(s2c::SERVER_CUT_TEXT);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&neg_len.to_be_bytes());
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(body);
}

/// Write Extended Clipboard server capabilities (`CAPS | REQUEST | PEEK | NOTIFY | PROVIDE | TEXT`).
pub fn write_ext_clipboard_caps(out: &mut Vec<u8>) {
    let flags = EXT_CLIP_TEXT
        | EXT_CLIP_CAPS
        | EXT_CLIP_REQUEST
        | EXT_CLIP_PEEK
        | EXT_CLIP_NOTIFY
        | EXT_CLIP_PROVIDE;
    let max_size = (MAX_CLIPBOARD as u32).to_be_bytes();
    write_ext_clipboard_frame(flags, &max_size, out);
}

/// Write Extended Clipboard `NOTIFY` indicating UTF-8 text is available.
pub fn write_ext_clipboard_notify(has_text: bool, out: &mut Vec<u8>) {
    let flags = EXT_CLIP_NOTIFY | if has_text { EXT_CLIP_TEXT } else { 0 };
    write_ext_clipboard_frame(flags, &[], out);
}

/// Write Extended Clipboard `REQUEST` asking the client to send UTF-8 text.
pub fn write_ext_clipboard_request(out: &mut Vec<u8>) {
    let flags = EXT_CLIP_REQUEST | EXT_CLIP_TEXT;
    write_ext_clipboard_frame(flags, &[], out);
}

/// Write Extended Clipboard `PROVIDE` carrying zlib-compressed UTF-8 text.
pub fn write_ext_clipboard_provide_text(text: &str, out: &mut Vec<u8>) {
    let bytes = truncate_utf8(text, MAX_CLIPBOARD).as_bytes();
    let cap = bytes.len();
    let mut raw = Vec::with_capacity(4 + cap + 1);
    raw.extend_from_slice(&((cap + 1) as u32).to_be_bytes());
    raw.extend_from_slice(bytes);
    raw.push(0); // NUL terminator per Extended Clipboard spec
    let compressed = ZlibEncoder::compress_oneshot(&raw);
    write_ext_clipboard_frame(EXT_CLIP_PROVIDE | EXT_CLIP_TEXT, &compressed, out);
}

/// Write an RFB security failure reason string (`u32 len` + UTF-8 message).
pub fn write_reason_string(reason: &str, out: &mut Vec<u8>) {
    let bytes = reason.as_bytes();
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfb_versions_33_37_38_and_rejects_bad() {
        assert_eq!(parse_client_version(b"RFB 003.003\n"), Ok(RfbVersion::V3_3));
        assert_eq!(parse_client_version(b"RFB 003.005\n"), Ok(RfbVersion::V3_3));
        assert_eq!(parse_client_version(b"RFB 003.007\n"), Ok(RfbVersion::V3_7));
        assert_eq!(parse_client_version(b"RFB 003.008\n"), Ok(RfbVersion::V3_8));
        assert_eq!(parse_client_version(b"RFB 003.889\n"), Ok(RfbVersion::V3_8));
        assert_eq!(
            parse_client_version(b"RFB 003.002\n"),
            Err(RfbError::BadVersion)
        );
        assert_eq!(
            parse_client_version(b"HTTP/1.1 200"),
            Err(RfbError::BadVersion)
        );
    }

    #[test]
    fn extended_clipboard_utf8_roundtrips() {
        let mut wire = Vec::new();
        write_ext_clipboard_provide_text("Ferrite OS: café € αβγ", &mut wire);
        // Flip ServerCutText(3) header byte to ClientCutText(6) to parse through client parser.
        wire[0] = c2s::CLIENT_CUT_TEXT;
        let (msg, consumed) = parse_client_message(&wire).unwrap().unwrap();
        assert_eq!(consumed, wire.len());
        assert_eq!(
            msg,
            ClientMessage::ExtendedClipboard(ExtendedClipboard::ProvideText(
                "Ferrite OS: café € αβγ".to_owned()
            ))
        );
    }

    #[test]
    fn rejects_excessive_encodings_and_cut_text() {
        let mut msg = vec![c2s::SET_ENCODINGS, 0];
        msg.extend_from_slice(&((MAX_CLIENT_ENCODINGS + 1) as u16).to_be_bytes());
        assert!(matches!(
            parse_client_message(&msg),
            Err(RfbError::LimitExceeded(_))
        ));

        let mut huge_cut = vec![c2s::CLIENT_CUT_TEXT, 0, 0, 0];
        huge_cut.extend_from_slice(&((MAX_CLIPBOARD + 10) as i32).to_be_bytes());
        assert!(matches!(
            parse_client_message(&huge_cut),
            Err(RfbError::LimitExceeded(_))
        ));
    }

    #[test]
    fn extended_clipboard_ignores_non_text_provide_frames() {
        // EXT_CLIP_PROVIDE with a non-text format bit (e.g. HTML = 1 << 2) and arbitrary body.
        let non_text_flags = EXT_CLIP_PROVIDE | (1 << 2);
        let mut payload = Vec::new();
        payload.extend_from_slice(&non_text_flags.to_be_bytes());
        payload.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(
            parse_extended_clipboard(&payload),
            Ok(ExtendedClipboard::ProvideOther { formats: 1 << 2 })
        );

        // EXT_CLIP_PROVIDE with zero format bits also parses as ProvideOther, never ProvideText("").
        let empty_flags = EXT_CLIP_PROVIDE.to_be_bytes();
        assert_eq!(
            parse_extended_clipboard(&empty_flags),
            Ok(ExtendedClipboard::ProvideOther { formats: 0 })
        );
    }

    #[test]
    fn utf8_truncation_aligns_to_char_boundaries_in_init_and_clipboard() {
        // 255 ASCII bytes + 3-byte '€' straddling the 256-byte ServerInit desktop name cap.
        let mut long_name = "a".repeat(255);
        long_name.push('€');
        long_name.push_str("tail");
        let mut init = Vec::new();
        write_server_init(
            640,
            480,
            PixelFormat::DEFAULT_BGRA32_LE,
            &long_name,
            &mut init,
        );
        let name_len = u32::from_be_bytes([init[20], init[21], init[22], init[23]]) as usize;
        assert_eq!(name_len, 255);
        let decoded_name = core::str::from_utf8(&init[24..24 + name_len]).unwrap();
        assert_eq!(decoded_name, "a".repeat(255));

        // 4-byte emoji '😀' straddling the MAX_CLIPBOARD cap in write_ext_clipboard_provide_text.
        let mut long_clip = "x".repeat(MAX_CLIPBOARD - 2);
        long_clip.push('😀');
        long_clip.push_str("extra");
        let mut wire = Vec::new();
        write_ext_clipboard_provide_text(&long_clip, &mut wire);
        wire[0] = c2s::CLIENT_CUT_TEXT;
        let (msg, consumed) = parse_client_message(&wire).unwrap().unwrap();
        assert_eq!(consumed, wire.len());
        match msg {
            ClientMessage::ExtendedClipboard(ExtendedClipboard::ProvideText(text)) => {
                assert_eq!(text.len(), MAX_CLIPBOARD - 2);
                assert_eq!(text, "x".repeat(MAX_CLIPBOARD - 2));
            }
            other => panic!("expected ProvideText, got {other:?}"),
        }
    }
}

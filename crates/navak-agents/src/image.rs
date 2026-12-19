//! Facts about embedded pictures without decoding them: size from the base64
//! length, width and height from the format header.
//!
//! Events carry pictures by reference only (see [`navak_core::event::ImageRef`]),
//! so all the parser needs is what a client lays out before it asks for the
//! bytes. A full decoder would be a dependency for four header layouts.

/// Width and height of a PNG, GIF, WebP or JPEG picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dimensions {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// Bytes decoded from the start of a picture to look for its size. JPEG puts
/// the frame header after the metadata segments, which stay well below this in
/// screenshots and photos; a picture whose header lies further reports no size.
const HEADER_SCAN_BYTES: usize = 256 * 1024;

/// Size of the data a base64 text decodes to, padding and line breaks aside.
///
/// # Examples
/// ```
/// assert_eq!(navak_agents::image::decoded_len("aGVsbG8="), 5);
/// ```
pub fn decoded_len(base64: &str) -> u64 {
    let symbols = base64
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .count() as u64;
    symbols * 3 / 4
}

/// Width and height read from the header of a base64-encoded picture.
pub fn dimensions(base64: &str) -> Option<Dimensions> {
    let head = decode_prefix(base64, HEADER_SCAN_BYTES);
    png(&head)
        .or_else(|| gif(&head))
        .or_else(|| webp(&head))
        .or_else(|| jpeg(&head))
}

/// Width and height read from the header of a picture's bytes.
pub fn dimensions_of(bytes: &[u8]) -> Option<Dimensions> {
    let head = &bytes[..bytes.len().min(HEADER_SCAN_BYTES)];
    png(head)
        .or_else(|| gif(head))
        .or_else(|| webp(head))
        .or_else(|| jpeg(head))
}

/// The MIME type of a picture the model accepts (PNG, JPEG, GIF, WebP),
/// told by its signature rather than by a file name, which may lie.
///
/// # Examples
/// ```
/// assert_eq!(navak_agents::image::sniff(b"GIF89a\x01\x00"), Some("image/gif"));
/// assert_eq!(navak_agents::image::sniff(b"%PDF-1.7"), None);
/// ```
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.get(0..4) == Some(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

/// The media type a picture declares, as one of the few types a picture of
/// the feed can have; anything else, however long, becomes
/// `application/octet-stream`. A transcript is written by another program:
/// what it declares is kept and sent on only in this bounded form.
///
/// # Examples
/// ```
/// assert_eq!(navak_agents::image::known_media_type(" Image/PNG "), "image/png");
/// assert_eq!(navak_agents::image::known_media_type("image/png;x"), "application/octet-stream");
/// ```
pub fn known_media_type(declared: &str) -> &'static str {
    const KNOWN: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
    let declared = declared.trim();
    KNOWN
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(declared))
        .unwrap_or("application/octet-stream")
}

fn sextet(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
}

/// Decodes up to `limit` bytes from the start of a base64 text, stopping at
/// padding or at the first character that is not base64.
fn decode_prefix(base64: &str, limit: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(limit.min(base64.len()));
    let mut acc = 0u32;
    let mut bits = 0u32;
    for byte in base64.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let Some(value) = sextet(byte) else {
            break;
        };
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn be16(bytes: &[u8], at: usize) -> Option<u32> {
    let pair = bytes.get(at..at + 2)?;
    Some(u32::from(pair[0]) << 8 | u32::from(pair[1]))
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let quad = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]]))
}

fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    let pair = bytes.get(at..at + 2)?;
    Some(u32::from(pair[0]) | u32::from(pair[1]) << 8)
}

fn le24(bytes: &[u8], at: usize) -> Option<u32> {
    let triple = bytes.get(at..at + 3)?;
    Some(u32::from(triple[0]) | u32::from(triple[1]) << 8 | u32::from(triple[2]) << 16)
}

fn png(b: &[u8]) -> Option<Dimensions> {
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") || b.get(12..16)? != b"IHDR" {
        return None;
    }
    Some(Dimensions {
        width: be32(b, 16)?,
        height: be32(b, 20)?,
    })
}

fn gif(b: &[u8]) -> Option<Dimensions> {
    if !(b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a")) {
        return None;
    }
    Some(Dimensions {
        width: le16(b, 6)?,
        height: le16(b, 8)?,
    })
}

fn webp(b: &[u8]) -> Option<Dimensions> {
    if b.get(0..4)? != b"RIFF" || b.get(8..12)? != b"WEBP" {
        return None;
    }
    match b.get(12..16)? {
        b"VP8X" => Some(Dimensions {
            width: le24(b, 24)? + 1,
            height: le24(b, 27)? + 1,
        }),
        b"VP8 " => Some(Dimensions {
            width: le16(b, 26)? & 0x3fff,
            height: le16(b, 28)? & 0x3fff,
        }),
        b"VP8L" => {
            let bits = u32::from_le_bytes(b.get(21..25)?.try_into().ok()?);
            Some(Dimensions {
                width: (bits & 0x3fff) + 1,
                height: ((bits >> 14) & 0x3fff) + 1,
            })
        }
        _ => None,
    }
}

fn jpeg(b: &[u8]) -> Option<Dimensions> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2;
    while at + 4 <= b.len() {
        if b[at] != 0xff {
            return None;
        }
        let marker = b[at + 1];
        // Fill bytes and markers without a length.
        if marker == 0xff {
            at += 1;
            continue;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd7) {
            at += 2;
            continue;
        }
        let length = be16(b, at + 2)? as usize;
        // SOF0..SOF15 carry the frame size; C4, C8 and CC are other tables.
        if matches!(marker, 0xc0..=0xcf) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            return Some(Dimensions {
                height: be16(b, at + 5)?,
                width: be16(b, at + 7)?,
            });
        }
        at += 2 + length;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3×2 PNG: signature and IHDR are all the reader looks at.
    const PNG_3X2: &str = "iVBORw0KGgoAAAANSUhEUgAAAAMAAAACCAYAAACddGYaAAAAEUlEQVR4nGP4z8DwH4YZkDkAm34L9XKwuTwAAAAASUVORK5CYII=";

    fn encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk.len();
            let v = u32::from(chunk[0]) << 16
                | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
                | u32::from(*chunk.get(2).unwrap_or(&0));
            for i in 0..4 {
                if i <= n {
                    out.push(ALPHABET[((v >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    #[test]
    fn png_size_should_come_from_ihdr() {
        assert_eq!(
            dimensions(PNG_3X2),
            Some(Dimensions {
                width: 3,
                height: 2
            })
        );
    }

    #[test]
    fn gif_size_should_come_from_the_screen_descriptor() {
        let gif = encode(b"GIF89a\x40\x01\xf0\x00\x00\x00\x00");
        assert_eq!(
            dimensions(&gif),
            Some(Dimensions {
                width: 320,
                height: 240
            })
        );
    }

    #[test]
    fn jpeg_size_should_come_from_the_frame_header_after_other_segments() {
        let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00];
        jpeg.extend_from_slice(&[0xff, 0xc4, 0x00, 0x03, 0x00]);
        jpeg.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08, 0x04, 0x38, 0x07, 0x80]);
        assert_eq!(
            dimensions(&encode(&jpeg)),
            Some(Dimensions {
                width: 1920,
                height: 1080
            })
        );
    }

    #[test]
    fn webp_vp8x_size_should_be_stored_minus_one() {
        let mut webp = b"RIFF\0\0\0\0WEBPVP8X".to_vec();
        webp.extend_from_slice(&[0; 8]);
        webp.extend_from_slice(&[99, 0, 0, 49, 0, 0]);
        assert_eq!(
            dimensions(&encode(&webp)),
            Some(Dimensions {
                width: 100,
                height: 50
            })
        );
    }

    #[test]
    fn unknown_or_broken_data_should_have_no_size() {
        assert_eq!(dimensions(&encode(b"not a picture at all")), None);
        assert_eq!(dimensions("!!!"), None);
    }

    #[test]
    fn raw_bytes_should_give_the_same_size_and_type_as_base64() {
        let bytes = crate::base64::decode(PNG_3X2).unwrap();

        assert_eq!(dimensions_of(&bytes), dimensions(PNG_3X2));
        assert_eq!(sniff(&bytes), Some("image/png"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(sniff(b"plain text"), None);
    }

    #[test]
    fn decoded_len_should_ignore_padding_and_whitespace() {
        assert_eq!(decoded_len("aGVs\nbG8="), 5);
        assert_eq!(decoded_len(&encode(&[0; 300])), 300);
    }
}

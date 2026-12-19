//! Standard base64 (RFC 4648, with padding), both ways.
//!
//! Pictures go to the CLI as base64 inside a JSON line, and clients upload
//! attachments in base64 pieces that fit a protocol frame. Thirty lines of
//! code are cheaper than a dependency for that.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes `bytes` as standard base64 with padding.
///
/// # Examples
/// ```
/// assert_eq!(navak_agents::base64::encode(b"hello"), "aGVsbG8=");
/// ```
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        let symbols = chunk.len() + 1;
        for i in 0..4 {
            if i < symbols {
                let index = ((n >> (18 - 6 * i)) & 0x3f) as usize;
                out.push(char::from(ALPHABET[index]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Why a text is not base64.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not valid base64 at byte {position}")]
pub struct DecodeError {
    /// Byte offset of the first offending character.
    pub position: usize,
}

fn value(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some(u32::from(byte - b'A')),
        b'a'..=b'z' => Some(u32::from(byte - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(byte - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decodes standard base64. Whitespace is skipped and padding is optional,
/// but when present it must complete the last group of four (one or two
/// `=`, nothing after them), and the bits a short last group leaves over
/// must be zero, so every accepted text has exactly one meaning.
///
/// # Errors
/// [`DecodeError`] at the first character outside the alphabet, misplaced
/// padding, a text cut in the middle of a byte, or stray trailing bits.
///
/// # Examples
/// ```
/// assert_eq!(navak_agents::base64::decode("aGVsbG8=").unwrap(), b"hello");
/// assert_eq!(navak_agents::base64::decode("aGVsbG8").unwrap(), b"hello");
/// assert!(navak_agents::base64::decode("aGV*").is_err());
/// assert!(navak_agents::base64::decode("====").is_err());
/// ```
pub fn decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut symbols = 0usize;
    let mut padding = 0usize;
    for (position, byte) in text.bytes().enumerate() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            padding += 1;
            // Padding only completes a group that has two or three symbols.
            let used = symbols % 4;
            if !matches!(used, 2 | 3) || used + padding > 4 {
                return Err(DecodeError { position });
            }
            continue;
        }
        let Some(v) = value(byte).filter(|_| padding == 0) else {
            return Err(DecodeError { position });
        };
        symbols += 1;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    let end = DecodeError {
        position: text.len(),
    };
    // One symbol of a group is six bits: not a whole byte, the text was cut.
    if symbols % 4 == 1 {
        return Err(end);
    }
    if padding > 0 && symbols % 4 + padding != 4 {
        return Err(end);
    }
    // A short last group leaves two or four bits over; they must be zero.
    if bits > 0 && acc & ((1 << bits) - 1) != 0 {
        return Err(end);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_4648_vectors_should_round_trip() {
        let vectors = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, encoded) in vectors {
            assert_eq!(encode(plain.as_bytes()), encoded);
            assert_eq!(decode(encoded).unwrap(), plain.as_bytes());
        }
    }

    #[test]
    fn every_byte_value_should_round_trip() {
        let bytes: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();

        assert_eq!(decode(&encode(&bytes)).unwrap(), bytes);
    }

    #[test]
    fn missing_padding_and_line_breaks_should_be_accepted() {
        assert_eq!(decode("Zm9v\r\nYg").unwrap(), b"foob");
    }

    #[test]
    fn foreign_characters_and_a_cut_text_should_be_refused() {
        assert_eq!(decode("Zm9v*"), Err(DecodeError { position: 4 }));
        assert!(decode("Zm9vY").is_err());
        assert!(decode("Zg==Zg").is_err());
    }

    #[test]
    fn padding_in_the_wrong_place_or_amount_should_be_refused() {
        for bad in ["====", "=", "Zg===", "Zm8==", "Zh==", "Zm9=", "Zg=a"] {
            assert!(decode(bad).is_err(), "{bad:?} was accepted");
        }
        assert_eq!(decode("Zg==").unwrap(), decode("Zg").unwrap());
        assert_eq!(decode("Zm8=").unwrap(), b"fo");
    }
}

//! The forms a known secret takes once it is written into other text: JSON strings,
//! URLs, base64 and hex.
//!
//! Every form is a plain string to look for. Base64 is the one form that depends on the
//! bytes around the value, so for it the stable middle part is looked for (the
//! characters made of the value's bits alone) and the match is then widened by the
//! characters that hold the value's first and last bits ([`Form::widen`]).

use zeroize::Zeroizing;

use crate::known::MIN_KNOWN_LEN;

/// One string to look for, with how a match of it is widened.
pub(crate) struct Form {
    /// The string itself. Wiped when dropped.
    pub(crate) text: Zeroizing<String>,
    pub(crate) kind: Kind,
}

/// How a match of a form is widened before masking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    /// Masked as found.
    Exact,
    /// Middle part of a base64 encoding.
    Base64 {
        /// The character before the match holds the value's first bits.
        left: bool,
        /// The character after the match holds the value's last bits; `=` padding may
        /// follow it.
        right: bool,
        /// URL-safe alphabet (`-_`) rather than the standard one (`+/`).
        url_safe: bool,
    },
}

/// Most bytes a match is widened by on its left.
pub(crate) const WIDEN_LEFT: usize = 1;
/// Most bytes a match is widened by on its right: one character and two `=`.
pub(crate) const WIDEN_RIGHT: usize = 3;

impl Kind {
    /// `start..end` widened over the neighbouring characters of `text` that hold bits of
    /// the value.
    pub(crate) fn widen(self, text: &[u8], start: usize, end: usize) -> (usize, usize) {
        let Kind::Base64 {
            left,
            right,
            url_safe,
        } = self
        else {
            return (start, end);
        };
        let in_alphabet = |b: u8| is_base64(b, url_safe);
        let mut start = start;
        let mut end = end;
        if left && start > 0 && text.get(start - 1).is_some_and(|&b| in_alphabet(b)) {
            start -= 1;
        }
        if right && text.get(end).is_some_and(|&b| in_alphabet(b)) {
            end += 1;
            let mut pads = 0;
            while pads < 2 && text.get(end) == Some(&b'=') {
                end += 1;
                pads += 1;
            }
        }
        (start, end)
    }
}

fn is_base64(b: u8, url_safe: bool) -> bool {
    b.is_ascii_alphanumeric()
        || if url_safe {
            b == b'-' || b == b'_'
        } else {
            b == b'+' || b == b'/'
        }
}

/// Every form of `value`: the value itself, then its encodings. Forms shorter than
/// [`MIN_KNOWN_LEN`] are left out; repeats are not removed here.
pub(crate) fn forms(value: &str) -> Vec<Form> {
    let mut out = vec![exact(value.to_owned())];
    json_forms(value, &mut out);
    url_forms(value, &mut out);
    base64_forms(value.as_bytes(), &mut out);
    hex_forms(value.as_bytes(), &mut out);
    out.retain(|f| f.text.len() >= MIN_KNOWN_LEN);
    out
}

fn exact(text: String) -> Form {
    Form {
        text: Zeroizing::new(text),
        kind: Kind::Exact,
    }
}

/// Hex case of `\u` escapes in JSON.
#[derive(Clone, Copy)]
enum Case {
    Lower,
    Upper,
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn hex_digit(nibble: u8, case: Case) -> char {
    let table = match case {
        Case::Lower => HEX_LOWER,
        Case::Upper => HEX_UPPER,
    };
    char::from(
        table
            .get(usize::from(nibble & 0xf))
            .copied()
            .unwrap_or(b'0'),
    )
}

/// `value` as the inside of a JSON string. `slash` escapes `/` as some writers do;
/// `ascii` writes everything past ASCII as `\uXXXX` in the given case.
fn json_escape(value: &str, slash: bool, ascii: Option<Case>) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    let unicode = |out: &mut String, unit: u16, case: Case| {
        out.push_str("\\u");
        for shift in [12u16, 8, 4, 0] {
            out.push(hex_digit(((unit >> shift) & 0xf) as u8, case));
        }
    };
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '/' if slash => out.push_str("\\/"),
            c if u32::from(c) < 0x20 => {
                unicode(&mut out, u32::from(c) as u16, ascii.unwrap_or(Case::Lower));
            }
            c if !c.is_ascii() && ascii.is_some() => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    unicode(&mut out, *unit, ascii.unwrap_or(Case::Lower));
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn json_forms(value: &str, out: &mut Vec<Form>) {
    let plain = json_escape(value, false, None);
    let variants = [
        json_escape(value, true, None),
        json_escape(value, false, Some(Case::Lower)),
        json_escape(value, false, Some(Case::Upper)),
        // A JSON document inside a JSON string: tool input that carries JSON text.
        json_escape(&plain, false, None),
    ];
    for text in std::iter::once(plain).chain(variants) {
        if text != value {
            out.push(exact(text));
        }
    }
}

/// `value` percent-encoded: every byte outside the unreserved set and `keep` becomes
/// `%XX`; `plus` writes a space as `+` (HTML forms).
fn url_encode(value: &str, keep: &[u8], case: Case, plus: bool) -> String {
    let mut out = String::with_capacity(value.len() * 3);
    for &b in value.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || keep.contains(&b) {
            out.push(char::from(b));
        } else if plus && b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(hex_digit(b >> 4, case));
            out.push(hex_digit(b & 0xf, case));
        }
    }
    out
}

fn url_forms(value: &str, out: &mut Vec<Form>) {
    for case in [Case::Upper, Case::Lower] {
        // RFC 3986, JavaScript's `encodeURIComponent`, HTML form bodies.
        for (keep, plus) in [(&b""[..], false), (&b"!'()*"[..], false), (&b"*"[..], true)] {
            let text = url_encode(value, keep, case, plus);
            if text != value {
                out.push(exact(text));
            }
        }
    }
}

const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 characters of `bytes` without padding.
fn base64(bytes: &[u8], alphabet: &[u8; 64]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len().div_ceil(3) * 4));
    let char_at = |six: u32| alphabet.get((six & 63) as usize).copied().unwrap_or(b'A');
    for group in bytes.chunks(3) {
        let b = |i: usize| u32::from(group.get(i).copied().unwrap_or(0));
        let n = (b(0) << 16) | (b(1) << 8) | b(2);
        let chars = group.len() + 1;
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i < chars {
                out.push(char_at(n >> shift));
            }
        }
    }
    out
}

/// For each of the three positions the value can take in a byte stream, the base64
/// characters made of its bits alone, in both alphabets.
fn base64_forms(value: &[u8], out: &mut Vec<Form>) {
    let n = value.len();
    for offset in 0..3usize {
        let mut padded = Zeroizing::new(vec![0u8; offset]);
        padded.extend_from_slice(value);
        // Character `i` covers bits `6i..6i+6` of the stream; the value covers bits
        // `8*offset..8*(offset+n)`.
        let first = (8 * offset).div_ceil(6);
        let last = 8 * (offset + n) / 6;
        if last <= first {
            continue;
        }
        let left = !(8 * offset).is_multiple_of(6);
        let right = !(8 * (offset + n)).is_multiple_of(6);
        for (alphabet, url_safe) in [(STD, false), (URL, true)] {
            let encoded = base64(&padded, alphabet);
            let Some(core) = encoded.get(first..last) else {
                continue;
            };
            // Base64 characters are ASCII.
            let text = Zeroizing::new(String::from_utf8_lossy(core).into_owned());
            out.push(Form {
                text,
                kind: Kind::Base64 {
                    left,
                    right,
                    url_safe,
                },
            });
        }
    }
}

fn hex_forms(value: &[u8], out: &mut Vec<Form>) {
    for case in [Case::Lower, Case::Upper] {
        let mut text = String::with_capacity(value.len() * 2);
        for &b in value {
            text.push(hex_digit(b >> 4, case));
            text.push(hex_digit(b & 0xf, case));
        }
        out.push(exact(text));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    fn texts(value: &str) -> Vec<String> {
        forms(value).iter().map(|f| f.text.to_string()).collect()
    }

    #[test]
    fn base64_matches_a_reference_encoding() {
        assert_eq!(&*base64(b"Man", STD), b"TWFu");
        assert_eq!(&*base64(b"Ma", STD), b"TWE");
        assert_eq!(&*base64(b"M", STD), b"TQ");
        assert_eq!(&*base64(&[0xfb, 0xff], STD), b"+/8");
        assert_eq!(&*base64(&[0xfb, 0xff], URL), b"-_8");
    }

    #[test]
    fn json_escapes_quotes_controls_slash_and_non_ascii() {
        assert_eq!(json_escape("a\"b\\c\n", false, None), "a\\\"b\\\\c\\n");
        assert_eq!(json_escape("a/b", true, None), "a\\/b");
        assert_eq!(json_escape("\u{1}", false, None), "\\u0001");
        assert_eq!(json_escape("é", false, Some(Case::Upper)), "\\u00E9");
        assert_eq!(
            json_escape("😀", false, Some(Case::Lower)),
            "\\ud83d\\ude00"
        );
    }

    #[test]
    fn url_encoding_variants() {
        assert_eq!(
            url_encode("a+b/c=", b"", Case::Upper, false),
            "a%2Bb%2Fc%3D"
        );
        assert_eq!(
            url_encode("a+b/c=", b"", Case::Lower, false),
            "a%2bb%2fc%3d"
        );
        assert_eq!(url_encode("a b*", b"*", Case::Upper, true), "a+b*");
    }

    #[test]
    fn plain_alphanumeric_value_has_no_json_or_url_forms() {
        let all = texts("plainvalue42");
        assert!(all.iter().filter(|t| t.as_str() == "plainvalue42").count() == 1);
        assert!(all.iter().all(|t| !t.contains('%') && !t.contains('\\')));
    }

    #[test]
    fn widening_takes_partial_characters_and_padding() {
        let kind = Kind::Base64 {
            left: true,
            right: true,
            url_safe: false,
        };
        assert_eq!(kind.widen(b"xABCDy==z", 2, 5), (1, 8));
        assert_eq!(kind.widen(b" ABCD ", 1, 5), (1, 5));
        assert_eq!(Kind::Exact.widen(b"xABCDy", 1, 5), (1, 5));
    }
}

//! Made-up secrets for the tests. Every value is generated at run time from a seed, so
//! no file of the repository holds a string that looks like a real key.

#![allow(dead_code, reason = "each test file uses part of the helpers")]
#![allow(clippy::unwrap_used, reason = "test helpers")]

use navak_redact::{KnownSecrets, Lang, Redactor, Rules};

pub(crate) const ALNUM: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
pub(crate) const URLSAFE: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
pub(crate) const BASE64: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub(crate) const BASE32: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
pub(crate) const HEX: &str = "0123456789abcdef";
pub(crate) const DIGITS: &str = "0123456789";

/// A pseudo-random string of `len` characters of `alphabet`, the same for the same seed.
pub(crate) fn rnd(seed: u64, len: usize, alphabet: &str) -> String {
    let chars: Vec<char> = alphabet.chars().collect();
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let n = u64::try_from(chars.len()).unwrap();
            chars[usize::try_from(state % n).unwrap()]
        })
        .collect()
}

/// Glues parts together: keeps prefixes like `gh` + `p_` apart in the source.
pub(crate) fn cat(parts: &[&str]) -> String {
    parts.concat()
}

pub(crate) fn redactor() -> Redactor {
    Redactor::new(Rules::builtin().unwrap(), KnownSecrets::new(), Lang::En)
}

pub(crate) fn redactor_with(known: &[&str]) -> Redactor {
    Redactor::new(
        Rules::builtin().unwrap(),
        KnownSecrets::from_values(known.iter().copied()),
        Lang::En,
    )
}

/// A made-up RSA-like private key block of `lines` base64 lines.
pub(crate) fn pem(kind: &str, seed: u64, lines: usize, newline: &str) -> (String, String) {
    let body: Vec<String> = (0..lines)
        .map(|i| rnd(seed + i as u64, 64, BASE64))
        .collect();
    let body = body.join(newline);
    let block = format!(
        "-----BEGIN {kind}PRIVATE {k}-----{newline}{body}{newline}-----END {kind}PRIVATE {k}-----",
        k = "KEY"
    );
    (block, body)
}

/// `text` cut into pieces of about `size` bytes, each ending on a char boundary.
pub(crate) fn pieces(text: &str, size: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let mut end = (at + size).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        out.push(&text[at..end]);
        at = end;
    }
    out
}

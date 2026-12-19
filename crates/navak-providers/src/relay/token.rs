//! Relay tokens: issuing one per lease and reading the one a request presents.
//!
//! A token is `skr1_` and 64 lowercase hex digits (32 bytes from the system generator). The
//! prefix lets secret scanners recognize it. The relay keeps only the token's SHA-256, so the
//! lease table never holds a usable token and a lookup compares hashes, not the token text.

use crate::Secret;
use http::HeaderMap;
use http::header::AUTHORIZATION;
use ring::digest::{SHA256, digest};
use ring::rand::SecureRandom;

/// Start of every relay token.
pub(crate) const PREFIX: &str = "skr1_";

/// Random bytes in a token.
const RANDOM_BYTES: usize = 32;

/// SHA-256 of a token: the lease table's key.
pub(crate) type TokenHash = [u8; 32];

/// The system generator failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RandomFailed;

/// A new token and its hash.
pub(crate) fn issue(rng: &dyn SecureRandom) -> Result<(Secret, TokenHash), RandomFailed> {
    let mut random = [0u8; RANDOM_BYTES];
    rng.fill(&mut random).map_err(|_| RandomFailed)?;
    let mut text = Vec::with_capacity(PREFIX.len() + RANDOM_BYTES * 2);
    text.extend_from_slice(PREFIX.as_bytes());
    for byte in random {
        text.push(hex_digit(byte >> 4));
        text.push(hex_digit(byte & 0x0f));
    }
    // The raw bytes are not needed any more; the token text lives on in a `Secret`, which
    // wipes its buffer on drop.
    random.fill(0);
    let token = Secret::new(text);
    let hash = hash(token.expose());
    Ok((token, hash))
}

/// SHA-256 of `token`.
pub(crate) fn hash(token: &[u8]) -> TokenHash {
    let mut out = [0u8; 32];
    out.copy_from_slice(digest(&SHA256, token).as_ref());
    out
}

fn hex_digit(nibble: u8) -> u8 {
    match nibble {
        0..=9 => b'0' + nibble,
        _ => b'a' + nibble - 10,
    }
}

/// The token a request presents in `Authorization: Bearer …` or `x-api-key`.
///
/// `None` when there is no token, when either header is repeated, when `Authorization` uses
/// another scheme, or when both headers are present with different values: a request that is
/// ambiguous about who it is gets no lease.
pub(crate) fn presented(headers: &HeaderMap) -> Option<&[u8]> {
    let bearer = single(headers, AUTHORIZATION.as_str())?;
    let api_key = single(headers, "x-api-key")?;
    let bearer = match bearer {
        Some(value) => Some(strip_bearer(value)?),
        None => None,
    };
    match (bearer, api_key) {
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(_), Some(_)) | (None, None) => None,
        (Some(token), None) | (None, Some(token)) => Some(token),
    }
    .filter(|token| !token.is_empty())
}

/// `Some(None)` when the header is absent, `Some(Some(value))` when it is there once, `None`
/// when it is repeated.
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<Option<&'a [u8]>> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return None;
    }
    Some(first.map(|value| value.as_bytes()))
}

/// The credentials of a `Bearer` authorization; the scheme name is case-insensitive.
fn strip_bearer(value: &[u8]) -> Option<&[u8]> {
    let scheme = value.get(..7)?;
    if scheme.eq_ignore_ascii_case(b"bearer ") {
        value.get(7..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;
    use ring::rand::SystemRandom;

    use super::*;

    #[test]
    fn issue_should_give_prefixed_hex_tokens_and_their_hash() {
        let rng = SystemRandom::new();
        let (first, first_hash) = issue(&rng).unwrap();
        let (second, _) = issue(&rng).unwrap();
        let text = first.expose_str().unwrap();
        assert!(text.starts_with(PREFIX), "{}", text.len());
        let digits = &text[PREFIX.len()..];
        assert_eq!(digits.len(), 64);
        assert!(
            digits
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(first.expose(), second.expose());
        assert_eq!(first_hash, hash(first.expose()));
        assert_ne!(&first_hash[..], &first.expose()[..32]);
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn presented_should_read_either_header_and_refuse_ambiguity() {
        type Case<'a> = (&'a [(&'a str, &'a str)], Option<&'a str>);
        let cases: &[Case<'_>] = &[
            (&[("authorization", "Bearer skr1_a")], Some("skr1_a")),
            (&[("authorization", "bearer skr1_a")], Some("skr1_a")),
            (&[("x-api-key", "skr1_b")], Some("skr1_b")),
            (
                &[("authorization", "Bearer skr1_a"), ("x-api-key", "skr1_a")],
                Some("skr1_a"),
            ),
            (
                &[("authorization", "Bearer skr1_a"), ("x-api-key", "skr1_b")],
                None,
            ),
            (
                &[
                    ("authorization", "Bearer skr1_a"),
                    ("authorization", "Bearer skr1_a"),
                ],
                None,
            ),
            (&[("x-api-key", "skr1_a"), ("x-api-key", "skr1_b")], None),
            (&[("authorization", "Basic skr1_a")], None),
            (&[("authorization", "Bearer")], None),
            (&[("authorization", "Bearer ")], None),
            (&[("x-api-key", "")], None),
            (&[], None),
        ];
        for (pairs, expected) in cases {
            let map = headers(pairs);
            assert_eq!(presented(&map), expected.map(str::as_bytes), "{pairs:?}");
        }
    }
}

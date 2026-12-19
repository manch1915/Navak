//! Finding known values in a process that must not hold them: by keyed fingerprints.
//!
//! The engine holds the values; the window shows text and should mask them too, but the
//! values must not travel over the pipe or sit in the window's memory. The engine sends
//! [`Fingerprints`] instead: for every form of every value its byte length, an 8-bit
//! probe and a 128-bit tag. Both are functions of the WHOLE form, keyed with a salt that
//! lives for one run of the engine: nothing sent depends on a part of a value alone.
//!
//! - **Tag:** SipHash-1-3-128 of the form, keyed by the second half of the salt.
//! - **Probe:** the form's polynomial hash `Σ bᵢ·B^(L-1-i) mod 2^64` (`B` odd, from the
//!   salt), XORed with a key from the salt, passed through the `fmix64` bijection, top
//!   8 bits. The polynomial lets the window roll it over the text in O(1) a byte; the
//!   bijection takes away its additive structure, so 8 probe bits cannot be combined
//!   across a split of the value (no meet-in-the-middle on prefix and suffix).
//!
//! The window rolls one polynomial per distinct form length over the text, checks the
//! probe against a 256-bit set for that length, and only on a hit computes the tag of
//! the candidate and compares it.
//!
//! # What a receiver learns
//!
//! The receiver is any pipe client in the owner role (the window; a process of the same
//! user that passes for one gets the same). Per value it learns the byte length of each
//! form, and per form an 8-bit probe and a 128-bit tag of the whole form. With the salt
//! that comes along, the tags check a guess of the whole value offline at the cost of one
//! hash per guess; the probes only make a wrong guess cheaper to reject. No part of a
//! value can be checked on its own, except that a base64 form leaves out up to 4 bits of
//! the value at each end: its tag checks the value minus at most 8 bits. So a guess costs
//! a whole value, less at most 8 bits:
//!
//! - a random key of 20 characters from `[A-Za-z0-9]` (62^20 ≈ 2^119): at least 2^111
//!   guesses;
//! - a random key of 32 hex digits (2^128): at least 2^120 guesses;
//! - a short password or a dictionary word: found quickly. Lengths are visible.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use siphasher::sip128::SipHasher13 as SipHasher13x128;
use zeroize::Zeroize;

use crate::forms::Kind;
use crate::known::{KnownSecrets, merge};

/// Fingerprints of the forms of a set of known values, to find them without the values.
///
/// Serializable so the engine can send it; the salt is wiped when dropped and never
/// shows in [`fmt::Debug`] output.
#[derive(Clone, Serialize, Deserialize)]
pub struct Fingerprints {
    salt: [u8; 32],
    entries: Vec<Entry>,
    #[serde(skip)]
    index: OnceLock<Vec<Group>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    /// 8 bits of a keyed function of the whole form (see the module docs).
    probe: u8,
    len: usize,
    tag: [u8; 16],
    /// Bit 0: base64; 1: widen left; 2: widen right; 3: URL-safe alphabet.
    kind: u8,
}

/// The entries of one form length.
#[derive(Clone)]
struct Group {
    len: usize,
    /// `B^(len-1)`, to take the outgoing byte off the rolling hash.
    top: u64,
    /// One bit per probe value.
    bits: [u64; 4],
    by_probe: HashMap<u8, Vec<usize>>,
}

/// The keys the salt gives.
struct Keys {
    /// Base of the rolling polynomial; odd.
    base: u64,
    /// XORed into the polynomial before mixing.
    mix: u64,
    /// Key of the tag.
    tag: [u8; 16],
}

impl Fingerprints {
    /// Fingerprints of every form of every value of `known`, keyed by `salt`. `salt`
    /// must be random and made anew for each run of the engine.
    pub fn build(known: &KnownSecrets, salt: [u8; 32]) -> Self {
        let forms = known.forms();
        let mut this = Self {
            salt,
            entries: Vec::with_capacity(forms.len()),
            index: OnceLock::new(),
        };
        let keys = this.keys();
        for form in forms {
            let bytes = form.text.as_bytes();
            this.entries.push(Entry {
                probe: probe_of(poly(keys.base, bytes), keys.mix),
                len: bytes.len(),
                tag: tag_of(&keys.tag, bytes),
                kind: encode_kind(form.kind),
            });
        }
        this
    }

    /// How many forms are fingerprinted.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether there is nothing to find.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn keys(&self) -> Keys {
        let word = |at: usize| {
            let mut bytes = [0u8; 8];
            if let Some(part) = self.salt.get(at..at + 8) {
                bytes.copy_from_slice(part);
            }
            u64::from_le_bytes(bytes)
        };
        let mut tag = [0u8; 16];
        tag.copy_from_slice(self.salt.get(16..).unwrap_or(&[0; 16]));
        Keys {
            base: word(0) | 1,
            mix: word(8),
            tag,
        }
    }

    fn index(&self) -> &[Group] {
        self.index.get_or_init(|| {
            let base = self.keys().base;
            let mut groups: Vec<Group> = Vec::new();
            for (i, e) in self.entries.iter().enumerate() {
                // `len` comes over the pipe unchecked: an empty form matches nothing.
                if e.len == 0 {
                    continue;
                }
                let at = match groups.iter().position(|g| g.len == e.len) {
                    Some(at) => at,
                    None => {
                        groups.push(Group {
                            len: e.len,
                            top: pow(base, e.len.saturating_sub(1)),
                            bits: [0; 4],
                            by_probe: HashMap::new(),
                        });
                        groups.len() - 1
                    }
                };
                if let Some(group) = groups.get_mut(at) {
                    if let Some(word) = group.bits.get_mut(usize::from(e.probe >> 6)) {
                        *word |= 1 << (e.probe & 63);
                    }
                    group.by_probe.entry(e.probe).or_default().push(i);
                }
            }
            groups
        })
    }

    /// Byte ranges in `text` whose bytes match a fingerprinted form, widened like
    /// [`KnownSecrets::find_ranges`]: sorted, overlaps merged.
    ///
    /// Where forms overlap this may mask a little more than the engine would; it never
    /// masks less. Time: one rolling hash per distinct form length per byte of `text`,
    /// and a tag only where the 8-bit probe matches.
    pub fn find_ranges(&self, text: &str) -> Vec<Range<usize>> {
        let bytes = text.as_bytes();
        if self.entries.is_empty() {
            return Vec::new();
        }
        let keys = self.keys();
        let mut found = Vec::new();
        for group in self.index() {
            let len = group.len;
            let Some(first) = bytes.get(..len) else {
                continue;
            };
            let mut hash = poly(keys.base, first);
            let mut at = 0;
            loop {
                let probe = probe_of(hash, keys.mix);
                let hit = group
                    .bits
                    .get(usize::from(probe >> 6))
                    .is_some_and(|w| w & (1 << (probe & 63)) != 0);
                if hit && text.is_char_boundary(at) {
                    self.check(group, probe, &keys, bytes, at, &mut found);
                }
                let (Some(&out), Some(&next)) = (bytes.get(at), bytes.get(at + len)) else {
                    break;
                };
                hash = hash
                    .wrapping_sub(u64::from(out).wrapping_mul(group.top))
                    .wrapping_mul(keys.base)
                    .wrapping_add(u64::from(next));
                at += 1;
            }
        }
        merge(found)
    }

    /// Compares the tag of `bytes[at..at + group.len]` with the entries of `probe`.
    fn check(
        &self,
        group: &Group,
        probe: u8,
        keys: &Keys,
        bytes: &[u8],
        at: usize,
        found: &mut Vec<(usize, usize)>,
    ) {
        let Some(candidate) = at.checked_add(group.len).and_then(|end| bytes.get(at..end)) else {
            return;
        };
        let mut tag = None;
        for &i in group.by_probe.get(&probe).into_iter().flatten() {
            let Some(e) = self.entries.get(i) else {
                continue;
            };
            let tag = *tag.get_or_insert_with(|| tag_of(&keys.tag, candidate));
            if tag == e.tag {
                found.push(decode_kind(e.kind).widen(bytes, at, at + group.len));
            }
        }
    }
}

/// `Σ bᵢ·base^(n-1-i) mod 2^64`.
fn poly(base: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(0u64, |hash, &b| {
        hash.wrapping_mul(base).wrapping_add(u64::from(b))
    })
}

/// `base^exp mod 2^64`.
fn pow(base: u64, mut exp: usize) -> u64 {
    let mut result = 1u64;
    let mut square = base;
    while exp > 0 {
        if exp & 1 == 1 {
            result = result.wrapping_mul(square);
        }
        square = square.wrapping_mul(square);
        exp >>= 1;
    }
    result
}

/// The top 8 bits of `fmix64(hash ^ mix)` (the MurmurHash3 finalizer, a bijection).
fn probe_of(hash: u64, mix: u64) -> u8 {
    let mut h = hash ^ mix;
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    (h >> 56) as u8
}

fn tag_of(key: &[u8; 16], bytes: &[u8]) -> [u8; 16] {
    SipHasher13x128::new_with_key(key).hash(bytes).as_bytes()
}

fn encode_kind(kind: Kind) -> u8 {
    match kind {
        Kind::Exact => 0,
        Kind::Base64 {
            left,
            right,
            url_safe,
        } => 1 | (u8::from(left) << 1) | (u8::from(right) << 2) | (u8::from(url_safe) << 3),
    }
}

fn decode_kind(bits: u8) -> Kind {
    if bits & 1 == 0 {
        return Kind::Exact;
    }
    Kind::Base64 {
        left: bits & 2 != 0,
        right: bits & 4 != 0,
        url_safe: bits & 8 != 0,
    }
}

impl Drop for Fingerprints {
    fn drop(&mut self) {
        self.salt.zeroize();
    }
}

impl fmt::Debug for Fingerprints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Fingerprints")
            .field("forms", &self.entries.len())
            .field("lengths", &self.index().len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    #[test]
    fn an_entry_with_an_impossible_length_is_skipped_and_the_rest_still_match() {
        let value = "made-up-fingerprint-value-0042";
        let known = KnownSecrets::from_values([value]);
        let mut prints = Fingerprints::build(&known, [5; 32]);
        // An entry as a broken or hostile message could carry it: the probe of a real
        // form, so the scan reaches it, and a length no text can have.
        let mut bad = prints
            .entries
            .iter()
            .find(|e| e.len == value.len() && e.kind == 0)
            .cloned()
            .unwrap();
        bad.len = usize::MAX;
        prints.entries.insert(0, bad);
        let text = format!("before {value} after");
        let found = std::panic::catch_unwind(|| prints.find_ranges(&text));
        assert!(
            found.is_ok(),
            "an entry with len = usize::MAX made find_ranges panic"
        );
        let start = text.find(value).unwrap();
        assert_eq!(found.unwrap(), vec![start..start + value.len()]);
    }

    /// What goes over the pipe, field by field: the salt, and per form a length, 8 probe
    /// bits and a 128-bit tag, nothing else. So a value with `n` forms gives out `8 * n`
    /// probe bits, each of them a function of a whole form.
    #[test]
    fn each_form_sends_an_8_bit_probe_of_the_whole_form_and_nothing_of_a_part() {
        let value = "made-up-fingerprint/value+0042";
        let known = KnownSecrets::from_values([value]);
        let salt = [0x5a; 32];
        let prints = Fingerprints::build(&known, salt);
        let wire: toml::Value = toml::Value::try_from(&prints).unwrap();

        let table = wire.as_table().unwrap();
        let mut fields: Vec<&str> = table.keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert_eq!(fields, ["entries", "salt"]);
        let entries = table["entries"].as_array().unwrap();
        assert_eq!(entries.len(), known.forms().len());
        let mut probe_bits = 0;
        for entry in entries {
            let entry = entry.as_table().unwrap();
            let mut keys: Vec<&str> = entry.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, ["kind", "len", "probe", "tag"]);
            let probe = entry["probe"].as_integer().unwrap();
            assert!((0..=255).contains(&probe));
            probe_bits += 8;
        }
        assert_eq!(probe_bits, 8 * known.forms().len());

        // Each probe and tag is recomputed from the whole form and nothing shorter.
        let keys = prints.keys();
        for (form, entry) in known.forms().iter().zip(&prints.entries) {
            let bytes = form.text.as_bytes();
            assert_eq!(entry.probe, probe_of(poly(keys.base, bytes), keys.mix));
            assert_eq!(entry.tag, tag_of(&keys.tag, bytes));
            assert_eq!(entry.len, bytes.len());
        }
    }

    #[test]
    fn the_rolling_hash_equals_the_hash_of_each_window() {
        let base = 0x9e37_79b9_7f4a_7c15 | 1;
        let text = b"one two three four five six seven";
        let len = 9;
        let top = pow(base, len - 1);
        let mut hash = poly(base, &text[..len]);
        for at in 0..text.len() - len {
            assert_eq!(hash, poly(base, &text[at..at + len]), "at {at}");
            hash = hash
                .wrapping_sub(u64::from(text[at]).wrapping_mul(top))
                .wrapping_mul(base)
                .wrapping_add(u64::from(text[at + len]));
        }
    }
}

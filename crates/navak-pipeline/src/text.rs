//! Text that must not reach logs, and the digest that binds an approval to it.

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// A piece of user content: the reply, its translation, the recipient, a claim.
///
/// `Debug` shows only the length, so a `{:?}` of any type that holds it, an error or a
/// journal line never carries the content itself. The text is reached only through
/// [`Sensitive::expose`], which the engine calls where the text is sent or shown.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sensitive(String);

impl Sensitive {
    /// Wraps a piece of content.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The content itself, for sending and for the card.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether there is nothing but white space.
    pub fn is_blank(&self) -> bool {
        self.0.trim().is_empty()
    }
}

impl fmt::Debug for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} chars>", self.0.chars().count())
    }
}

/// SHA-256 over a list of parts, each prefixed with its length so that `("ab", "c")` and
/// `("a", "bc")` never collide.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl Digest {
    /// The digest of the given parts, in order.
    pub fn of_parts(parts: &[&str]) -> Self {
        let mut hasher = Sha256::new();
        for part in parts {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        Self(hasher.finalize().into())
    }

    /// The full digest in lower-case hex, for storage.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A digest from [`Digest::to_hex`]; `None` for anything else.
    pub fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 64 || !hex.is_ascii() {
            return None;
        }
        let mut bytes = [0_u8; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
        }
        Some(Self(bytes))
    }

    /// The first eight hex digits, enough to tell two versions apart in a journal.
    pub fn short(&self) -> String {
        self.0[..4].iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({})", self.short())
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.short())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_shows_only_the_length() {
        let text = Sensitive::new("Dear Anna, the price is 900 EUR");
        let shown = format!("{text:?}");
        assert_eq!(shown, "<31 chars>");
        assert!(!shown.contains("Anna"));
    }

    #[test]
    fn parts_are_length_prefixed() {
        assert_ne!(
            Digest::of_parts(&["ab", "c"]),
            Digest::of_parts(&["a", "bc"])
        );
        assert_eq!(Digest::of_parts(&["a", "b"]), Digest::of_parts(&["a", "b"]));
        assert_eq!(Digest::of_parts(&["x"]).to_hex().len(), 64);
        assert_eq!(Digest::of_parts(&["x"]).short().len(), 8);
    }
}

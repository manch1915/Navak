//! The idempotency key of a reply and the record of what was sent when.
//!
//! The key is the channel, the recipient and the text, so the same words to the same person
//! are refused within the window even when the agent opens a new reply for them, or answers
//! in another thread.

use std::collections::HashMap;
use std::fmt;

use crate::UnixSeconds;
use crate::text::Digest;

/// Channel + recipient + text, normalized so that trivial differences do not get past it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct IdempotencyKey(Digest);

impl IdempotencyKey {
    /// The key of a reply. Channel and recipient are compared without case and outer
    /// spaces; the text with `\r\n` read as `\n` and outer white space dropped.
    pub fn new(channel: &str, recipient: &str, text: &str) -> Self {
        let channel = channel.trim().to_lowercase();
        let recipient = recipient.trim().to_lowercase();
        let text = text.replace("\r\n", "\n");
        Self(Digest::of_parts(&[
            "skiff-reply-v1",
            &channel,
            &recipient,
            text.trim(),
        ]))
    }

    /// The full key in hex, for storage.
    pub fn to_hex(&self) -> String {
        self.0.to_hex()
    }
}

impl fmt::Debug for IdempotencyKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IdempotencyKey({})", self.0.short())
    }
}

/// A send refused because the same key went out within the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Duplicate {
    /// When the first send was reserved.
    pub first_at: UnixSeconds,
}

/// Where the engine keeps the keys of sent replies (a table in its database).
///
/// [`SendLedger::reserve`] must be atomic: two replies that reserve the same key at once
/// get one `Ok` and one [`Duplicate`].
pub trait SendLedger {
    /// Records the key as sent at `now`, or refuses if it was recorded less than
    /// `window_secs` ago.
    fn reserve(
        &mut self,
        key: &IdempotencyKey,
        now: UnixSeconds,
        window_secs: u64,
    ) -> Result<(), Duplicate>;

    /// Forgets a reservation whose send surely did not leave, so the reply can be sent.
    fn release(&mut self, key: &IdempotencyKey);
}

/// A ledger in memory, for tests and for a caller that persists it itself.
#[derive(Debug, Default, Clone)]
pub struct MemoryLedger {
    sent: HashMap<IdempotencyKey, UnixSeconds>,
}

impl MemoryLedger {
    /// An empty ledger.
    pub fn new() -> Self {
        Self::default()
    }

    /// How many keys are recorded.
    pub fn len(&self) -> usize {
        self.sent.len()
    }

    /// Whether nothing is recorded.
    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }
}

impl SendLedger for MemoryLedger {
    fn reserve(
        &mut self,
        key: &IdempotencyKey,
        now: UnixSeconds,
        window_secs: u64,
    ) -> Result<(), Duplicate> {
        if let Some(&first_at) = self.sent.get(key) {
            // A clock that went back counts as inside the window: refusing is the safe side.
            if now.saturating_sub(first_at) < window_secs {
                return Err(Duplicate { first_at });
            }
        }
        self.sent.insert(*key, now);
        Ok(())
    }

    fn release(&mut self, key: &IdempotencyKey) {
        self.sent.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;

    #[test]
    fn key_ignores_case_spaces_and_line_endings() {
        let a = IdempotencyKey::new("gmail", "Anna@Example.com", "Hi\r\nthere\n");
        let b = IdempotencyKey::new(" Gmail", "anna@example.com ", "Hi\nthere");
        assert_eq!(a, b);
        assert_ne!(
            a,
            IdempotencyKey::new("telegram", "anna@example.com", "Hi\nthere")
        );
        assert_ne!(
            a,
            IdempotencyKey::new("gmail", "bob@example.com", "Hi\nthere")
        );
        assert_ne!(
            a,
            IdempotencyKey::new("gmail", "anna@example.com", "Hi there")
        );
    }

    #[test]
    fn key_debug_has_no_content() {
        let key = IdempotencyKey::new("gmail", "anna@example.com", "secret words");
        let shown = format!("{key:?}");
        assert!(!shown.contains("anna") && !shown.contains("secret"));
    }

    #[test]
    fn same_key_within_a_day_is_refused_and_allowed_after() {
        let mut ledger = MemoryLedger::new();
        let key = IdempotencyKey::new("gmail", "a@b.c", "text");
        assert_eq!(ledger.reserve(&key, 1_000, DAY), Ok(()));
        assert_eq!(
            ledger.reserve(&key, 1_000 + DAY - 1, DAY),
            Err(Duplicate { first_at: 1_000 })
        );
        assert_eq!(ledger.reserve(&key, 1_000 + DAY, DAY), Ok(()));
    }

    #[test]
    fn clock_going_back_is_still_a_duplicate() {
        let mut ledger = MemoryLedger::new();
        let key = IdempotencyKey::new("gmail", "a@b.c", "text");
        ledger.reserve(&key, 5_000, DAY).unwrap();
        assert!(ledger.reserve(&key, 4_000, DAY).is_err());
    }

    #[test]
    fn released_key_can_be_sent() {
        let mut ledger = MemoryLedger::new();
        let key = IdempotencyKey::new("gmail", "a@b.c", "text");
        ledger.reserve(&key, 10, DAY).unwrap();
        ledger.release(&key);
        assert!(ledger.is_empty());
        assert_eq!(ledger.reserve(&key, 11, DAY), Ok(()));
    }
}

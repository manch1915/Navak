//! One-time inline buttons.
//!
//! `callback_data` carries only a random 128-bit key. What the button does, which chat it
//! belongs to, which engine run issued it and when it runs out are stored by the caller
//! ([`ButtonStore`]); a press is resolved by claiming the key, which succeeds once.
//!
//! Lifetimes are measured on the engine run's monotonic clock: milliseconds since
//! [`Buttons`] was created. A key from an earlier run is refused by its generation, so a
//! restart voids every button that was out.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};
use tokio::time::Instant;

use crate::store::StoreError;

/// How long a button stays valid.
pub const BUTTON_TTL: Duration = Duration::from_secs(15 * 60);

/// Bytes of randomness in a key.
const KEY_BYTES: usize = 16;

/// A button key: 16 random bytes, sent as 32 lower-case hex characters (well under the
/// 64-byte `callback_data` limit).
#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ButtonKey([u8; KEY_BYTES]);

impl ButtonKey {
    pub(crate) fn random() -> Result<Self, ButtonError> {
        let mut raw = [0u8; KEY_BYTES];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| ButtonError::Random)?;
        Ok(Self(raw))
    }

    /// The `callback_data` text.
    pub fn to_callback_data(&self) -> String {
        let mut out = String::with_capacity(KEY_BYTES * 2);
        for b in self.0 {
            out.push(hex_digit(b >> 4));
            out.push(hex_digit(b & 15));
        }
        out
    }

    /// Reads `callback_data`; anything but exactly 32 lower-case hex characters is refused.
    pub fn parse(data: &str) -> Option<Self> {
        let bytes = data.as_bytes();
        if bytes.len() != KEY_BYTES * 2 {
            return None;
        }
        let mut raw = [0u8; KEY_BYTES];
        for (slot, pair) in raw.iter_mut().zip(bytes.as_chunks::<2>().0) {
            *slot = (hex_value(pair[0])? << 4) | hex_value(pair[1])?;
        }
        Some(Self(raw))
    }
}

impl fmt::Debug for ButtonKey {
    // A short prefix is enough to tell keys apart in a log; the whole key is never printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ButtonKey({:02x}{:02x}…)", self.0[0], self.0[1])
    }
}

fn hex_digit(v: u8) -> char {
    char::from(b"0123456789abcdef"[usize::from(v & 15)])
}

fn hex_value(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

/// What the caller stores for a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ButtonRecord<A> {
    /// The caller's action (for the engine, an outbox id and a decision).
    pub action: A,
    /// The chat the button was sent to; a press from another chat is refused.
    pub chat_id: i64,
    /// Engine run that issued the button.
    pub generation: u64,
    /// Expiry, in milliseconds of the issuing run's clock.
    pub expires_at_ms: u64,
}

/// Result of claiming a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim<A> {
    /// First claim: the record, now marked used.
    Claimed(ButtonRecord<A>),
    /// The key was claimed before.
    AlreadyUsed,
    /// No such key.
    Unknown,
}

/// Where the caller keeps button records.
///
/// `claim` must be atomic, for instance
/// `UPDATE telegram_buttons SET used = 1 WHERE key = ? AND used = 0` followed by reading
/// the row, so two presses racing each other cannot both succeed.
pub trait ButtonStore<A> {
    /// Saves a new record.
    ///
    /// # Errors
    /// [`StoreError`] when the record cannot be written.
    fn insert(&mut self, key: ButtonKey, record: ButtonRecord<A>) -> Result<(), StoreError>;

    /// Marks the key used and returns its record, once.
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be read or written.
    fn claim(&mut self, key: &ButtonKey) -> Result<Claim<A>, StoreError>;

    /// Claims an actual press. Durable stores apply a valid session selection in
    /// the same transaction, so consuming the button cannot lose the new target.
    fn claim_press(
        &mut self,
        key: &ButtonKey,
        _chat: i64,
        _generation: u64,
        _elapsed: u64,
    ) -> Result<Claim<A>, StoreError> {
        self.claim(key)
    }

    /// Removes records no press can use any more: from another run, or expired by
    /// `now_ms` on this run's clock. Called before every new record is stored; the default
    /// keeps everything (a database may clean up on its own schedule).
    ///
    /// # Errors
    /// [`StoreError`] when the store cannot be written.
    fn purge(&mut self, generation: u64, now_ms: u64) -> Result<(), StoreError> {
        let _ = (generation, now_ms);
        Ok(())
    }
}

/// A refused button press or a failed issue.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ButtonError {
    /// `callback_data` is not a key Navak issued.
    #[error("unknown button")]
    Unknown,
    /// Pressed before: the decision is already made.
    #[error("the button was already used")]
    AlreadyUsed,
    /// Past its lifetime.
    #[error("the button has expired")]
    Expired,
    /// Issued by an earlier engine run.
    #[error("the button is from an earlier run")]
    StaleGeneration,
    /// Pressed in a chat it was not sent to.
    #[error("the button belongs to another chat")]
    WrongChat,
    /// The store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The system random source failed.
    #[error("no random source available")]
    Random,
}

/// Issues and resolves one-time buttons for one engine run.
#[derive(Debug)]
pub struct Buttons<A, S> {
    store: S,
    generation: u64,
    start: Instant,
    ttl: Duration,
    _action: std::marker::PhantomData<fn() -> A>,
}

impl<A, S: ButtonStore<A>> Buttons<A, S> {
    /// Buttons for the run numbered `generation` (incremented by the engine at every
    /// start), with lifetimes counted from `now`.
    pub fn new(store: S, generation: u64, now: Instant) -> Self {
        Self {
            store,
            generation,
            start: now,
            ttl: BUTTON_TTL,
            _action: std::marker::PhantomData,
        }
    }

    /// Changes the lifetime of buttons issued from now on.
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// The run number.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The store.
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Stores `action` under a new random key and returns the key for `callback_data`.
    ///
    /// # Errors
    /// [`ButtonError::Random`] or [`ButtonError::Store`].
    pub fn issue(
        &mut self,
        action: A,
        chat_id: i64,
        now: Instant,
    ) -> Result<ButtonKey, ButtonError> {
        let key = ButtonKey::random()?;
        self.record(key, action, chat_id, now)?;
        Ok(key)
    }

    /// Binds a reserved key to its action with the lifetime of the original prompt.
    pub(crate) fn record(
        &mut self,
        key: ButtonKey,
        action: A,
        chat_id: i64,
        issued: Instant,
    ) -> Result<(), ButtonError> {
        let issued_ms = self.elapsed_ms(issued);
        self.store.purge(self.generation, issued_ms)?;
        let expires_at_ms = issued_ms.saturating_add(millis(self.ttl));
        self.store.insert(
            key,
            ButtonRecord {
                action,
                chat_id,
                generation: self.generation,
                expires_at_ms,
            },
        )?;
        Ok(())
    }

    /// Resolves a press from `chat_id`. The key is claimed first, so an expired, stale or
    /// misdirected press also uses it up; none of them returns the action.
    ///
    /// # Errors
    /// The [`ButtonError`] naming why the press is refused.
    pub fn resolve(
        &mut self,
        key: &ButtonKey,
        chat_id: i64,
        now: Instant,
    ) -> Result<A, ButtonError> {
        let elapsed = self.elapsed_ms(now);
        let record = match self
            .store
            .claim_press(key, chat_id, self.generation, elapsed)?
        {
            Claim::Claimed(record) => record,
            Claim::AlreadyUsed => return Err(ButtonError::AlreadyUsed),
            Claim::Unknown => return Err(ButtonError::Unknown),
        };
        if record.generation != self.generation {
            return Err(ButtonError::StaleGeneration);
        }
        if elapsed >= record.expires_at_ms {
            return Err(ButtonError::Expired);
        }
        if record.chat_id != chat_id {
            return Err(ButtonError::WrongChat);
        }
        Ok(record.action)
    }

    /// Uses a key up without acting on it: the prompt it belonged to was decided another
    /// way (in the window, or by a sibling button), so a later press only hears "already
    /// decided".
    ///
    /// # Errors
    /// [`ButtonError::Store`] when the store fails.
    pub fn revoke(&mut self, key: &ButtonKey) -> Result<(), ButtonError> {
        self.store.claim(key)?;
        Ok(())
    }

    fn elapsed_ms(&self, now: Instant) -> u64 {
        millis(now.saturating_duration_since(self.start))
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Button records in memory, for tests and for a caller without a database.
#[derive(Debug)]
pub struct MemoryButtonStore<A> {
    records: HashMap<ButtonKey, (ButtonRecord<A>, bool)>,
}

impl<A> Default for MemoryButtonStore<A> {
    fn default() -> Self {
        Self {
            records: HashMap::new(),
        }
    }
}

impl<A> MemoryButtonStore<A> {
    /// Most records kept; past it, used records are dropped first.
    const CAPACITY: usize = 4096;

    /// Number of records held.
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether no record is held.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

impl<A: Clone> ButtonStore<A> for MemoryButtonStore<A> {
    fn insert(&mut self, key: ButtonKey, record: ButtonRecord<A>) -> Result<(), StoreError> {
        if self.records.len() >= Self::CAPACITY {
            self.records.retain(|_, (_, used)| !*used);
        }
        if self.records.len() >= Self::CAPACITY {
            return Err(StoreError::new("too many open buttons"));
        }
        self.records.insert(key, (record, false));
        Ok(())
    }

    fn claim(&mut self, key: &ButtonKey) -> Result<Claim<A>, StoreError> {
        Ok(match self.records.get_mut(key) {
            None => Claim::Unknown,
            Some((_, true)) => Claim::AlreadyUsed,
            Some((record, used)) => {
                *used = true;
                Claim::Claimed(record.clone())
            }
        })
    }

    fn purge(&mut self, generation: u64, now_ms: u64) -> Result<(), StoreError> {
        self.records.retain(|_, (record, _)| {
            record.generation == generation && record.expires_at_ms > now_ms
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buttons(
        generation: u64,
        now: Instant,
    ) -> Buttons<&'static str, MemoryButtonStore<&'static str>> {
        Buttons::new(MemoryButtonStore::default(), generation, now)
    }

    #[test]
    fn key_round_trips_and_fits_callback_data() {
        let key = ButtonKey::random().unwrap();
        let data = key.to_callback_data();
        assert_eq!(data.len(), 32);
        assert_eq!(ButtonKey::parse(&data), Some(key));
        assert!(!format!("{key:?}").contains(&data));
        for bad in [
            "",
            "ABCDEF0123456789abcdef0123456789",
            "zz",
            &"a".repeat(33),
        ] {
            assert_eq!(ButtonKey::parse(bad), None);
        }
    }

    #[test]
    fn a_press_resolves_once() {
        let now = Instant::now();
        let mut b = buttons(1, now);
        let key = b.issue("approve:42", 10, now).unwrap();
        assert_eq!(b.resolve(&key, 10, now), Ok("approve:42"));
        assert_eq!(b.resolve(&key, 10, now), Err(ButtonError::AlreadyUsed));
    }

    #[test]
    fn an_expired_press_is_refused() {
        let now = Instant::now();
        let mut b = buttons(1, now);
        let key = b.issue("approve:42", 10, now).unwrap();
        assert_eq!(
            b.resolve(&key, 10, now + BUTTON_TTL),
            Err(ButtonError::Expired)
        );
        // And stays refused.
        assert_eq!(b.resolve(&key, 10, now), Err(ButtonError::AlreadyUsed));
    }

    #[test]
    fn a_press_from_another_chat_is_refused() {
        let now = Instant::now();
        let mut b = buttons(1, now);
        let key = b.issue("approve:42", 10, now).unwrap();
        assert_eq!(b.resolve(&key, 11, now), Err(ButtonError::WrongChat));
    }

    #[test]
    fn unknown_keys_are_refused() {
        let now = Instant::now();
        let mut b = buttons(1, now);
        let other = ButtonKey::random().unwrap();
        assert_eq!(b.resolve(&other, 10, now), Err(ButtonError::Unknown));
    }

    #[test]
    fn expired_unpressed_buttons_do_not_fill_the_store() {
        let now = Instant::now();
        let ttl = Duration::from_secs(60);
        let mut b = buttons(1, now).with_ttl(ttl);
        for _ in 0..MemoryButtonStore::<&str>::CAPACITY {
            b.issue("noop", 10, now).unwrap();
        }
        // None was pressed; all have run out.
        let later = now + ttl;
        let key = b.issue("approve:1", 10, later);
        assert!(key.is_ok(), "issue refused: {key:?}");
        assert_eq!(b.store().len(), 1);
        assert_eq!(b.resolve(&key.unwrap(), 10, later), Ok("approve:1"));
    }

    #[test]
    fn a_restart_voids_old_buttons() {
        let now = Instant::now();
        let mut old = buttons(1, now);
        let key = old.issue("approve:42", 10, now).unwrap();
        // The next run reads the same store with a new generation.
        let mut next = Buttons::new(old.store, 2, now);
        assert_eq!(
            next.resolve(&key, 10, now),
            Err(ButtonError::StaleGeneration)
        );
    }
}

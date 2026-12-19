//! Pairing with the owner and who may talk to the bot.
//!
//! The window shows a one-time code; the owner sends `/start <code>` (or opens
//! `t.me/<bot>?start=<code>`) in a private chat; a match moves the pairing to "waiting for
//! confirmation", and only the window's confirmation links the account. The bot never
//! answers anyone during pairing, so strangers learn nothing.
//!
//! Times are monotonic ([`tokio::time::Instant`]): a wall clock change neither extends nor
//! shortens a code. A code dies with the engine.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};
use tokio::time::Instant;

/// Characters of a pairing code: upper-case letters and digits without `0 O 1 I`.
/// 32 symbols, so a random byte maps to one without bias.
pub const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Length of a pairing code: 8 symbols, 40 bits.
pub const CODE_LEN: usize = 8;

/// How long a code, and a match waiting for confirmation, stay valid.
pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);

/// Wrong codes, from anyone, after which the code is revoked.
pub const MAX_WRONG_CODES: u32 = 5;

/// The linked account. In a private chat both ids are equal; both are kept and checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Owner {
    /// `from.id` of the owner.
    pub user_id: i64,
    /// Id of the private chat with the owner.
    pub chat_id: i64,
}

/// An account whose code matched, waiting for the window's confirmation.
///
/// The first name and the username are chosen by whoever sent the code and prove nothing:
/// anyone can call themselves after the owner. The confirmation prompt must therefore show
/// [`Candidate::user_id`], the only field Telegram vouches for, and must say plainly when
/// there is no username (`username == None`) instead of leaving the place empty.
#[derive(Clone, PartialEq, Eq)]
pub struct Candidate {
    /// `from.id`, assigned by Telegram; always shown in the confirmation prompt.
    pub user_id: i64,
    /// Private chat id.
    pub chat_id: i64,
    /// First name as the sender set it; may imitate anyone.
    pub first_name: String,
    /// `@username` without the `@`, or `None` when the account has none.
    pub username: Option<String>,
}

impl fmt::Debug for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Candidate")
            .field("user_id", &self.user_id)
            .field("chat_id", &self.chat_id)
            .finish_non_exhaustive()
    }
}

/// A freshly issued pairing code, for the window to show.
#[derive(Clone, PartialEq, Eq)]
pub struct PairingCode(String);

impl PairingCode {
    /// The code.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `https://t.me/<bot>?start=<code>`; the code is a valid `start` parameter.
    pub fn start_link(&self, bot_username: &str) -> String {
        format!(
            "https://t.me/{}?start={}",
            bot_username.trim_start_matches('@'),
            self.0
        )
    }
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingCode(‹hidden›)")
    }
}

/// What a pairing attempt led to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingEvent {
    /// The code matched; the window should ask the owner to confirm this account.
    Matched(Candidate),
    /// A wrong code; this many more are allowed before the code is revoked.
    Wrong {
        /// Wrong codes left.
        remaining: u32,
    },
    /// Too many wrong codes: the code was revoked and a new one is needed.
    Revoked,
    /// The code had expired.
    Expired,
}

/// Pairing state as the window shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessStatus {
    /// No account linked and no code out.
    Unlinked,
    /// A code is out.
    CodeIssued {
        /// Time left.
        remaining: Duration,
    },
    /// A code matched; the window must confirm or reject.
    AwaitingConfirm(Candidate),
    /// Linked to this account.
    Linked(Owner),
}

/// A refused pairing step.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AccessError {
    /// An account is linked; unlink first.
    #[error("an account is already linked")]
    AlreadyLinked,
    /// Nothing is waiting for confirmation, or it waits for another account.
    #[error("no matching account is waiting for confirmation")]
    NothingToConfirm,
    /// The wait for confirmation ran out.
    #[error("the confirmation has expired")]
    Expired,
    /// The system random source failed.
    #[error("no random source available")]
    Random,
}

enum State {
    Unlinked,
    CodeIssued {
        code: [u8; CODE_LEN],
        expires: Instant,
        wrong: u32,
    },
    AwaitingConfirm {
        candidate: Candidate,
        expires: Instant,
    },
    Linked(Owner),
}

/// Pairing and the owner check, shared between the poller and the engine through
/// [`SharedAccess`].
pub struct Access {
    state: State,
}

/// [`Access`] shared between tasks.
pub type SharedAccess = Arc<Mutex<Access>>;

impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match &self.state {
            State::Unlinked => "unlinked",
            State::CodeIssued { .. } => "code issued",
            State::AwaitingConfirm { .. } => "awaiting confirmation",
            State::Linked(_) => "linked",
        };
        f.debug_struct("Access").field("state", &state).finish()
    }
}

impl Access {
    /// Nothing linked.
    pub fn unlinked() -> Self {
        Self {
            state: State::Unlinked,
        }
    }

    /// Linked to an owner read back from storage.
    pub fn linked(owner: Owner) -> Self {
        Self {
            state: State::Linked(owner),
        }
    }

    /// Wraps for sharing.
    pub fn shared(self) -> SharedAccess {
        Arc::new(Mutex::new(self))
    }

    /// The linked owner.
    pub fn owner(&self) -> Option<Owner> {
        match self.state {
            State::Linked(owner) => Some(owner),
            _ => None,
        }
    }

    /// The state for the window; an expired code or confirmation reads as unlinked.
    pub fn status(&mut self, now: Instant) -> AccessStatus {
        self.expire(now);
        match &self.state {
            State::Unlinked => AccessStatus::Unlinked,
            State::CodeIssued { expires, .. } => AccessStatus::CodeIssued {
                remaining: expires.saturating_duration_since(now),
            },
            State::AwaitingConfirm { candidate, .. } => {
                AccessStatus::AwaitingConfirm(candidate.clone())
            }
            State::Linked(owner) => AccessStatus::Linked(*owner),
        }
    }

    /// Issues a new code, replacing any code or confirmation in progress.
    ///
    /// # Errors
    /// [`AccessError::AlreadyLinked`] while an account is linked;
    /// [`AccessError::Random`] when the system random source fails.
    pub fn issue_code(&mut self, now: Instant) -> Result<PairingCode, AccessError> {
        if matches!(self.state, State::Linked(_)) {
            return Err(AccessError::AlreadyLinked);
        }
        let mut raw = [0u8; CODE_LEN];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| AccessError::Random)?;
        let code = raw.map(|b| CODE_ALPHABET[usize::from(b & 31)]);
        let text = String::from_utf8_lossy(&code).into_owned();
        self.state = State::CodeIssued {
            code,
            expires: now + CODE_TTL,
            wrong: 0,
        };
        Ok(PairingCode(text))
    }

    /// The window's "link": confirms the waiting account.
    ///
    /// # Errors
    /// [`AccessError::NothingToConfirm`] when no account, or another one, is waiting;
    /// [`AccessError::Expired`] after [`CODE_TTL`].
    pub fn confirm(&mut self, user_id: i64, now: Instant) -> Result<Owner, AccessError> {
        match &self.state {
            State::AwaitingConfirm { candidate, expires } if candidate.user_id == user_id => {
                if now >= *expires {
                    self.state = State::Unlinked;
                    return Err(AccessError::Expired);
                }
                let owner = Owner {
                    user_id: candidate.user_id,
                    chat_id: candidate.chat_id,
                };
                self.state = State::Linked(owner);
                Ok(owner)
            }
            _ => Err(AccessError::NothingToConfirm),
        }
    }

    /// The window's "not me": drops the waiting account and the code.
    pub fn reject(&mut self) {
        if !matches!(self.state, State::Linked(_)) {
            self.state = State::Unlinked;
        }
    }

    /// The window's "unlink": takes effect at once, for every update read afterwards.
    pub fn unlink(&mut self) {
        self.state = State::Unlinked;
    }

    /// Whether a code is out, so a stranger's message may be a pairing attempt.
    pub(crate) fn code_pending(&mut self, now: Instant) -> bool {
        self.expire(now);
        matches!(self.state, State::CodeIssued { .. })
    }

    /// Checks a code sent from a private chat. The comparison takes the same time for any
    /// input of the right length; the length itself is public.
    pub(crate) fn try_code(
        &mut self,
        candidate: Candidate,
        attempt: &str,
        now: Instant,
    ) -> Option<PairingEvent> {
        let State::CodeIssued {
            code,
            expires,
            wrong,
        } = &mut self.state
        else {
            return None;
        };
        if now >= *expires {
            self.state = State::Unlinked;
            return Some(PairingEvent::Expired);
        }
        if codes_equal(code, attempt) {
            self.state = State::AwaitingConfirm {
                candidate: candidate.clone(),
                expires: now + CODE_TTL,
            };
            return Some(PairingEvent::Matched(candidate));
        }
        *wrong += 1;
        if *wrong >= MAX_WRONG_CODES {
            self.state = State::Unlinked;
            return Some(PairingEvent::Revoked);
        }
        Some(PairingEvent::Wrong {
            remaining: MAX_WRONG_CODES - *wrong,
        })
    }

    fn expire(&mut self, now: Instant) {
        let expired = match &self.state {
            State::CodeIssued { expires, .. } | State::AwaitingConfirm { expires, .. } => {
                now >= *expires
            }
            _ => false,
        };
        if expired {
            self.state = State::Unlinked;
        }
    }
}

/// Constant-time comparison of the code with an attempt, case-insensitive.
fn codes_equal(code: &[u8; CODE_LEN], attempt: &str) -> bool {
    let attempt = attempt.trim().as_bytes();
    if attempt.len() != CODE_LEN {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in code.iter().zip(attempt) {
        diff |= a ^ b.to_ascii_uppercase();
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: i64) -> Candidate {
        Candidate {
            user_id: id,
            chat_id: id,
            first_name: "A".into(),
            username: None,
        }
    }

    #[test]
    fn codes_use_the_alphabet_and_length() {
        let mut access = Access::unlinked();
        let now = Instant::now();
        for _ in 0..50 {
            let code = access.issue_code(now).unwrap();
            assert_eq!(code.as_str().len(), CODE_LEN);
            assert!(code.as_str().bytes().all(|b| CODE_ALPHABET.contains(&b)));
            assert!(!code.as_str().contains(['0', 'O', '1', 'I']));
        }
        let code = access.issue_code(now).unwrap();
        assert!(!format!("{code:?}").contains(code.as_str()));
    }

    #[test]
    fn matching_code_waits_for_confirmation_and_is_used_once() {
        let mut access = Access::unlinked();
        let now = Instant::now();
        let code = access.issue_code(now).unwrap();
        let lower = code.as_str().to_lowercase();
        assert_eq!(
            access.try_code(candidate(7), &lower, now),
            Some(PairingEvent::Matched(candidate(7)))
        );
        // The code is spent: a second use does nothing.
        assert_eq!(access.try_code(candidate(8), code.as_str(), now), None);
        assert_eq!(access.confirm(8, now), Err(AccessError::NothingToConfirm));
        let owner = access.confirm(7, now).unwrap();
        assert_eq!(access.owner(), Some(owner));
        assert_eq!(access.issue_code(now), Err(AccessError::AlreadyLinked));
        access.unlink();
        assert_eq!(access.owner(), None);
    }

    #[test]
    fn code_expires_after_its_lifetime() {
        let mut access = Access::unlinked();
        let now = Instant::now();
        let code = access.issue_code(now).unwrap();
        let late = now + CODE_TTL;
        assert_eq!(
            access.try_code(candidate(7), code.as_str(), late),
            Some(PairingEvent::Expired)
        );
        assert_eq!(access.status(late), AccessStatus::Unlinked);
    }

    #[test]
    fn confirmation_expires_too() {
        let mut access = Access::unlinked();
        let now = Instant::now();
        let code = access.issue_code(now).unwrap();
        access.try_code(candidate(7), code.as_str(), now);
        assert_eq!(access.confirm(7, now + CODE_TTL), Err(AccessError::Expired));
        assert_eq!(access.owner(), None);
    }

    #[test]
    fn wrong_codes_revoke_the_code() {
        let mut access = Access::unlinked();
        let now = Instant::now();
        let code = access.issue_code(now).unwrap();
        for left in (1..MAX_WRONG_CODES).rev() {
            assert_eq!(
                access.try_code(candidate(9), "ZZZZZZZZ", now),
                Some(PairingEvent::Wrong { remaining: left })
            );
        }
        assert_eq!(
            access.try_code(candidate(9), "ZZZZZZZZ", now),
            Some(PairingEvent::Revoked)
        );
        // Even the right code is useless now.
        assert_eq!(access.try_code(candidate(7), code.as_str(), now), None);
        assert_eq!(access.status(now), AccessStatus::Unlinked);
    }

    #[test]
    fn comparison_rejects_other_lengths() {
        let code = *b"ABCDEFGH";
        assert!(codes_equal(&code, " abcdefgh "));
        assert!(!codes_equal(&code, "ABCDEFG"));
        assert!(!codes_equal(&code, "ABCDEFGHJ"));
        assert!(!codes_equal(&code, "ABCDEFGJ"));
    }
}

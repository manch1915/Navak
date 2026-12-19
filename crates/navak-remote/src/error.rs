//! Errors. Messages never carry token, code or key values.

use thiserror::Error;

use crate::clock::Millis;

/// The OS generator failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("the random number generator failed: {0}")]
pub struct EntropyError(pub String);

/// The device store failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoreError {
    /// The backing storage failed.
    #[error("device storage failed: {0}")]
    Backend(String),
}

/// Why a token was not accepted. On the wire every variant is the same "unauthorized" so
/// that a caller cannot tell a revoked device from a wrong token; the variants are for the
/// journal and tests.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AuthError {
    /// No device has this token.
    #[error("unknown device token")]
    UnknownToken,
    /// The device was revoked.
    #[error("the device was revoked")]
    Revoked,
    /// The device was not used for longer than the idle limit.
    #[error("the device token expired after being idle")]
    Idle,
    /// Too many failures from this peer; try again later.
    #[error("too many failed attempts; locked until {until}")]
    Locked {
        /// When the lock ends.
        until: Millis,
    },
    /// The token is not in the expected shape.
    #[error("malformed device token")]
    Malformed,
    /// The device store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// A call a remote client may not make. Returned before the call's parameters are parsed
/// for [`Forbidden::Method`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Forbidden {
    /// The method is not on the allow-list for remote clients.
    #[error("method `{0}` is not allowed for remote clients")]
    Method(String),
    /// The method is on the list but needs a scope the device does not have.
    #[error("method `{method}` needs the `{scope}` scope")]
    Scope {
        /// The method.
        method: String,
        /// The scope it needs.
        scope: &'static str,
    },
    /// The parameters ask for something only the machine may do (an "always" answer, a
    /// remembered rule, an edited command).
    #[error("method `{method}`: {reason}")]
    Params {
        /// The method.
        method: String,
        /// What is not allowed, in words.
        reason: &'static str,
    },
    /// Too many calls in the window.
    #[error("rate limit reached; retry after {retry_at}")]
    RateLimited {
        /// When calls are accepted again.
        retry_at: Millis,
    },
    /// The device was revoked or went idle since the connection was opened.
    #[error("the device is no longer authorized")]
    NoLongerAuthorized,
}

impl Forbidden {
    /// The error code for the protocol (`forbidden` or `rate_limited`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::RateLimited { .. } => "rate_limited",
            Self::NoLongerAuthorized => "unauthorized",
            _ => "forbidden",
        }
    }
}

/// Why a pairing step failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PairingError {
    /// No open pairing has this code (wrong, already used, or never issued).
    #[error("unknown or already used pairing code")]
    UnknownCode,
    /// No pairing has this id.
    #[error("unknown pairing")]
    UnknownPairing,
    /// The pairing expired.
    #[error("the pairing code expired")]
    Expired,
    /// The step does not fit the pairing's state (e.g. finishing before the machine
    /// confirmed).
    #[error("pairing is {state}, not {expected}")]
    WrongState {
        /// The state it is in.
        state: &'static str,
        /// The state the step needs.
        expected: &'static str,
    },
    /// The owner refused it on the machine.
    #[error("the pairing was refused on the machine")]
    Refused,
    /// The phone's proof of the claim does not match.
    #[error("the claim secret does not match")]
    BadClaimSecret,
    /// Too many pairings are open at once.
    #[error("too many pairings are open; finish or cancel one first")]
    TooMany,
    /// The device name or key is not acceptable.
    #[error("invalid pairing input: {0}")]
    Invalid(&'static str),
    /// Too many wrong codes; try again later.
    #[error("too many wrong pairing codes; locked until {until}")]
    Locked {
        /// When the lock ends.
        until: Millis,
    },
    /// The random number generator failed.
    #[error(transparent)]
    Entropy(#[from] EntropyError),
    /// The device store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

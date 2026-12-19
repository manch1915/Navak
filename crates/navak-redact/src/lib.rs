//! Finding and masking secrets (keys, tokens, passwords) in text.
//!
//! Tokens and keys must not reach the session feed, the gateway's call log, the outbox
//! or the search index. This crate does the finding and the masking; it does no input or
//! output and runs no tasks.
//!
//! - **Known values.** The caller passes exact strings it knows to be secret (values
//!   from the Windows credential store, provider keys, MCP secrets) as [`KnownSecrets`];
//!   they are masked wherever they occur, with no expression involved, as they are and
//!   JSON-escaped, URL-encoded, in base64 and in hex. Their [`Debug`](std::fmt::Debug)
//!   output shows only how many there are, and they are wiped from memory on drop.
//!   [`KnownStream`] masks them in a stream holding back only [`KnownSecrets::hold`]
//!   bytes; [`Fingerprints`] lets a process that must not hold the values find them by
//!   keyed hashes.
//!   [`SharedKnown`] is the process-wide set of permanent and scoped known values;
//!   [`LiveRedactor`] masks with its newest state.
//! - **Cutting to size.** [`Redactor::redact_truncated`] masks first and cuts after, never
//!   inside a char or a label.
//! - **Rules.** Everything else is found by [`Rules`] written as data in a format modelled
//!   on gitleaks: an expression, the group holding the secret, keywords for a fast
//!   prefilter, a minimum entropy and allowlists. The built-in set lives in
//!   `rules/default.toml`; an owner's rules can be added with
//!   [`Rules::extend_from_toml`].
//! - **Masking.** [`Redactor::redact`] replaces each secret with a label such as
//!   `‹секрет: github-token›` ([`Lang`] picks the language) and returns the byte ranges of
//!   the secrets in the original text with the rule that found each. The label holds
//!   neither the length nor any character of the secret.
//! - **Secret fields.** In structured data a value under a field such as `password` or
//!   `api_key` is a secret whatever it looks like: [`is_secret_key`] names such fields, and
//!   the caller masks the whole value with the label of [`SECRET_FIELD`].
//! - **Streams.** [`StreamRedactor`] masks output that arrives in chunks; a secret split
//!   between two chunks is still found, at the price of holding back the last lines.
//!
//! Time is linear in the length of the text: one keyword pass picks the rules worth
//! running, and the `regex` crate never backtracks. [`Redactor::redact`] takes text of any
//! length; [`StreamRedactor`] holds back at most [`MAX_HOLD`] bytes of an unfinished line.
//!
//! Finding secrets in text is a heuristic: it errs on the side of masking, and a secret
//! in a format no rule knows passes unmasked unless it is a known value.
//!
//! ```
//! use navak_redact::{KnownSecrets, Lang, Redactor, Rules};
//!
//! let rules = Rules::builtin().unwrap();
//! let known = KnownSecrets::from_values(["s3cr3t-value-from-the-store"]);
//! let redactor = Redactor::new(rules, known, Lang::En);
//! let out = redactor.redact("token s3cr3t-value-from-the-store in use");
//! assert_eq!(out.text, "token ‹secret: known-secret› in use");
//! assert_eq!(out.spans[0].range, 6..33);
//! ```

#![warn(missing_docs)]

mod fingerprint;
mod forms;
mod keys;
mod known;
mod known_stream;
mod redactor;
mod rules;
mod shared;
mod stream;
mod truncate;

pub use fingerprint::Fingerprints;
pub use keys::{SECRET_FIELD, is_secret_key};
pub use known::{KnownSecrets, MIN_KNOWN_LEN};
pub use known_stream::{KNOWN_MAX_HOLD, KnownStream};
pub use redactor::{KNOWN_SECRET, Lang, Redacted, Redactor, Span};
pub use rules::{Rules, RulesError};
pub use shared::{GrowthSubscription, LiveRedactor, ScopedKnown, SharedKnown};
pub use stream::{HOLD, MAX_HOLD, StreamRedactor};
pub use truncate::Truncated;

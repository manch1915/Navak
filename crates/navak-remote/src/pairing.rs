//! Pairing a phone by QR, as a state machine.
//!
//! ```text
//!  offer() ──► Offered ──claim(code, name, key)──► AwaitingConfirmation
//!                │                                   │            │
//!             expires                        confirm(scopes)   refuse()
//!                ▼                                   ▼            ▼
//!             Expired                            Confirmed     Refused
//!                                                    │
//!                                    finish(claim secret) ──► Completed (token issued once)
//! ```
//!
//! - The code is 128 random bits, lives [`PairingConfig::code_ttl`] and is good for one
//!   claim: a claimed pairing is no longer `Offered`, so the same code finds nothing.
//! - Claiming sends the device's public key; both sides show a two-digit [`check_code`]
//!   derived from the code and that key, so the owner sees that the phone asking is the
//!   phone in hand.
//! - Nothing is issued before the owner confirms on the machine: `finish` before
//!   `confirm` fails with the state it is in. Only the phone that claimed can finish (it
//!   holds the claim secret).
//! - Wrong codes and wrong claim secrets count towards a lockout of all pairing.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::audit::{AuditAction, AuditEntry, AuditLog, AuditOutcome};
use crate::clock::{Clock, MINUTE, Millis};
use crate::device::{Device, DeviceId, DeviceKey, Scopes, clean_name};
use crate::entropy::{Entropy, random_bytes};
use crate::error::PairingError;
use crate::limit::{LimitConfig, Limiter};
use crate::store::DeviceStore;
use crate::token::{DeviceToken, TokenHash, hex};

/// The limiter key all pairing failures count against: codes are guessed across
/// pairings, so the budget is shared.
const LIMIT_KEY: &str = "pairing";

/// Pairing limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingConfig {
    /// How long a code may be claimed after it is shown.
    pub code_ttl: Millis,
    /// How long the owner has to confirm, and the phone to finish, after the claim.
    pub confirm_ttl: Millis,
    /// Pairings open at once (offered, claimed or confirmed).
    pub max_open: usize,
    /// Lockout after wrong codes or claim secrets.
    pub limits: LimitConfig,
}

impl Default for PairingConfig {
    fn default() -> Self {
        Self {
            code_ttl: 5 * MINUTE,
            confirm_ttl: 5 * MINUTE,
            max_open: 4,
            limits: LimitConfig {
                max_failures: 5,
                lockout: 15 * MINUTE,
                ..LimitConfig::default()
            },
        }
    }
}

/// A pairing's id: not secret (the window shows it, the phone polls with it); finishing
/// also needs the claim secret.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PairingId(String);

impl PairingId {
    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// An id received from a client.
    pub fn from_wire(s: &str) -> Self {
        Self(s.to_owned())
    }
}

impl fmt::Display for PairingId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a pairing is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingState {
    /// The QR is shown; nobody claimed the code yet.
    Offered,
    /// A phone claimed the code; the owner has to confirm on the machine.
    AwaitingConfirmation {
        /// The name the phone gave.
        device_name: String,
        /// The fingerprint of the phone's key.
        key_fingerprint: String,
        /// The two digits both screens show.
        check_code: String,
    },
    /// The owner confirmed; the phone may collect its token.
    Confirmed,
    /// The phone has its token.
    Completed {
        /// The new device.
        device: DeviceId,
    },
    /// The owner refused or cancelled.
    Refused,
    /// Time ran out.
    Expired,
}

impl PairingState {
    fn name(&self) -> &'static str {
        match self {
            Self::Offered => "offered",
            Self::AwaitingConfirmation { .. } => "awaiting_confirmation",
            Self::Confirmed => "confirmed",
            Self::Completed { .. } => "completed",
            Self::Refused => "refused",
            Self::Expired => "expired",
        }
    }

    fn is_open(&self) -> bool {
        matches!(
            self,
            Self::Offered | Self::AwaitingConfirmation { .. } | Self::Confirmed
        )
    }
}

/// A fresh pairing for the QR. `Debug` hides the code.
#[derive(Clone)]
pub struct PairingOffer {
    /// The pairing.
    pub id: PairingId,
    /// The one-time code (32 hex digits). It goes into the QR only.
    pub code: String,
    /// When the code stops being accepted.
    pub expires_at: Millis,
}

impl fmt::Debug for PairingOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingOffer")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// What the phone gets for a good code. `Debug` hides the claim secret.
#[derive(Clone)]
pub struct PairingClaim {
    /// The pairing, to poll and finish with.
    pub id: PairingId,
    /// The secret only this phone holds; `finish` needs it.
    pub claim_secret: String,
    /// The two digits to show; the machine shows the same.
    pub check_code: String,
    /// When the owner's confirmation and the finish must be done by.
    pub expires_at: Millis,
}

impl fmt::Debug for PairingClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingClaim")
            .field("id", &self.id)
            .field("check_code", &self.check_code)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// A pairing waiting for the owner, as the window lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPairing {
    /// The pairing.
    pub id: PairingId,
    /// Where it is.
    pub state: PairingState,
    /// When it runs out.
    pub expires_at: Millis,
}

struct Record {
    id: PairingId,
    code_hash: TokenHash,
    claim_hash: Option<TokenHash>,
    device_name: String,
    device_key: Option<DeviceKey>,
    scopes: Scopes,
    state: PairingState,
    expires_at: Millis,
}

/// The two digits both screens show: the first two bytes of
/// `SHA-256("skiff-pair-check-v1" 0x00 code 0x00 key)`, modulo 100, zero-padded. The
/// pairing page computes the same with Web Crypto.
pub fn check_code(code: &str, key: &DeviceKey) -> String {
    let mut h = Sha256::new();
    h.update(b"skiff-pair-check-v1\0");
    h.update(code.as_bytes());
    h.update(b"\0");
    h.update(key.as_bytes());
    let d = h.finalize();
    format!("{:02}", u16::from_be_bytes([d[0], d[1]]) % 100)
}

/// Open pairings.
pub struct Pairings {
    config: PairingConfig,
    clock: Arc<dyn Clock>,
    entropy: Arc<dyn Entropy>,
    audit: Arc<dyn AuditLog>,
    limiter: Limiter,
    records: Mutex<Vec<Record>>,
}

impl Pairings {
    /// No pairings yet.
    pub fn new(
        config: PairingConfig,
        clock: Arc<dyn Clock>,
        entropy: Arc<dyn Entropy>,
        audit: Arc<dyn AuditLog>,
    ) -> Self {
        Self {
            config,
            limiter: Limiter::new(config.limits),
            clock,
            entropy,
            audit,
            records: Mutex::new(Vec::new()),
        }
    }

    /// Start a pairing: a one-time code for the QR. Called from the window ("Add device").
    pub fn offer(&self) -> Result<PairingOffer, PairingError> {
        let now = self.clock.now();
        let mut records = self.lock();
        Self::expire(&mut records, now);
        // Closed pairings are kept only until the next offer; the phone has polled by then.
        records.retain(|r| r.state.is_open());
        if records.len() >= self.config.max_open {
            return Err(PairingError::TooMany);
        }
        let id: [u8; 16] = random_bytes(self.entropy.as_ref())?;
        let code: [u8; 16] = random_bytes(self.entropy.as_ref())?;
        let offer = PairingOffer {
            id: PairingId(hex(&id)),
            code: hex(&code),
            expires_at: now.saturating_add(self.config.code_ttl),
        };
        records.push(Record {
            id: offer.id.clone(),
            code_hash: TokenHash::of(&offer.code),
            claim_hash: None,
            device_name: String::new(),
            device_key: None,
            scopes: Scopes::none(),
            state: PairingState::Offered,
            expires_at: offer.expires_at,
        });
        Ok(offer)
    }

    /// The phone presents the code from the QR, its name and its public key (hex). A good
    /// code is used up here, whatever happens next.
    pub fn claim(
        &self,
        code: &str,
        device_name: &str,
        device_key_hex: &str,
    ) -> Result<PairingClaim, PairingError> {
        let now = self.clock.now();
        self.limiter
            .check_lock(LIMIT_KEY, now)
            .map_err(|until| PairingError::Locked { until })?;
        let name = clean_name(device_name).ok_or(PairingError::Invalid("device name"))?;
        let key = DeviceKey::from_hex(device_key_hex).ok_or(PairingError::Invalid("device key"))?;

        let mut records = self.lock();
        // Compare against every offered code, without stopping at a match, so the time
        // taken does not say which one (if any) matched.
        let mut found = None;
        for (i, r) in records.iter().enumerate() {
            let hit = r.code_hash.matches(code);
            if hit && matches!(r.state, PairingState::Offered) {
                found = Some(i);
            }
        }
        let Some(i) = found else {
            drop(records);
            self.fail(now);
            return Err(PairingError::UnknownCode);
        };
        let record = &mut records[i];
        if now >= record.expires_at {
            record.state = PairingState::Expired;
            return Err(PairingError::Expired);
        }
        let secret: [u8; 32] = random_bytes(self.entropy.as_ref())?;
        let claim_secret = hex(&secret);
        let check = check_code(code, &key);
        record.claim_hash = Some(TokenHash::of(&claim_secret));
        record.state = PairingState::AwaitingConfirmation {
            device_name: name.clone(),
            key_fingerprint: key.fingerprint(),
            check_code: check.clone(),
        };
        record.device_name = name;
        record.device_key = Some(key);
        record.expires_at = now.saturating_add(self.config.confirm_ttl);
        let claim = PairingClaim {
            id: record.id.clone(),
            claim_secret,
            check_code: check,
            expires_at: record.expires_at,
        };
        drop(records);
        self.limiter.record_success(LIMIT_KEY);
        self.journal(now, AuditAction::PairingClaimed, AuditOutcome::Allowed);
        Ok(claim)
    }

    /// The owner pressed "Allow" on the machine, with the scopes chosen there.
    pub fn confirm(&self, id: &PairingId, scopes: Scopes) -> Result<(), PairingError> {
        let now = self.clock.now();
        self.with_open(id, now, |r| match r.state {
            PairingState::AwaitingConfirmation { .. } => {
                r.state = PairingState::Confirmed;
                r.scopes = scopes;
                Ok(())
            }
            ref other => Err(PairingError::WrongState {
                state: other.name(),
                expected: "awaiting_confirmation",
            }),
        })?;
        self.journal(now, AuditAction::PairingConfirmed, AuditOutcome::Allowed);
        Ok(())
    }

    /// The owner refused the phone, or cancelled the QR before anyone claimed it.
    pub fn refuse(&self, id: &PairingId) -> Result<(), PairingError> {
        let now = self.clock.now();
        self.with_open(id, now, |r| {
            r.state = PairingState::Refused;
            Ok(())
        })?;
        self.journal(now, AuditAction::PairingRefused, AuditOutcome::Allowed);
        Ok(())
    }

    /// The phone collects its token. Works once, and only after [`Self::confirm`].
    pub fn finish(
        &self,
        id: &PairingId,
        claim_secret: &str,
        store: &dyn DeviceStore,
    ) -> Result<(Device, DeviceToken), PairingError> {
        let now = self.clock.now();
        self.limiter
            .check_lock(LIMIT_KEY, now)
            .map_err(|until| PairingError::Locked { until })?;
        let mut records = self.lock();
        Self::expire(&mut records, now);
        let Some(record) = records.iter_mut().find(|r| &r.id == id) else {
            return Err(PairingError::UnknownPairing);
        };
        let secret_ok = record
            .claim_hash
            .as_ref()
            .is_some_and(|h| h.matches(claim_secret));
        if !secret_ok {
            drop(records);
            self.fail(now);
            return Err(PairingError::BadClaimSecret);
        }
        match record.state {
            PairingState::Confirmed => {}
            PairingState::Refused => return Err(PairingError::Refused),
            PairingState::Expired => return Err(PairingError::Expired),
            ref other => {
                return Err(PairingError::WrongState {
                    state: other.name(),
                    expected: "confirmed",
                });
            }
        }
        let key = record
            .device_key
            .clone()
            .ok_or(PairingError::Invalid("device key"))?;
        let token = DeviceToken::generate(self.entropy.as_ref())?;
        let device = Device {
            id: DeviceId::generate(self.entropy.as_ref())?,
            name: record.device_name.clone(),
            key,
            token_hash: token.hash(),
            scopes: record.scopes.clone(),
            created_at: now,
            last_seen_at: now,
            revoked_at: None,
        };
        store.insert(device.clone())?;
        record.state = PairingState::Completed {
            device: device.id.clone(),
        };
        drop(records);
        self.audit.append(AuditEntry {
            at: now,
            device: Some(device.id.clone()),
            action: AuditAction::Paired,
            outcome: AuditOutcome::Allowed,
        });
        Ok((device, token))
    }

    /// Where a pairing is, for the phone polling while the owner decides. `None` for an
    /// unknown id or a wrong claim secret (which counts as a failure).
    pub fn status(&self, id: &PairingId, claim_secret: &str) -> Option<PairingState> {
        let now = self.clock.now();
        let mut records = self.lock();
        Self::expire(&mut records, now);
        let record = records.iter().find(|r| &r.id == id)?;
        if record
            .claim_hash
            .as_ref()
            .is_some_and(|h| h.matches(claim_secret))
        {
            return Some(record.state.clone());
        }
        drop(records);
        self.fail(now);
        None
    }

    /// Open pairings, for the window.
    pub fn open(&self) -> Vec<PendingPairing> {
        let now = self.clock.now();
        let mut records = self.lock();
        Self::expire(&mut records, now);
        records
            .iter()
            .filter(|r| r.state.is_open())
            .map(|r| PendingPairing {
                id: r.id.clone(),
                state: r.state.clone(),
                expires_at: r.expires_at,
            })
            .collect()
    }

    fn with_open(
        &self,
        id: &PairingId,
        now: Millis,
        f: impl FnOnce(&mut Record) -> Result<(), PairingError>,
    ) -> Result<(), PairingError> {
        let mut records = self.lock();
        Self::expire(&mut records, now);
        let record = records
            .iter_mut()
            .find(|r| &r.id == id)
            .ok_or(PairingError::UnknownPairing)?;
        match record.state {
            PairingState::Expired => Err(PairingError::Expired),
            PairingState::Refused => Err(PairingError::Refused),
            PairingState::Completed { .. } => Err(PairingError::WrongState {
                state: "completed",
                expected: "an open pairing",
            }),
            _ => f(record),
        }
    }

    fn expire(records: &mut [Record], now: Millis) {
        for r in records.iter_mut() {
            if r.state.is_open() && now >= r.expires_at {
                r.state = PairingState::Expired;
            }
        }
    }

    fn fail(&self, now: Millis) {
        self.limiter.record_failure(LIMIT_KEY, now);
        self.journal(
            now,
            AuditAction::PairingClaimed,
            AuditOutcome::Refused {
                reason: "bad_code".into(),
            },
        );
    }

    fn journal(&self, at: Millis, action: AuditAction, outcome: AuditOutcome) {
        self.audit.append(AuditEntry {
            at,
            device: None,
            action,
            outcome,
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Record>> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

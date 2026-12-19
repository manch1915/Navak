//! The security core of remote access: what a phone (or a second machine) may do once it
//! reaches the engine through a VPN or a tunnel.
//!
//! The remote gate has no network or storage of its own. The listener, the
//! WebSocket transport and the database plug in through traits ([`DeviceStore`],
//! [`AuditLog`], [`ConnectionPort`], [`OutboxRisks`], [`Clock`], [`Entropy`]); see
//! `WIRING.md`.
//!
//! - [`device`]: a paired device: id, name, its public key, the hash of its token, scopes,
//!   last use and revocation.
//! - [`token`]: device tokens (256 bits from the OS generator), kept only as SHA-256 and
//!   compared in constant time.
//! - [`pairing`]: QR pairing as a state machine. A one-time code that expires; the phone
//!   claims it with its key and sees a two-digit check code; nothing is issued until the
//!   owner confirms on the machine.
//! - [`qr`]: the link a QR carries and the QR modules for the window to draw.
//! - [`policy`]: the allow-list of engine methods for remote clients, as data. A method
//!   not on it is refused before its parameters are read.
//! - [`limit`]: request rate limits and a lockout after repeated failures.
//! - [`audit`]: the per-device journal of actions, without message contents.
//! - [`risk`]: the risk of an outbox entry and the port the engine answers it through;
//!   a high-risk entry can only be rejected from a remote device.
//! - [`gate`]: the pieces together: authenticate a token, authorize a call, revoke.
//! - [`sync`]: last-writer-wins merge of settings between paired engines, with hybrid
//!   logical clocks, secrets excluded and an owner machine for each schedule.

pub mod audit;
pub mod clock;
pub mod device;
pub mod entropy;
pub mod error;
pub mod gate;
pub mod limit;
pub mod pairing;
pub mod policy;
pub mod port;
pub mod push;
pub mod qr;
pub mod risk;
pub mod store;
pub mod sync;
pub mod theme;
pub mod theme_peer;
pub mod token;

pub use audit::{AuditAction, AuditEntry, AuditLog, AuditOutcome, MemoryAuditLog};
pub use clock::{Clock, ManualClock, Millis, SystemClock};
pub use device::{Device, DeviceId, DeviceKey, Scope, Scopes};
pub use entropy::{Entropy, OsEntropy};
pub use error::{AuthError, EntropyError, Forbidden, PairingError, StoreError};
pub use gate::{GateConfig, PermissionStep, RemoteCaller, RemoteGate};
pub use limit::{LimitConfig, Limiter};
pub use pairing::{
    PairingClaim, PairingConfig, PairingId, PairingOffer, PairingState, Pairings, PendingPairing,
    check_code,
};
pub use policy::{MethodRule, ParamCheck, REMOTE_METHODS, authorize, authorize_with, rule_for};
pub use port::{ConnectionPort, NoConnections, SocketConnections, SocketRegistration};
pub use qr::{LinkError, PairingLink, QrMatrix};
pub use risk::{MemoryOutboxRisks, OutboxRisks, Risk, UnknownOutboxRisks};
pub use store::{DeviceStore, MemoryDeviceStore};
pub use sync::{MachineId, MergeReport, Replica, Stamp, SyncEntry, SyncError, is_syncable};
pub use token::{DeviceToken, TokenHash};

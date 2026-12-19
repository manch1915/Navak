//! Custom model providers: the network side and the stored key.
//!
//! - [`address`]: which API addresses are accepted and how they are normalized, plus the
//!   origin (`scheme://host:port`) a key is bound to.
//! - [`key`]: the provider key in the platform credential store, stored together with the
//!   origin it was entered for and handed out only for that origin.
//! - [`net`]: a one-token connection check and reading the provider's model list, without
//!   following redirects and with a bounded response size and time.
//! - [`relay`]: a local relay on `127.0.0.1` that a CLI reaches with a token of its own, so the
//!   provider key stays in this process.
//!
//! No value of a key is ever part of an error, a `Debug` or `Display` output or a returned
//! type other than [`Secret`] (inside a [`BoundKey`]). Response bodies and URLs are not
//! returned in errors either.

pub mod address;
pub mod key;
pub mod net;
pub mod relay;

pub use address::{AddressError, AddressPolicy, ApiUrl, Origin};
pub use key::{
    BoundKey, DEFAULT_PREFIX, KeyError, ProviderKeys, SECRET_PREFIX_ENV, validate_provider_id,
};
#[cfg(target_os = "linux")]
pub use navak_credentials::Secret;
#[cfg(windows)]
pub use navak_win::credential::Secret;
pub use net::{
    CheckError, CheckOutcome, CheckReport, Endpoint, ModelsError, NetClient, NetError, RemoteModel,
    RemoteModels, TranscriptionError, valid_model_id,
};
pub use relay::{LeaseRequest, LeaseStats, Relay, RelayConfig, RelayError, RelayGrant, RelayLease};

use serde::{Deserialize, Serialize};

/// Which wire API a provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compat {
    /// Anthropic Messages (`POST /v1/messages`), used through `claude`.
    Anthropic,
    /// OpenAI Responses (`POST /responses`), used through `codex`.
    OpenAiResponses,
}

/// How the key is sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthHeader {
    /// `Authorization: Bearer <key>`.
    #[default]
    Bearer,
    /// `x-api-key: <key>`; only meaningful for [`Compat::Anthropic`].
    XApiKey,
}

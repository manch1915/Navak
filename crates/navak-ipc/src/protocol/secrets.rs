//! What the window needs to mask the secret values the engine knows without receiving
//! them (protocol 1.36).
//!
//! The engine holds the values (MCP secrets, provider keys, values the gateway read for
//! a server) and sends keyed fingerprints of them instead: see `navak_redact::Fingerprints`.
//! This crate does not depend on `navak-redact` (the hook client links it and stays
//! small), so the fingerprints travel as opaque JSON that the window reads back into
//! `navak_redact::Fingerprints`.

use serde::{Deserialize, Serialize};

/// The engine's masking state for the window: event `secrets.fingerprints`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnownFingerprints {
    /// `[redact] feed_rules` of the engine's settings: whether the window masks the feed
    /// by the rules too. Known values are masked either way.
    pub feed_rules: bool,
    /// `navak_redact::Fingerprints` as `serde` writes it: `salt` (32 bytes, new for each
    /// run of the engine) and `entries[] {probe, len, tag, kind}`, per form an 8-bit probe
    /// and a 128-bit tag of the whole form. Never a value or a function of part of one.
    pub fingerprints: FingerprintData,
}

/// Serialized `navak_redact::Fingerprints`, kept opaque here. [`std::fmt::Debug`] shows
/// neither the salt nor the tags.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FingerprintData(pub serde_json::Value);

impl std::fmt::Debug for FingerprintData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let forms = self
            .0
            .get("entries")
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len);
        f.debug_struct("FingerprintData")
            .field("forms", &forms)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_should_show_the_count_and_not_the_salt() {
        let data = FingerprintData(serde_json::json!({
            "salt": [201, 202, 203],
            "anchor": 16,
            "entries": [{"probe": 7, "len": 20, "tag": [251, 252], "kind": 0}],
        }));
        let text = format!("{data:?}");
        assert!(text.contains("forms: 1"), "{text}");
        for leaked in ["201", "251", "salt", "tag"] {
            assert!(!text.contains(leaked), "{text}");
        }
    }
}

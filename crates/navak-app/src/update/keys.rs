//! The public keys an update must be signed with.
//!
//! They are compiled in, never read from a setting or the environment at run time:
//! otherwise editing a file would be enough to make the window accept any package.
//! The private halves live outside the repository (see `docs/RELEASING.md`). Updates
//! still stay off until `[update] manifest_url` names where the manifest is published.
//!
//! A build with the `update-test-key` feature (the installer's smoke test, never
//! `just dist`) trusts one throwaway key, taken at build time from
//! `NAVAK_UPDATE_TEST_PUBKEY`, instead.

use navak_update::{TrustedKey, TrustedKeys};

/// The release keys, as the base64 line of `minisign.pub`: the primary one first, then
/// the backup one.
#[cfg_attr(
    feature = "update-test-key",
    allow(dead_code, reason = "the smoke-test build trusts its test key instead")
)]
const RELEASE_KEYS: &[&str] = &[
    // Primary, key id 7F45A63AD836BA8E.
    "RWSOujbYOqZFf4oF8PIyw1oOXwrPrXNh3tWRn6Z2bxewMJiS7hjJlo3x",
    // Backup, key id 5C56EC7D4F7E7A97. Kept offline, never given to the build server.
    "RWSXen5PfexWXDw1O0QGyW3BdmdU3lzIRleHka1s9whVYy0ciu+1/AR7",
];

/// The throwaway key of the smoke test.
#[cfg(feature = "update-test-key")]
const TEST_KEY: &str = env!(
    "NAVAK_UPDATE_TEST_PUBKEY",
    "the update-test-key feature needs NAVAK_UPDATE_TEST_PUBKEY at build time"
);

/// Whether this build lets updates come over plain HTTP from the loopback address.
pub const ALLOW_LOOPBACK_HTTP: bool = cfg!(feature = "update-test-key");

/// The keys this build trusts; `None` while it trusts none.
pub fn trusted_keys() -> Option<TrustedKeys> {
    #[cfg(feature = "update-test-key")]
    let lines: &[&str] = &[TEST_KEY];
    #[cfg(not(feature = "update-test-key"))]
    let lines: &[&str] = RELEASE_KEYS;
    keys_from(lines)
}

/// Keys from base64 lines: the first is the primary one, the second the backup. A line
/// that is not a key is skipped (and logged); with no valid key there is none.
pub fn keys_from(lines: &[&str]) -> Option<TrustedKeys> {
    let mut keys = lines
        .iter()
        .filter_map(|line| match TrustedKey::from_base64(line) {
            Ok(key) => Some(key),
            Err(error) => {
                tracing::error!(%error, "a compiled-in update key is not valid");
                None
            }
        });
    let primary = keys.next()?;
    Some(TrustedKeys {
        primary,
        backup: keys.next(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_build_trusts_a_primary_and_a_backup_release_key() {
        let keys = keys_from(RELEASE_KEYS).expect("the release keys parse");
        assert!(keys.backup.is_some());
        assert_ne!(RELEASE_KEYS[0], RELEASE_KEYS[1]);
    }

    #[test]
    fn keys_come_from_lines_in_order() {
        let a = navak_update::testing::TestKey::generate().unwrap();
        let b = navak_update::testing::TestKey::generate().unwrap();
        let (a_line, b_line) = (a.public_base64(), b.public_base64());
        let keys = keys_from(&[a_line.as_str(), "not a key", b_line.as_str()]).unwrap();
        assert_eq!(keys.primary, a.trusted().unwrap());
        assert_eq!(keys.backup, Some(b.trusted().unwrap()));
        assert!(keys_from(&["nope"]).is_none());
    }
}

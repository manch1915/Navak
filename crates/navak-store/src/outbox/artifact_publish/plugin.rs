use super::*;
use crate::{PhoneHistorySource, plugins::StoredPlugin};
use navak_core::{
    model::{SessionClass, Timestamp},
    outbox::{OUTBOX_PENDING_TTL_MS, OutboxState, TextSource},
};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

impl Db {
    /// Stage one signed installation's proposal for the selected live conversation.
    /// The input key is a canonical operation UUID. The returned operation commits
    /// while the caller holds the publisher, process and registered-owner guards.
    /// Dropping it rolls back both the pending card and its pinned WebDAV target.
    ///
    /// # Errors
    /// Refuses changed authority, a spent operation, a different target, or an invalid card.
    pub fn prepare_plugin_artifact_publication<'db>(
        &'db mut self,
        new: &NewOutboxEntry,
        publication: &ArtifactPublication,
        package: &str,
        expected: &StoredPlugin,
        selected: &PhoneHistorySource,
    ) -> Result<impl FnOnce() -> Result<(OutboxEntry, bool)> + use<'db>> {
        self.prepare_plugin_publication_with_clock(
            new,
            publication,
            package,
            expected,
            selected,
            crate::db::now_ms,
        )
    }

    pub(super) fn prepare_plugin_publication_with_clock<'db, C: FnOnce() -> Timestamp + 'db>(
        &'db mut self,
        new: &NewOutboxEntry,
        publication: &ArtifactPublication,
        package: &str,
        expected: &StoredPlugin,
        selected: &PhoneHistorySource,
        now: C,
    ) -> Result<impl FnOnce() -> Result<(OutboxEntry, bool)> + use<'db, C>> {
        if !Uuid::parse_str(&new.idempotency_key)
            .is_ok_and(|u| u.to_string() == new.idempotency_key)
            || new.class != ARTIFACT_PUBLISH_CLASS
            || new.recipient != publication.url
            || new.source != TextSource::AgentFile
            || new.cwd.is_some()
            || new.translation.is_some()
            || new.session_id != selected.id
            || selected.class != SessionClass::Interactive
        {
            return Err(Error::PluginSendDenied);
        }
        publication.check()?;
        // The installation revision qualifies one receipt. The prefix survives a
        // reinstall so that a spent operation cannot create another review.
        let mut key = Sha256::new();
        for field in [
            package,
            selected.id.as_str(),
            ARTIFACT_PUBLISH_CLASS,
            &new.idempotency_key,
        ] {
            key.update((field.len() as u64).to_be_bytes());
            key.update(field.as_bytes());
        }
        let prefix = format!("plugin-artifact:{:x}:", key.finalize());
        let mut card = new.clone();
        card.idempotency_key = format!("{prefix}{}", expected.revision);
        card.check().map_err(Error::OutboxInvalid)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !crate::plugins::is_current(&tx, package, expected)? {
            return Err(Error::PluginSendDenied);
        }
        match Db::read_phone_history_source(&tx, &selected.id) {
            Ok(current) if current == *selected => {}
            Ok(_) | Err(Error::SessionNotFound(_)) => return Err(Error::PluginSendDenied),
            Err(error) => return Err(error),
        }
        let reused: bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM outbox WHERE idempotency_key GLOB ?1 AND idempotency_key<>?2)",
            params![format!("{prefix}*"),card.idempotency_key],|r|r.get(0))?;
        if reused {
            return Err(Error::OutboxKeyReused);
        }
        let (entry, created) = Self::hold_publication_in(&tx, &card, publication)?;
        if entry.state != OutboxState::Pending || entry.revision != 0 || entry.edited {
            return Err(Error::OutboxKeyReused);
        }
        Ok(move || {
            // Match expire_outbox's strict created_at < before. Sample after the
            // caller acquires its final guards, including for an idempotent replay.
            if entry.created_at < now().saturating_sub(OUTBOX_PENDING_TTL_MS) {
                return Err(Error::OutboxKeyReused);
            }
            tx.commit()?;
            Ok((entry, created))
        })
    }
}

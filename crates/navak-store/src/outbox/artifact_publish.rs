//! A publication card seals one immutable artifact version and a WebDAV PUT destination.
use navak_core::outbox::{NewOutboxEntry, OutboxEntry};
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

use crate::{Db, Error, Result};

pub use navak_core::outbox::ARTIFACT_PUBLISH_CLASS;

/// The exact body, recipient, public link and credential revision presented for approval.
/// The engine supplies canonical URLs; a credential value is never part of this record.
#[derive(Clone, PartialEq, Eq)]
pub struct ArtifactPublication {
    /// Stable artifact library ID.
    pub artifact_id: String,
    /// Exact stored version, starting at one.
    pub version: u32,
    /// Number of bytes to PUT.
    pub size: u64,
    /// SHA-256 of those bytes.
    pub sha256: [u8; 32],
    /// The canonical upload address displayed as the card's recipient.
    pub url: String,
    /// The public link to display after success.
    pub public_url: String,
    /// Revision of the configured destination and its credential when the card was prepared.
    pub credential_version: u64,
}

impl std::fmt::Debug for ArtifactPublication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtifactPublication")
            .field("version", &self.version)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl ArtifactPublication {
    fn check(&self) -> Result<()> {
        let valid_id = self.artifact_id.strip_prefix("art-").is_some_and(|hex| {
            hex.len() == 16
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
        if !valid_id
            || self.version == 0
            || self.size > 2 * 1024 * 1024
            || !card_url(&self.url)
            || !card_url(&self.public_url)
        {
            return Err(Error::ArtifactPublicationMismatch);
        }
        Ok(())
    }
}

// The engine validates origin and transport. Keep credentials, queries and fragments
// out of card storage even if a caller accidentally passes a non-canonical address.
fn card_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    let authority = rest.and_then(|s| s.split('/').next());
    url.len() <= 2048
        && !url.contains(['?', '#', '\\'])
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && authority.is_some_and(|a| !a.is_empty() && !a.contains('@'))
}

pub(super) fn has_target(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM outbox_artifact_publications p JOIN outbox e
        ON p.entry_seq=e.seq WHERE e.id=?1)",
        [id],
        |row| row.get(0),
    )?)
}

fn target(db: &Connection, id: &str, sending: bool) -> Result<Option<ArtifactPublication>> {
    let sealed = db
        .query_row(
            "SELECT p.artifact_id,p.version,p.size,p.sha256,p.url,p.public_url,p.credential_version
        FROM outbox_artifact_publications p JOIN outbox e ON e.seq=p.entry_seq
        WHERE e.id=?1 AND e.class=?2 AND e.recipient=p.url AND e.edited=0 AND e.revision=p.revision
        AND e.shell IS NULL AND e.mcp_server IS NULL
        AND (NOT ?3 OR (e.state='sending' AND (
            SELECT l.actor='owner' AND l.telegram_user_id IS NULL AND l.to_state='approved'
                AND ((l.step='approve' AND l.from_state='pending')
                  OR (l.step='retry' AND l.from_state='failed'))
            FROM outbox_log l
            WHERE l.entry_seq=e.seq AND l.step IN ('approve','retry','reject','expire')
            ORDER BY l.id DESC LIMIT 1)))",
            params![id, ARTIFACT_PUBLISH_CLASS, sending],
            |row| {
                Ok(ArtifactPublication {
                    artifact_id: row.get(0)?,
                    version: row.get(1)?,
                    size: u64::from(row.get::<_, u32>(2)?),
                    sha256: row.get(3)?,
                    url: row.get(4)?,
                    public_url: row.get(5)?,
                    credential_version: u64::from_be_bytes(row.get(6)?),
                })
            },
        )
        .optional()?;
    if let Some(publication) = &sealed {
        publication.check()?;
    }
    Ok(sealed)
}

impl Db {
    /// Creates a pending review and its publication in one transaction. A repeated key
    /// returns the original entry only for the same review and exact target.
    ///
    /// # Errors
    /// Returns a validation error, a reused-key conflict, or a database error.
    pub fn enqueue_artifact_publication(
        &mut self,
        new: &NewOutboxEntry,
        publication: &ArtifactPublication,
    ) -> Result<(OutboxEntry, bool)> {
        new.check().map_err(Error::OutboxInvalid)?;
        publication.check()?;
        if new.class != ARTIFACT_PUBLISH_CLASS || new.recipient != publication.url {
            return Err(Error::ArtifactPublicationMismatch);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let entry = Self::hold_publication_in(&tx, new, publication)?;
        tx.commit()?;
        Ok(entry)
    }

    fn hold_publication_in(
        tx: &rusqlite::Transaction<'_>,
        new: &NewOutboxEntry,
        publication: &ArtifactPublication,
    ) -> Result<(OutboxEntry, bool)> {
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND archived=0)",
            [new.session_id.as_str()],
            |row| row.get(0),
        )?;
        if !active {
            return Err(Error::ArtifactPublicationMismatch);
        }
        let (entry, created) = Self::enqueue_in(tx, new, None)?;
        if created {
            let size =
                u32::try_from(publication.size).map_err(|_| Error::ArtifactPublicationMismatch)?;
            tx.execute("INSERT INTO outbox_artifact_publications
                (entry_seq,artifact_id,version,size,sha256,url,public_url,credential_version,revision)
                SELECT seq,?2,?3,?4,?5,?6,?7,?8,revision FROM outbox WHERE id=?1",
                params![entry.id, publication.artifact_id, publication.version, size,
                    publication.sha256, publication.url, publication.public_url, publication.credential_version.to_be_bytes()])?;
        } else if entry.edited
            || entry.recipient != new.recipient
            || target(tx, &entry.id, false)?.as_ref() != Some(publication)
        {
            return Err(Error::OutboxKeyReused);
        }
        Ok((entry, created))
    }

    /// Returns the pinned publication for an unedited card claimed after a desktop owner's approval or retry.
    /// A pending, rejected, finished or generic text-only card yields no publication.
    ///
    /// # Errors
    /// Returns a database error if the stored values cannot be read.
    pub fn artifact_publication(&self, id: &str) -> Result<Option<ArtifactPublication>> {
        target(&self.conn, id, true)
    }
}

#[cfg(test)]
mod tests;

mod plugin;

//! Durable desktop approvals for project preview commands. A generic outbox
//! entry, even one with the right class and text, has no launch authority.
use navak_core::model::SessionId;
use navak_core::outbox::{NewOutboxEntry, OUTBOX_PENDING_TTL_MS, OutboxEntry, TextSource};
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use sha2::{Digest as _, Sha256};

use crate::{Db, Error, Result};

/// Outbox class of a masked project launch review.
pub const PREVIEW_LAUNCH_CLASS: &str = "preview_launch";
/// Desktop-only consent to read masked lines from one specific server process.
pub use navak_core::outbox::PREVIEW_LOG_CLASS;
/// Maximum number of lines covered by a single local disclosure decision.
pub const PREVIEW_LOG_LINES: usize = 20;
/// Maximum byte length of a disclosed JSON text, including its browser-data envelope.
pub const PREVIEW_LOG_BYTES: usize = 16 * 1024;

/// Whether this card grants a local capability instead of sending an outbound action.
pub fn is_preview_permission(class: &str) -> bool {
    matches!(class, PREVIEW_LAUNCH_CLASS | PREVIEW_LOG_CLASS)
}

/// Three fixed-length digests. The display text is never used to identify a command.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PreviewTarget {
    root: [u8; 32],
    server: [u8; 32],
    fingerprint: [u8; 32],
    log: Option<(uuid::Uuid, bool)>,
}

impl std::fmt::Debug for PreviewTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewTarget").finish_non_exhaustive()
    }
}

fn digest(domain: &[u8], text: &str) -> [u8; 32] {
    let mut sha = Sha256::new();
    sha.update(domain);
    sha.update([0]);
    sha.update(text.as_bytes());
    sha.finalize().into()
}

impl PreviewTarget {
    /// Binds the digest of the reviewed launch configuration to the original server
    /// name and exact session cwd from which the configuration was read. Ambiguous
    /// aliases, differently cased paths and similarly masked names never share a grant.
    pub fn new(session_cwd: &str, server: &str, fingerprint: [u8; 32]) -> Self {
        Self {
            root: digest(b"skiff.preview.root.v1", session_cwd),
            server: digest(b"skiff.preview.server.v1", server),
            fingerprint,
            log: None,
        }
    }

    /// Explicit permission for one run and one error filter; a launch card cannot match it.
    pub fn for_agent_logs(mut self, run: uuid::Uuid, errors_only: bool) -> Self {
        let mut hash = Sha256::new();
        hash.update(b"skiff.preview.agent-logs.v1");
        hash.update(self.server);
        hash.update(run.as_bytes());
        hash.update((PREVIEW_LOG_LINES as u64).to_be_bytes());
        hash.update((PREVIEW_LOG_BYTES as u64).to_be_bytes());
        hash.update([u8::from(errors_only)]);
        self.server = hash.finalize().into();
        self.log = Some((run, errors_only));
        self
    }

    /// The process and the filter consented to by an owner, for re-rendering its card.
    pub fn log_scope(&self) -> Option<(uuid::Uuid, bool)> {
        self.log
    }

    /// Visible destination bound to the card's immutable digests.
    pub fn recipient(&self) -> String {
        self.log.map_or_else(
            || "localhost".to_owned(),
            |(run, errors)| {
                format!(
                    "localhost/logs/{run}/{}",
                    if errors { "errors" } else { "all" }
                )
            },
        )
    }

    fn class(&self) -> &'static str {
        if self.log.is_some() {
            PREVIEW_LOG_CLASS
        } else {
            PREVIEW_LAUNCH_CLASS
        }
    }

    /// Digest of the exact reviewed command and launch options for supervisor reuse.
    pub fn fingerprint(&self) -> [u8; 32] {
        self.fingerprint
    }
}

struct Scope {
    project: i64,
    cwd: String,
}

/// Take the project and cwd from the selected live row within the caller's snapshot.
fn scope(conn: &Connection, session: &SessionId, target: &PreviewTarget) -> Result<Option<Scope>> {
    let row = conn
        .query_row(
            "SELECT project_id,cwd FROM sessions WHERE id=?1 AND archived=0 AND cwd<>''",
            [session.as_str()],
            |r| {
                Ok(Scope {
                    project: r.get(0)?,
                    cwd: r.get(1)?,
                })
            },
        )
        .optional()?;
    Ok(row.filter(|s| digest(b"skiff.preview.root.v1", &s.cwd) == target.root))
}

// An approval must still be the latest decision on this card. Replays of an engine
// send, a retry and a Telegram press cannot stand in for that original desktop review.
const VERIFIED_CARD: &str = "
    FROM preview_launch_cards p
    JOIN outbox e ON e.seq=p.entry_seq AND e.session_id=p.session_id
    JOIN sessions origin ON origin.id=p.session_id AND origin.project_id=p.project_id
    JOIN outbox_log a ON a.id=(SELECT l.id FROM outbox_log l WHERE l.entry_seq=p.entry_seq
        AND l.step IN ('approve','retry','reject','expire') ORDER BY l.id DESC LIMIT 1)
    WHERE p.project_id=?1 AND p.root_hash=?2 AND p.server_hash=?3 AND p.fingerprint=?4
        AND origin.archived=0 AND origin.cwd=?5 AND e.class=?6 AND e.source='agent_file'
        AND p.revoked=0 AND e.edited=0 AND p.revision=e.revision
        AND e.state='approved'
        AND a.actor='owner' AND a.telegram_user_id IS NULL AND a.step='approve'
        AND a.from_state='pending' AND a.to_state='approved'
        AND a.at>=e.created_at AND a.at-e.created_at<=?7";

impl Db {
    /// Creates the masked card and its immutable target in one write transaction.
    /// A duplicate key can only return the same already-pinned, unedited card.
    /// The caller supplies masked recipient/body and an idempotency key for this review.
    ///
    /// # Errors
    /// Returns an outbox validation, project mismatch, competing key or database error.
    pub fn enqueue_preview_card(
        &mut self,
        new: &NewOutboxEntry,
        target: &PreviewTarget,
    ) -> Result<(OutboxEntry, bool)> {
        if new.class != target.class()
            || (target.log.is_some() && new.recipient != target.recipient())
            || new.source != TextSource::AgentFile
            || new.cwd.is_some()
        {
            return Err(Error::PreviewCardMismatch);
        }
        new.check().map_err(Error::OutboxInvalid)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let scope = scope(&tx, &new.session_id, target)?.ok_or(Error::PreviewCardMismatch)?;
        let (entry, created) = Self::enqueue_in(&tx, new, None)?;
        if created {
            tx.execute(
                "INSERT INTO preview_launch_cards
                (entry_seq,session_id,project_id,root_hash,server_hash,fingerprint,revision)
                SELECT seq,session_id,?2,?3,?4,?5,revision FROM outbox WHERE id=?1",
                params![
                    entry.id,
                    scope.project,
                    &target.root[..],
                    &target.server[..],
                    &target.fingerprint[..]
                ],
            )?;
        } else {
            let matches: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM preview_launch_cards p
                JOIN outbox e ON e.seq=p.entry_seq WHERE e.id=?1 AND p.project_id=?2
                AND p.root_hash=?3 AND p.server_hash=?4 AND p.fingerprint=?5
                AND p.session_id=e.session_id AND p.revision=e.revision AND p.revoked=0)",
                params![
                    entry.id,
                    scope.project,
                    &target.root[..],
                    &target.server[..],
                    &target.fingerprint[..]
                ],
                |r| r.get(0),
            )?;
            if !matches || entry.edited || entry.recipient != new.recipient {
                return Err(Error::OutboxKeyReused);
            }
        }
        tx.commit()?;
        Ok((entry, created))
    }

    /// Returns the immutable preview target and original session's project directory before
    /// desktop review. Ordinary outbox classes return None.
    ///
    /// # Errors
    /// A missing entry, an invalidated preview pin or a database error.
    pub fn preview_review_target(
        &self,
        id: &str,
    ) -> Result<Option<(SessionId, String, PreviewTarget)>> {
        let mut query = self.conn.prepare_cached(
            "SELECT e.session_id,s.cwd,p.root_hash,p.server_hash,p.fingerprint,e.class,e.recipient FROM outbox e
             LEFT JOIN preview_launch_cards p ON p.entry_seq=e.seq AND p.session_id=e.session_id
                 AND p.revision=e.revision AND p.revoked=0
             LEFT JOIN sessions s ON s.id=p.session_id AND s.project_id=p.project_id AND s.archived=0
             WHERE e.id=?1 AND e.class IN (?2,?3)")?;
        let mut rows = query.query(params![id, PREVIEW_LAUNCH_CLASS, PREVIEW_LOG_CLASS])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let cwd: String = row
            .get::<_, Option<String>>(1)?
            .ok_or(Error::PreviewCardMismatch)?;
        let log = if row.get::<_, String>(5)? == PREVIEW_LOG_CLASS {
            let recipient: String = row.get(6)?;
            let (run, mode) = recipient
                .strip_prefix("localhost/logs/")
                .and_then(|v| v.split_once('/'))
                .ok_or(Error::PreviewCardMismatch)?;
            let id = uuid::Uuid::parse_str(run).map_err(|_| Error::PreviewCardMismatch)?;
            if id.to_string() != run {
                return Err(Error::PreviewCardMismatch);
            }
            let errors = match mode {
                "errors" => true,
                "all" => false,
                _ => return Err(Error::PreviewCardMismatch),
            };
            Some((id, errors))
        } else {
            None
        };
        let target = PreviewTarget {
            log,
            root: row.get(2)?,
            server: row.get(3)?,
            fingerprint: row.get(4)?,
        };
        if digest(b"skiff.preview.root.v1", &cwd) != target.root {
            return Err(Error::PreviewCardMismatch);
        }
        Ok(Some((SessionId(row.get(0)?), cwd, target)))
    }

    /// Records a decision made in the verified desktop window. The caller must
    /// authenticate that surface and reload the launch target before calling.
    /// The pending-to-approved transition, audit record and grant commit together.
    /// Checks the re-rendered review text inside the same transaction. None is a refusal.
    /// The returned step distinguishes a duplicate press from a newly sealed card.
    /// A generic owner decision (including a console decision) cannot be promoted.
    ///
    /// # Errors
    /// A competing operation id, an outbox validation error, or a database error.
    pub fn approve_preview_card_from_desktop(
        &mut self,
        session: &SessionId,
        card: (&str, u32),
        target: &PreviewTarget,
        expected_text: &str,
        operation: &str,
        at: i64,
    ) -> Result<Option<super::Stepped>> {
        let (id, revision) = card;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(scope) = scope(&tx, session, target)? else {
            return Ok(None);
        };
        let (_, entry) = super::read_entry(&tx, id)?;
        if entry.session_id != *session
            || entry.revision != revision
            || entry.edited
            || entry.class != target.class()
            || entry.source != TextSource::AgentFile
            || entry.recipient != target.recipient()
            || entry.text != expected_text
            || entry.translation.is_some()
            || entry.cwd.is_some()
            || entry.mcp.is_some()
            || entry.result.is_some()
            || entry.failure.is_some()
        {
            return Ok(None);
        }
        let pending: Option<i64> = tx
            .query_row(
                "SELECT p.entry_seq FROM preview_launch_cards p
            JOIN outbox e ON e.seq=p.entry_seq AND p.session_id=e.session_id
            WHERE p.project_id=?1 AND p.root_hash=?2 AND p.server_hash=?3 AND p.fingerprint=?4
              AND p.session_id=?5 AND e.id=?6 AND e.class=?7 AND e.source='agent_file'
              AND p.revision=?8 AND p.revision=e.revision AND e.edited=0
              AND p.revoked=0 AND p.approval_log_id IS NULL AND e.state='pending'
              AND ?9>=e.created_at AND ?9-e.created_at<=?10",
                params![
                    scope.project,
                    &target.root[..],
                    &target.server[..],
                    &target.fingerprint[..],
                    session.as_str(),
                    id,
                    target.class(),
                    revision,
                    at,
                    OUTBOX_PENDING_TTL_MS
                ],
                |r| r.get(0),
            )
            .optional()?;
        let Some(seq) = pending else {
            // Only a retry of the very same, still valid desktop press succeeds.
            let sql = format!(
                "SELECT EXISTS(SELECT 1 {VERIFIED_CARD} AND p.session_id=?8 AND e.id=?9
                AND p.revision=?10 AND p.approval_log_id=a.id AND a.operation_id=?11)"
            );
            let replay: bool = tx.prepare_cached(&sql)?.query_row(
                params![
                    scope.project,
                    &target.root[..],
                    &target.server[..],
                    &target.fingerprint[..],
                    scope.cwd,
                    target.class(),
                    OUTBOX_PENDING_TTL_MS,
                    session.as_str(),
                    id,
                    revision,
                    operation
                ],
                |r| r.get(0),
            )?;
            return Ok(replay.then_some(super::Stepped {
                entry,
                already_done: true,
            }));
        };
        let change = super::OutboxChange {
            id: id.to_owned(),
            step: navak_core::outbox::OutboxStep::Approve,
            actor: navak_core::outbox::OutboxActor::Owner,
            at,
            operation_id: Some(operation.to_owned()),
            expected_revision: Some(revision),
            failure: None,
            result: None,
        };
        let step = Self::step_in(&tx, &change, true, |_| Ok(()))?;
        if step.already_done {
            return Ok(None);
        }
        let sealed = tx.execute(
            "UPDATE preview_launch_cards AS p SET approval_log_id=a.id
            FROM outbox_log AS a WHERE p.entry_seq=?1 AND p.approval_log_id IS NULL
                AND a.entry_seq=p.entry_seq AND a.operation_id=?2 AND a.step='approve'
                AND a.actor='owner' AND a.telegram_user_id IS NULL
                AND a.from_state='pending' AND a.to_state='approved'",
            params![seq, operation],
        )?;
        if sealed != 1 {
            return Err(Error::PreviewCardMismatch);
        }
        tx.commit()?;
        Ok(Some(step))
    }

    /// Checks the current session, project, fingerprint and sealed decision together.
    /// Sessions with the same stored project and exact project root share the grant.
    ///
    /// # Errors
    /// A database error must be treated as a refusal.
    pub fn preview_approved(&self, session: &SessionId, target: &PreviewTarget) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let approved = Self::preview_approved_at(&tx, session, target)?;
        tx.commit()?;
        Ok(approved)
    }

    fn preview_approved_at(
        tx: &Connection,
        session: &SessionId,
        target: &PreviewTarget,
    ) -> Result<bool> {
        let Some(scope) = scope(tx, session, target)? else {
            return Ok(false);
        };
        let sql = format!(
            "SELECT EXISTS(SELECT 1 {VERIFIED_CARD} AND p.approval_log_id=a.id AND (?8 IS NULL OR p.session_id=?8))"
        );
        let approved = tx.prepare_cached(&sql)?.query_row(
            params![
                scope.project,
                &target.root[..],
                &target.server[..],
                &target.fingerprint[..],
                scope.cwd,
                target.class(),
                OUTBOX_PENDING_TTL_MS,
                target.log.map(|_| session.as_str())
            ],
            |r| r.get(0),
        )?;
        Ok(approved)
    }

    /// Run a synchronous local dispatch only while this live interactive session has
    /// every named permission. The write reservation orders owner revocation against
    /// the dispatch. The callback must not re-enter SQLite or wait for readiness.
    pub fn with_preview_permissions<T>(
        &mut self,
        session: &SessionId,
        targets: &[PreviewTarget],
        dispatch: impl FnOnce() -> T,
    ) -> Result<Option<T>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::live_preview_permissions(&tx, session, targets)? {
            return Ok(None);
        }
        let result = dispatch();
        tx.commit()?;
        Ok(Some(result))
    }

    fn live_preview_permissions(
        tx: &Connection,
        session: &SessionId,
        targets: &[PreviewTarget],
    ) -> Result<bool> {
        let eligible:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 AND archived=0 AND class='interactive' AND state IN ('waking','active','idle'))",[session.as_str()],|r|r.get(0))?;
        if !eligible || targets.is_empty() {
            return Ok(false);
        }
        for target in targets {
            if !Self::preview_approved_at(tx, session, target)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Allocates the idempotency suffix for the next direct disclosure. Consumed cards
    /// retain their sealed approval log id; an owner revocation clears it instead.
    pub fn preview_log_request_index(
        &self,
        session: &SessionId,
        target: &PreviewTarget,
    ) -> Result<u64> {
        if target.log_scope().is_none() {
            return Err(Error::PreviewCardMismatch);
        }
        let bound = scope(&self.conn, session, target)?.ok_or(Error::PreviewCardMismatch)?;
        Ok(self.conn.query_row("SELECT COUNT(*) FROM preview_launch_cards p JOIN outbox e ON e.seq=p.entry_seq
          WHERE p.session_id=?1 AND p.project_id=?2 AND p.root_hash=?3 AND p.server_hash=?4 AND p.fingerprint=?5
          AND e.class=?6 AND p.revoked=1 AND p.approval_log_id IS NOT NULL",
          params![session.as_str(),bound.project,&target.root[..],&target.server[..],&target.fingerprint[..],PREVIEW_LOG_CLASS],|row|row.get(0))?)
    }

    /// Release one tail directly to its session, once. The SQLite row records only
    /// consumption of the owner's decision. The tail is never persisted in Outbox.
    pub fn release_preview_logs<T>(
        &mut self,
        session: &SessionId,
        launch: PreviewTarget,
        target: PreviewTarget,
        prepare: impl FnOnce() -> Option<T>,
    ) -> Result<Option<T>> {
        let Some((run, errors)) = target.log_scope() else {
            return Ok(None);
        };
        if launch.log_scope().is_some() || launch.for_agent_logs(run, errors) != target {
            return Ok(None);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !Self::live_preview_permissions(&tx, session, &[launch, target])? {
            return Ok(None);
        }
        let Some(result) = prepare() else {
            return Ok(None);
        };
        let bound = scope(&tx, session, &target)?.ok_or(Error::PreviewCardMismatch)?;
        let query=format!("UPDATE preview_launch_cards SET revoked=1 WHERE entry_seq=(
          SELECT p.entry_seq {VERIFIED_CARD} AND p.approval_log_id=a.id AND p.session_id=?8 ORDER BY p.entry_seq LIMIT 1)");
        let count = tx.execute(
            &query,
            params![
                bound.project,
                &target.root[..],
                &target.server[..],
                &target.fingerprint[..],
                bound.cwd,
                PREVIEW_LOG_CLASS,
                OUTBOX_PENDING_TTL_MS,
                session.as_str()
            ],
        )?;
        if count != 1 {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(result))
    }

    /// Permanently cancels this card, including a pending review. Replaying the card
    /// or its approval cannot restore the grant. Only its own session may cancel it.
    ///
    /// # Errors
    /// A database error.
    pub fn revoke_preview_card(&mut self, session: &SessionId, id: &str) -> Result<bool> {
        let changed = self.conn.execute("UPDATE preview_launch_cards SET revoked=1,approval_log_id=NULL
            WHERE entry_seq=(SELECT seq FROM outbox WHERE id=?1 AND session_id=?2) AND session_id=?2
            AND EXISTS(SELECT 1 FROM sessions WHERE id=?2 AND archived=0 AND project_id=preview_launch_cards.project_id)",
            params![id,session.as_str()])?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests;

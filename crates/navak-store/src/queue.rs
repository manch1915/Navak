//! The per-session message queue and crash recovery.
//!
//! Positions of [`QueueStatus::Queued`] items are kept unique and gap-free
//! (`0..n`) after every change, so the UI can show them directly as order
//! numbers. Items that have left the queue keep their last position only as
//! history; listings order them by id, i.e. by when they were queued.

use navak_core::model::{
    Attachment, DeliveryMode, QueueItem, QueueItemId, QueueStatus, SessionId, Timestamp,
};
use navak_core::preview::{MAX_PICKED_ELEMENTS, PreviewPickedElement};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::codec::{self, Stored};
use crate::db::{Db, now_ms};
use crate::error::{Error, Result};

const COLUMNS: &str = "id, session_id, position, text, status, created_at, attachments, delivery,
                       delivered_at, taken_at";

fn from_row(row: &Row<'_>) -> rusqlite::Result<QueueItem> {
    Ok(QueueItem {
        id: QueueItemId(row.get(0)?),
        session_id: SessionId(row.get(1)?),
        position: row.get(2)?,
        text: row.get(3)?,
        status: codec::column(row, 4)?,
        created_at: row.get(5)?,
        attachments: attachments_from(row.get::<_, Option<String>>(6)?.as_deref()),
        // Rows from before delivery modes were stored wait for the turn.
        delivery: match row.get::<_, Option<String>>(7)? {
            Some(_) => codec::column(row, 7)?,
            None => DeliveryMode::AfterTurn,
        },
        delivered_at: row.get(8)?,
        taken_at: row.get(9)?,
    })
}

/// Attachments as stored: a JSON array, or nothing. A row this build cannot
/// read keeps its text and gets [`Attachment::unreadable`] in place of the
/// references, so the queue lists it and the sender holds it instead of
/// sending the text alone.
fn attachments_from(stored: Option<&str>) -> Vec<Attachment> {
    match stored {
        None => Vec::new(),
        Some(json) => serde_json::from_str(json).unwrap_or_else(|_| vec![Attachment::unreadable()]),
    }
}

/// Bounds of a queue listing without a filter ([`Db::recent_queue`]): the
/// whole history of a long session would outgrow a frame of the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueListLimits {
    /// Items listed at most, open ones included (those are always listed).
    pub max_items: usize,
    /// Rough size of the listed items at most, in bytes (see
    /// [`listed_bytes`]); open items count but are always listed.
    pub max_bytes: usize,
}

impl Default for QueueListLimits {
    /// 200 items and 4 MiB: half a frame of the protocol, so the reply fits
    /// with room for escaping; 200 rows are more history than a panel shows.
    fn default() -> Self {
        Self {
            max_items: 200,
            max_bytes: 4 * 1024 * 1024,
        }
    }
}

/// A queue listing that may leave out old history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuePage {
    /// The items, in the order of [`Db::queue`].
    pub items: Vec<QueueItem>,
    /// Whether older history was left out.
    pub truncated: bool,
}

/// A pending message projected for masking, without attachment handles or internal IDs.
#[derive(Debug, PartialEq, Eq)]
pub struct OpenQueuePreview {
    /// The full text within the input budget. Larger messages have no preview.
    pub text: Option<String>,
    /// Only sending and queued messages are selected.
    pub status: QueueStatus,
    /// Delivery mode; old rows default to waiting until the current turn ends.
    pub delivery: DeliveryMode,
}

// Select the bounded set of IDs before retrieving any message bodies. The open
// index also keeps completed history out of the sort.
const PHONE_QUEUE_SQL: &str = "WITH picked AS MATERIALIZED (
    SELECT id FROM queue_items
    WHERE session_id = ?1 AND status IN ('sending', 'queued')
    ORDER BY status = 'queued', CASE WHEN status = 'queued' THEN position ELSE id END, id
    LIMIT ?2
)
SELECT CASE WHEN length(CAST(q.text AS BLOB)) <= 8192 THEN q.text END,
       q.status, COALESCE(q.delivery, 'after_turn')
FROM picked JOIN queue_items q ON q.id = picked.id
ORDER BY q.status = 'queued', CASE WHEN q.status = 'queued' THEN q.position ELSE q.id END, q.id";

/// A session's open items, without reading the rest.
fn open_queue_sql() -> String {
    format!(
        "SELECT {COLUMNS} FROM queue_items
         WHERE session_id = ?1 AND status IN ('sending', 'queued')
         ORDER BY status = 'queued', CASE WHEN status = 'queued' THEN position ELSE id END, id"
    )
}

/// A session's items that left the queue, newest first, walked along the
/// index so the reader can stop early.
fn recent_history_sql() -> String {
    format!(
        "SELECT {COLUMNS} FROM queue_items INDEXED BY queue_session_id
         WHERE session_id = ?1 AND status NOT IN ('sending', 'queued')
         ORDER BY id DESC"
    )
}

/// About how many bytes `item` takes in a reply: its text, plus room for
/// the other fields and each attachment reference.
fn listed_bytes(item: &QueueItem) -> usize {
    const FIELDS: usize = 256;
    const PER_ATTACHMENT: usize = 256;
    item.text
        .len()
        .saturating_add(FIELDS)
        .saturating_add(PER_ATTACHMENT.saturating_mul(item.attachments.len()))
}

/// How far back a repeated send is recognized by its client message id: among
/// the session's newest `items` messages, sent at most `max_age_ms` ago. An
/// older id is not looked for, so a repeat that late becomes a new message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepeatWindow {
    /// How many of the session's newest messages are searched.
    pub items: u32,
    /// How old the first send may be, in milliseconds.
    pub max_age_ms: i64,
}

impl Default for RepeatWindow {
    /// The newest 256 messages of the last 24 hours.
    fn default() -> Self {
        Self {
            items: 256,
            max_age_ms: 24 * 60 * 60 * 1000,
        }
    }
}

/// What [`Db::push_queue_item_once`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pushed {
    /// The message as stored now.
    pub item: QueueItem,
    /// The client message id named a message already stored: nothing new was
    /// queued, `item` is that message.
    pub already_accepted: bool,
}

/// A staged queue insert with the SQLite writer already acquired. Dropping it rolls it back.
pub struct PickedQueueWrite<'db> {
    tx: rusqlite::Transaction<'db>,
    item: QueueItem,
}

impl PickedQueueWrite<'_> {
    /// Match a signed installation and its selected interactive session while holding
    /// the SQLite writer until the caller commits or drops the pending message.
    ///
    /// # Errors
    /// Refuses a changed grant, a missing or changed session, or a database error.
    pub fn for_plugin(
        self,
        package: &str,
        expected: &crate::plugins::StoredPlugin,
        session: &crate::PhoneHistorySource,
    ) -> Result<Self> {
        if self.item.session_id != session.id
            || session.class != navak_core::model::SessionClass::Interactive
            || !crate::plugins::is_current(&self.tx, package, expected)?
        {
            return Err(Error::PluginSendDenied);
        }
        match Db::read_phone_history_source(&self.tx, &session.id) {
            Ok(current) if current == *session => Ok(self),
            Ok(_) | Err(Error::SessionNotFound(_)) => Err(Error::PluginSendDenied),
            Err(error) => Err(error),
        }
    }

    /// Binds the staged named selectors to the engine's current privacy revision.
    ///
    /// # Errors
    /// Returns the SQLite error if the staged row cannot be updated.
    pub fn with_pick_revision(self, revision: &str) -> Result<Self> {
        self.tx.execute(
            "UPDATE queue_items SET picked_mask_revision = ?2 WHERE id = ?1",
            params![self.item.id.0, revision],
        )?;
        Ok(self)
    }

    /// Finalizes the insert while the caller holds its delivery permission.
    ///
    /// # Errors
    /// Returns the SQLite error if the transaction cannot commit.
    pub fn commit(self) -> Result<Pushed> {
        self.tx.commit()?;
        Ok(Pushed {
            item: self.item,
            already_accepted: false,
        })
    }
}

/// NULL is also the representation on every legacy row and ordinary send.
fn encode_picks(picks: &[PreviewPickedElement]) -> Result<Option<String>> {
    if picks.len() > MAX_PICKED_ELEMENTS {
        return Err(Error::TooManyPickedElements);
    }
    if picks.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(picks)
        .map(Some)
        .map_err(|err| Error::Encode(err.to_string()))
}

/// Hashes the original text, ordered file IDs and canonical JSON of the selected elements.
/// Lengths delimit every component without allocating a second copy of the message.
fn picked_request_hash(text: &str, files: &[String], elements: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for value in std::iter::once(text)
        .chain(files.iter().map(String::as_str))
        .chain(std::iter::once(elements))
    {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    hash.finalize().into()
}

/// Typed operations stay reserved for the life of the queue row, including after an edit.
/// Ordinary messages keep the original time and count limits.
fn find_repeat(
    conn: &Connection,
    session: &str,
    client_message_id: &str,
    window: RepeatWindow,
    picked_hash: Option<&[u8; 32]>,
    text: &str,
    attachments: &[String],
) -> Result<Option<QueueItem>> {
    let durable: Option<(i64, bool)> = conn
        .prepare_cached(
            "SELECT id, picked_request_hash IS ?3 FROM queue_items
             WHERE session_id = ?1 AND client_message_id = ?2 AND picked_elements IS NOT NULL",
        )?
        .query_row(
            params![
                session,
                client_message_id,
                picked_hash.map(|hash| &hash[..])
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, matches)) = durable {
        return if matches {
            item(conn, QueueItemId(id)).map(Some)
        } else {
            Err(Error::ClientMessageIdReused(client_message_id.to_owned()))
        };
    }
    let found: Option<i64> = conn
        .prepare_cached(
            "SELECT id FROM (SELECT id, client_message_id, created_at FROM queue_items
                                WHERE session_id = ?1 ORDER BY id DESC LIMIT ?2)
                WHERE client_message_id = ?3 AND created_at >= ?4 LIMIT 1",
        )?
        .query_row(
            params![
                session,
                window.items,
                client_message_id,
                now_ms().saturating_sub(window.max_age_ms)
            ],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = found else { return Ok(None) };
    let stored = item(conn, QueueItemId(id))?;
    if picked_hash.is_some() || !same_message(&stored, text, attachments) {
        return Err(Error::ClientMessageIdReused(client_message_id.to_owned()));
    }
    Ok(Some(stored))
}

/// Whether a repeat carries the same message as `stored`.
fn same_message(stored: &QueueItem, text: &str, attachments: &[String]) -> bool {
    stored.text == text
        && stored
            .attachments
            .iter()
            .map(|a| a.id.as_str())
            .eq(attachments.iter().map(String::as_str))
}

/// What [`Db::recover_after_crash`] changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Items that were being sent when the engine stopped, now
    /// [`QueueStatus::Interrupted`].
    pub interrupted: Vec<QueueItemId>,
    /// Sessions that claimed a live process, now [`SessionState::Asleep`](navak_core::model::SessionState::Asleep).
    pub slept: Vec<SessionId>,
}

/// Appends a waiting message to the end of the session's queue, inside the caller's
/// transaction; `attachments` as stored (JSON).
pub(crate) fn insert_queued(
    conn: &Connection,
    session: &str,
    text: &str,
    attachments: Option<&str>,
    delivery: DeliveryMode,
    client_message_id: Option<&str>,
) -> Result<QueueItem> {
    conn.prepare_cached(
        "INSERT INTO queue_items (session_id, position, text, status, created_at, attachments,
                                  delivery, client_message_id)
         VALUES (?1,
                 (SELECT COUNT(*) FROM queue_items WHERE session_id = ?1 AND status = 'queued'),
                 ?2, 'queued', ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        session,
        text,
        now_ms(),
        attachments,
        delivery.as_db(),
        client_message_id
    ])?;
    item(conn, QueueItemId(conn.last_insert_rowid()))
}

pub(crate) fn item(conn: &Connection, id: QueueItemId) -> Result<QueueItem> {
    conn.prepare_cached(&format!("SELECT {COLUMNS} FROM queue_items WHERE id = ?1"))?
        .query_row([id.0], from_row)
        .optional()?
        .ok_or(Error::QueueItemNotFound(id))
}

fn queued_ids(conn: &Connection, session: &str) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM queue_items WHERE session_id = ?1 AND status = 'queued'
         ORDER BY position, id",
    )?;
    let rows = stmt.query_map([session], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Rewrites positions of the queued items to `0..n` in the given order.
/// Queues are short (a handful of messages), so rewriting all is simpler and
/// safer than shifting ranges.
fn write_positions(conn: &Connection, ids: &[i64]) -> Result<()> {
    let mut stmt = conn.prepare_cached("UPDATE queue_items SET position = ?2 WHERE id = ?1")?;
    for (position, id) in ids.iter().enumerate() {
        stmt.execute(params![id, position as i64])?;
    }
    Ok(())
}

fn renumber(conn: &Connection, session: &str) -> Result<()> {
    write_positions(conn, &queued_ids(conn, session)?)
}

fn require_queued(item: &QueueItem) -> Result<()> {
    if item.status == QueueStatus::Queued {
        Ok(())
    } else {
        Err(Error::NotQueued {
            id: item.id,
            status: item.status,
        })
    }
}

impl Db {
    /// Appends a message to the end of the session's queue.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when the session does not exist.
    pub fn push_queue_item(&mut self, session: &SessionId, text: &str) -> Result<QueueItem> {
        self.push_queue_item_with(session, text, &[])
    }

    /// Appends a message with attachments to the end of the session's queue.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when the session does not exist.
    pub fn push_queue_item_with(
        &mut self,
        session: &SessionId,
        text: &str,
        attachments: &[Attachment],
    ) -> Result<QueueItem> {
        self.push_queue_item_as(session, text, attachments, DeliveryMode::AfterTurn)
    }

    /// Appends a message delivered as `delivery` to the end of the session's queue.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] when the session does not exist.
    pub fn push_queue_item_as(
        &mut self,
        session: &SessionId,
        text: &str,
        attachments: &[Attachment],
        delivery: DeliveryMode,
    ) -> Result<QueueItem> {
        self.push_queue_item_once(
            session,
            text,
            attachments,
            delivery,
            None,
            RepeatWindow::default(),
        )
        .map(|pushed| pushed.item)
    }

    /// The message the session already holds under `client_message_id`
    /// (within `window`), as stored now; `None` when there is none.
    ///
    /// # Errors
    /// [`Error::ClientMessageIdReused`] when that message has another text or
    /// other attachments (`attachments` are ids).
    pub fn repeated_queue_item(
        &self,
        session: &SessionId,
        client_message_id: &str,
        text: &str,
        attachments: &[String],
        window: RepeatWindow,
    ) -> Result<Option<QueueItem>> {
        self.repeated_queue_item_with_picks(
            session,
            client_message_id,
            text,
            attachments,
            &[],
            window,
        )
    }

    /// Checks a repeat against the original ordered selection as well as its text and file IDs.
    ///
    /// # Errors
    /// As [`Self::repeated_queue_item`], or [`Error::TooManyPickedElements`] for an oversized selection.
    pub fn repeated_queue_item_with_picks(
        &self,
        session: &SessionId,
        client_message_id: &str,
        text: &str,
        attachments: &[String],
        picks: &[PreviewPickedElement],
        window: RepeatWindow,
    ) -> Result<Option<QueueItem>> {
        let encoded = encode_picks(picks)?;
        let hash = encoded
            .as_deref()
            .map(|p| picked_request_hash(text, attachments, p));
        find_repeat(
            &self.conn,
            session.as_str(),
            client_message_id,
            window,
            hash.as_ref(),
            text,
            attachments,
        )
    }

    /// [`Db::push_queue_item_as`] that recognizes a repeat: when the session
    /// already holds a message under `client_message_id` (within `window`),
    /// nothing is queued and that message is returned as it is now. The check
    /// and the insert are one transaction, so two equal sends make one message.
    ///
    /// # Errors
    /// As [`Db::push_queue_item_as`]; [`Error::ClientMessageIdReused`] when the
    /// id names a message with another text or other attachments.
    pub fn push_queue_item_once(
        &mut self,
        session: &SessionId,
        text: &str,
        attachments: &[Attachment],
        delivery: DeliveryMode,
        client_message_id: Option<&str>,
        window: RepeatWindow,
    ) -> Result<Pushed> {
        self.push_queue_item_once_with_picks(
            session,
            text,
            attachments,
            &[],
            delivery,
            client_message_id.map(|id| (id, window)),
        )
    }

    /// Enqueues the elements already verified by the engine for this owner send, in draft order.
    /// Text from the message is never interpreted as a selection.
    ///
    /// # Errors
    /// As [`Self::push_queue_item_once`], or [`Error::TooManyPickedElements`] for an oversized selection.
    pub fn push_queue_item_once_with_picks(
        &mut self,
        session: &SessionId,
        text: &str,
        attachments: &[Attachment],
        picks: &[PreviewPickedElement],
        delivery: DeliveryMode,
        operation: Option<(&str, RepeatWindow)>,
    ) -> Result<Pushed> {
        self.push_queue_item_once_with_picks_guarded(
            session,
            text,
            attachments,
            picks,
            delivery,
            operation,
            |write| write.commit(),
        )
    }

    /// Stages a queue insert, then asks the caller to commit under the still-live permission.
    /// A matching receipt already committed by another request needs no new permission.
    ///
    /// # Errors
    /// As [`Self::push_queue_item_once_with_picks`]. A refused commit rolls the insert back.
    #[allow(
        clippy::too_many_arguments,
        reason = "keeps the queue operation and its commit guard together"
    )]
    pub fn push_queue_item_once_with_picks_guarded(
        &mut self,
        session: &SessionId,
        text: &str,
        attachments: &[Attachment],
        picks: &[PreviewPickedElement],
        delivery: DeliveryMode,
        operation: Option<(&str, RepeatWindow)>,
        gate: impl FnOnce(PickedQueueWrite<'_>) -> Result<Pushed>,
    ) -> Result<Pushed> {
        let encoded = encode_picks(picks)?;
        let ids: Vec<String> = attachments.iter().map(|a| a.id.clone()).collect();
        let hash = encoded
            .as_deref()
            .map(|p| picked_request_hash(text, &ids, p));
        let stored = if attachments.is_empty() {
            None
        } else {
            Some(serde_json::to_string(attachments).map_err(|err| Error::Encode(err.to_string()))?)
        };
        let tx = self.conn.transaction()?;
        let exists: bool = tx
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1)")?
            .query_row([session.as_str()], |r| r.get(0))?;
        if !exists {
            return Err(Error::SessionNotFound(session.clone()));
        }
        if let Some((client_id, window)) = operation
            && let Some(stored) = find_repeat(
                &tx,
                session.as_str(),
                client_id,
                window,
                hash.as_ref(),
                text,
                &ids,
            )?
        {
            return Ok(Pushed {
                item: stored,
                already_accepted: true,
            });
        }
        let pushed = insert_queued(
            &tx,
            session.as_str(),
            text,
            stored.as_deref(),
            delivery,
            operation.map(|(id, _)| id),
        )?;
        if let Some(encoded) = encoded {
            let legacy = if picks.iter().any(PreviewPickedElement::has_details) {
                let mut plain = picks.to_vec();
                for pick in &mut plain {
                    pick.omit_details();
                }
                encode_picks(&plain)?
            } else {
                None
            };
            tx.prepare_cached(
                "UPDATE queue_items SET picked_elements = ?2, picked_request_hash = ?3, picked_details = ?4 WHERE id = ?1",
            )?.execute(params![pushed.id.0, legacy.as_ref().unwrap_or(&encoded), hash.as_ref().map(|bytes| &bytes[..]), legacy.as_ref().map(|_| &encoded)])?;
        }
        gate(PickedQueueWrite { tx, item: pushed })
    }

    /// The final element of the session's most recently delivered selection. Queue order
    /// may change before delivery. Ties at the same millisecond use the greater queue ID.
    /// A reader without the approving mask revision receives a structural selector.
    ///
    /// # Errors
    /// Fails on a database error or unreadable stored selection.
    pub fn latest_delivered_pick(
        &self,
        session: &SessionId,
    ) -> Result<Option<PreviewPickedElement>> {
        Ok(self
            .latest_delivered_pick_with_revision(session)?
            .map(|(mut pick, _)| {
                pick.mask_selector(|_| false);
                pick
            }))
    }

    /// Reads the delivered snapshot and its selector permission from the same row.
    /// Before returning a page-supplied name, the caller must check its revision.
    ///
    /// # Errors
    /// Fails on a database error or unreadable stored selection.
    pub fn latest_delivered_pick_with_revision(
        &self,
        session: &SessionId,
    ) -> Result<Option<(PreviewPickedElement, Option<String>)>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT picked_mask_revision, json_extract(coalesce(picked_details,picked_elements), '$[#-1]') FROM queue_items
             WHERE session_id = ?1 AND picked_elements IS NOT NULL
               AND picks_invalidated = 0 AND delivered_at IS NOT NULL
             ORDER BY delivered_at DESC, id DESC LIMIT 1",
            )?
            .query_row([session.as_str()], |r| {
                let revision = r.get(0)?;
                let json: String = r.get(1)?;
                let pick = serde_json::from_str(&json).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(err))
                })?;
                Ok((pick, revision))
            })
            .optional()?)
    }

    /// One queue item.
    ///
    /// # Errors
    /// [`Error::QueueItemNotFound`] when no such row exists.
    pub fn queue_item(&self, id: QueueItemId) -> Result<QueueItem> {
        item(&self.conn, id)
    }

    /// Up to twenty open messages in delivery order and whether more are waiting.
    /// Read each text whole or omit it, so masking never sees half of a secret.
    ///
    /// # Errors
    /// Returns a database error if reading the queue fails.
    pub fn open_queue_previews(
        &self,
        session: &SessionId,
    ) -> Result<(Vec<OpenQueuePreview>, bool)> {
        const PAGE: usize = 20;
        let mut query = self.conn.prepare_cached(PHONE_QUEUE_SQL)?;
        let rows = query.query_map(params![session.as_str(), (PAGE + 1) as i64], |row| {
            Ok(OpenQueuePreview {
                text: row.get(0)?,
                status: codec::column(row, 1)?,
                delivery: codec::column(row, 2)?,
            })
        })?;
        let mut items = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let more = items.len() > PAGE;
        items.truncate(PAGE);
        Ok((items, more))
    }

    /// The session's queue: items that left the queue first, in the order they
    /// were queued, then the waiting ones in queue order.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn queue(&self, session: &SessionId) -> Result<Vec<QueueItem>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM queue_items WHERE session_id = ?1
             ORDER BY status = 'queued', CASE WHEN status = 'queued' THEN position ELSE id END, id"
        ))?;
        let rows = stmt.query_map([session.as_str()], from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The session's open items: those sending (by when they were queued),
    /// then those waiting, in queue order. Done, interrupted and cancelled
    /// ones are not read at all: the filter is in the query, served by the
    /// `(session_id, status, position)` index.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn open_queue(&self, session: &SessionId) -> Result<Vec<QueueItem>> {
        let mut stmt = self.conn.prepare_cached(&open_queue_sql())?;
        let rows = stmt.query_map([session.as_str()], from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The session's queue in the order of [`queue`](Self::queue), with
    /// only the newest history that fits `limits`: every open item, then
    /// items that left the queue, newest first, while both bounds hold. Older
    /// history is not read: the walk goes back along the `(session_id, id)`
    /// index and stops at the first item that does not fit.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn recent_queue(&self, session: &SessionId, limits: QueueListLimits) -> Result<QueuePage> {
        let open = self.open_queue(session)?;
        let mut bytes: usize = open.iter().map(listed_bytes).sum();
        let room = limits.max_items.saturating_sub(open.len());
        let mut history = Vec::new();
        let mut truncated = false;
        let mut stmt = self.conn.prepare_cached(&recent_history_sql())?;
        let mut rows = stmt.query_map([session.as_str()], from_row)?;
        for row in rows.by_ref() {
            let item = row?;
            let size = listed_bytes(&item);
            if history.len() >= room || bytes.saturating_add(size) > limits.max_bytes {
                truncated = true;
                break;
            }
            bytes += size;
            history.push(item);
        }
        let (mut items, waiting): (Vec<_>, Vec<_>) = open
            .into_iter()
            .partition(|item| item.status != QueueStatus::Queued);
        items.extend(history);
        items.sort_by_key(|item| item.id);
        items.extend(waiting);
        Ok(QueuePage { items, truncated })
    }

    /// The item that should be sent next, if any.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn next_queued(&self, session: &SessionId) -> Result<Option<QueueItem>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM queue_items WHERE session_id = ?1 AND status = 'queued'
                 ORDER BY position, id LIMIT 1"
            ))?
            .query_row([session.as_str()], from_row)
            .optional()?)
    }

    /// Changes an item's delivery state. An item leaving the queue closes its
    /// gap; an item returning to it goes to the end.
    ///
    /// # Errors
    /// [`Error::QueueItemNotFound`] when no such row exists.
    pub fn set_queue_status(&mut self, id: QueueItemId, status: QueueStatus) -> Result<QueueItem> {
        let tx = self.conn.transaction()?;
        let before = item(&tx, id)?;
        if before.status != status {
            if status == QueueStatus::Queued {
                // Count before the update: the item itself is not yet queued.
                let end: i64 = tx
                    .prepare_cached(
                        "SELECT COUNT(*) FROM queue_items WHERE session_id = ?1 AND status = 'queued'",
                    )?
                    .query_row([before.session_id.as_str()], |r| r.get(0))?;
                tx.prepare_cached(
                    "UPDATE queue_items SET status = ?2, position = ?3 WHERE id = ?1",
                )?
                .execute(params![id.0, status.as_db(), end])?;
            } else {
                tx.prepare_cached(
                    "UPDATE queue_items SET status = ?2,
                         picks_invalidated = picks_invalidated OR (picked_elements IS NOT NULL AND ?2 = 'cancelled')
                     WHERE id = ?1",
                )?
                    .execute(params![id.0, status.as_db()])?;
                if before.status == QueueStatus::Queued {
                    renumber(&tx, before.session_id.as_str())?;
                }
            }
        }
        let after = item(&tx, id)?;
        tx.commit()?;
        Ok(after)
    }

    /// Marks a waiting item as being sent, only if it still waits.
    ///
    /// The compare-and-set that delivery relies on: if the item was cancelled
    /// or otherwise left the queue first, nothing changes and `None` comes
    /// back, so a cancel that lands first always wins.
    ///
    /// # Errors
    /// [`Error::QueueItemNotFound`] for an unknown id; a database error.
    pub fn claim_queue_item(&mut self, id: QueueItemId) -> Result<Option<QueueItem>> {
        let tx = self.conn.transaction()?;
        let changed = tx
            .prepare_cached(
                "UPDATE queue_items SET status = 'sending' WHERE id = ?1 AND status = 'queued'",
            )?
            .execute([id.0])?;
        let after = item(&tx, id)?;
        if changed == 0 {
            return Ok(None);
        }
        renumber(&tx, after.session_id.as_str())?;
        let after = item(&tx, id)?;
        tx.commit()?;
        Ok(Some(after))
    }

    /// Replaces the text of a message that has not been sent yet.
    ///
    /// # Errors
    /// [`Error::NotQueued`] once the item has left the queue, because the agent
    /// may already have seen the old text; [`Error::QueueItemNotFound`] for an unknown id.
    pub fn edit_queue_item(&mut self, id: QueueItemId, text: &str) -> Result<QueueItem> {
        let tx = self.conn.transaction()?;
        require_queued(&item(&tx, id)?)?;
        tx.prepare_cached(
            "UPDATE queue_items SET text = ?2, picks_invalidated = picked_elements IS NOT NULL
             WHERE id = ?1",
        )?
        .execute(params![id.0, text])?;
        let after = item(&tx, id)?;
        tx.commit()?;
        Ok(after)
    }

    /// Moves a waiting item to `position` (clamped to the queue), shifting the
    /// others.
    ///
    /// # Errors
    /// [`Error::NotQueued`] when the item is not waiting; [`Error::QueueItemNotFound`]
    /// for an unknown id.
    pub fn move_queue_item(&mut self, id: QueueItemId, position: i64) -> Result<QueueItem> {
        let tx = self.conn.transaction()?;
        let current = item(&tx, id)?;
        require_queued(&current)?;
        let mut ids = queued_ids(&tx, current.session_id.as_str())?;
        ids.retain(|&other| other != id.0);
        let at = usize::try_from(position.max(0)).unwrap_or(0).min(ids.len());
        ids.insert(at, id.0);
        write_positions(&tx, &ids)?;
        let after = item(&tx, id)?;
        tx.commit()?;
        Ok(after)
    }

    /// Turns a waiting message into one that goes into the running turn, and
    /// puts it first in the queue: one change, so no other writer sees it
    /// half done.
    ///
    /// # Errors
    /// [`Error::NotQueued`] when the item is no longer waiting (it was taken
    /// or cancelled first); [`Error::QueueItemNotFound`] for an unknown id.
    pub fn steer_queue_item(&mut self, id: QueueItemId) -> Result<QueueItem> {
        let tx = self.conn.transaction()?;
        let current = item(&tx, id)?;
        require_queued(&current)?;
        tx.prepare_cached("UPDATE queue_items SET delivery = 'steer' WHERE id = ?1")?
            .execute([id.0])?;
        let mut ids = queued_ids(&tx, current.session_id.as_str())?;
        ids.retain(|&other| other != id.0);
        ids.insert(0, id.0);
        write_positions(&tx, &ids)?;
        let after = item(&tx, id)?;
        tx.commit()?;
        Ok(after)
    }

    /// Puts a message the agent did not take into its turn back in the
    /// queue, waiting, first, and marked to go into the running turn: one
    /// change, so a stop or a failure never leaves it waiting at the end.
    ///
    /// # Errors
    /// [`Error::QueueItemNotFound`] for an unknown id; a database error,
    /// with nothing changed.
    pub fn requeue_steered_item(&mut self, id: QueueItemId) -> Result<QueueItem> {
        let tx = self.conn.transaction()?;
        let current = item(&tx, id)?;
        tx.prepare_cached(
            "UPDATE queue_items SET status = 'queued', delivery = 'steer' WHERE id = ?1",
        )?
        .execute([id.0])?;
        let mut ids = queued_ids(&tx, current.session_id.as_str())?;
        ids.retain(|&other| other != id.0);
        ids.insert(0, id.0);
        write_positions(&tx, &ids)?;
        let after = item(&tx, id)?;
        tx.commit()?;
        Ok(after)
    }

    /// Records when a claimed message was written to the agent's input.
    ///
    /// # Errors
    /// [`Error::QueueItemNotFound`] for an unknown id; a database error.
    pub fn mark_queue_item_delivered(
        &mut self,
        id: QueueItemId,
        at: Timestamp,
    ) -> Result<QueueItem> {
        self.conn
            .prepare_cached("UPDATE queue_items SET delivered_at = ?2 WHERE id = ?1")?
            .execute(params![id.0, at])?;
        item(&self.conn, id)
    }

    /// Records when the agent took a sent message into a turn; the first
    /// report counts. Returns the item when this changed it.
    ///
    /// # Errors
    /// [`Error::QueueItemNotFound`] for an unknown id; a database error.
    pub fn mark_queue_item_taken(
        &mut self,
        id: QueueItemId,
        at: Timestamp,
    ) -> Result<Option<QueueItem>> {
        let changed = self
            .conn
            .prepare_cached(
                "UPDATE queue_items SET taken_at = ?2 WHERE id = ?1 AND taken_at IS NULL",
            )?
            .execute(params![id.0, at])?;
        if changed == 0 {
            // Unknown ids still fail, as everywhere else.
            item(&self.conn, id)?;
            return Ok(None);
        }
        Ok(Some(item(&self.conn, id)?))
    }

    /// Withdraws a waiting message.
    ///
    /// # Errors
    /// [`Error::NotQueued`] when the item is no longer waiting;
    /// [`Error::QueueItemNotFound`] for an unknown id.
    pub fn cancel_queue_item(&mut self, id: QueueItemId) -> Result<QueueItem> {
        require_queued(&self.queue_item(id)?)?;
        self.set_queue_status(id, QueueStatus::Cancelled)
    }

    /// Repairs state left by an engine that stopped without shutting down.
    ///
    /// No agent process survives the engine, so every item that was being sent
    /// becomes [`QueueStatus::Interrupted`] (never re-sent automatically: the
    /// agent may have acted on it) and every session that claimed a process goes
    /// to sleep. Call once on start, before serving clients.
    ///
    /// # Errors
    /// Fails on a database error; nothing is changed then.
    pub fn recover_after_crash(&mut self) -> Result<Recovery> {
        let tx = self.conn.transaction()?;
        let interrupted = {
            let mut stmt = tx.prepare_cached(
                "UPDATE queue_items SET status = 'interrupted' WHERE status = 'sending'
                 RETURNING id",
            )?;
            let rows = stmt.query_map([], |r| r.get(0).map(QueueItemId))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let slept = {
            let mut stmt = tx.prepare_cached(
                "UPDATE sessions SET state = 'asleep'
                 WHERE state IN ('waking', 'active', 'idle')
                 RETURNING id",
            )?;
            let rows = stmt.query_map([], |r| r.get(0).map(SessionId))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        // Requests of agents lived in the engine that is gone: nothing waits
        // for the user any more.
        tx.prepare_cached(
            "UPDATE sessions SET unread_since = NULL, unread_reason = NULL
             WHERE unread_reason IN ('permission', 'question')",
        )?
        .execute([])?;
        tx.commit()?;
        Ok(Recovery { interrupted, slept })
    }
}

#[cfg(test)]
mod picked_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::tests::new_session;
    use navak_core::model::SessionState;

    /// A session with `done` delivered messages, then one being sent and two
    /// waiting.
    fn long_history(done: usize) -> (Db, SessionId) {
        let mut db = Db::open_in_memory().unwrap();
        let session = db.create_session(&new_session("/tmp/p")).unwrap();
        let tx = db.conn.transaction().unwrap();
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO queue_items (session_id, position, text, status, created_at)
                     VALUES (?1, 0, ?2, 'done', 1)",
                )
                .unwrap();
            for n in 0..done {
                insert
                    .execute(params![session.id.as_str(), format!("old {n}")])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
        let sending = db.push_queue_item(&session.id, "sending").unwrap();
        db.set_queue_status(sending.id, QueueStatus::Sending)
            .unwrap();
        db.push_queue_item(&session.id, "first waiting").unwrap();
        db.push_queue_item(&session.id, "second waiting").unwrap();
        (db, session.id)
    }

    /// How SQLite runs `sql`, one line per step.
    fn plan(db: &Db, sql: &str) -> String {
        let mut stmt = db
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let rows = stmt
            .query_map(["s"], |row| row.get::<_, String>(3))
            .unwrap();
        rows.map(|row| row.unwrap()).collect::<Vec<_>>().join("; ")
    }

    fn texts(items: &[QueueItem]) -> Vec<&str> {
        items.iter().map(|item| item.text.as_str()).collect()
    }

    #[test]
    fn phone_queue_limits_open_rows_and_reads_whole_text_or_none() {
        let (mut db, id) = long_history(40);
        db.push_queue_item(&id, &"е".repeat(4096)).unwrap();
        db.push_queue_item_as(&id, &"е".repeat(4097), &[], DeliveryMode::Steer)
            .unwrap();
        for _ in 0..16 {
            db.push_queue_item(&id, "waiting").unwrap();
        }
        let (rows, more) = db.open_queue_previews(&id).unwrap();
        assert!(more);
        assert_eq!(rows.len(), 20);
        assert_eq!(
            (rows[0].text.as_deref(), rows[0].status),
            (Some("sending"), QueueStatus::Sending)
        );
        assert_eq!(rows[1].text.as_deref(), Some("first waiting"));
        assert_eq!(rows[1].delivery, DeliveryMode::AfterTurn);
        assert_eq!(rows[2].text.as_deref(), Some("second waiting"));
        assert_eq!(rows[3].text.as_ref().unwrap().len(), 8192);
        assert_eq!(
            (rows[4].text.as_ref(), rows[4].delivery),
            (None, DeliveryMode::Steer)
        );
        assert!(
            rows[1..]
                .iter()
                .all(|row| row.status == QueueStatus::Queued)
        );
    }

    #[test]
    fn the_open_queue_should_list_only_open_items_and_not_read_the_history() {
        let (db, session) = long_history(5_000);

        let open = db.open_queue(&session).unwrap();
        let how = plan(&db, &open_queue_sql());

        assert_eq!(texts(&open), ["sending", "first waiting", "second waiting"]);
        assert!(
            how.contains(
                "SEARCH queue_items USING INDEX queue_session_status (session_id=? AND status=?)"
            ),
            "{how}"
        );
        assert!(!how.contains("SCAN queue_items"), "{how}");
    }

    #[test]
    fn a_listing_of_a_long_history_should_keep_open_items_and_the_newest_rest() {
        let (db, session) = long_history(5_000);
        let limits = QueueListLimits::default();

        let page = db.recent_queue(&session, limits).unwrap();
        let how = plan(&db, &recent_history_sql());

        assert!(page.truncated);
        assert_eq!(page.items.len(), limits.max_items);
        let shown = texts(&page.items);
        // The newest 197 delivered ones, oldest first, then the open ones as
        // `queue` orders them.
        assert_eq!(shown[0], "old 4803");
        assert_eq!(shown[196], "old 4999");
        assert_eq!(
            &shown[197..],
            ["sending", "first waiting", "second waiting"]
        );
        // Walked back along the index: no full read and no sort of the history.
        assert!(
            how.contains("SEARCH queue_items USING INDEX queue_session_id (session_id=?)"),
            "{how}"
        );
        assert!(!how.contains("TEMP B-TREE"), "{how}");
    }

    #[test]
    fn a_short_history_should_be_listed_whole_and_as_before() {
        let (db, session) = long_history(3);

        let page = db
            .recent_queue(&session, QueueListLimits::default())
            .unwrap();

        assert!(!page.truncated);
        assert_eq!(page.items, db.queue(&session).unwrap());
    }

    #[test]
    fn a_listing_should_stop_at_its_byte_budget_but_keep_every_open_item() {
        let (mut db, session) = long_history(0);
        let big = "x".repeat(1_000);
        for _ in 0..5 {
            let item = db.push_queue_item(&session, &big).unwrap();
            db.set_queue_status(item.id, QueueStatus::Done).unwrap();
        }
        let limits = QueueListLimits {
            max_items: 100,
            // The three open items (about 256 bytes each) and two of the big ones.
            max_bytes: 3 * 300 + 2 * 1_300,
        };

        let page = db.recent_queue(&session, limits).unwrap();

        assert!(page.truncated);
        assert_eq!(page.items.len(), 5);
        assert_eq!(
            page.items
                .iter()
                .filter(|item| item.status != QueueStatus::Done)
                .count(),
            3
        );
    }

    #[test]
    fn recovery_should_drop_marks_of_requests_that_died_with_the_engine() {
        use navak_core::model::AttentionReason;
        let mut db = Db::open_in_memory().unwrap();
        let mut ids = Vec::new();
        for reason in [
            AttentionReason::Permission,
            AttentionReason::Question,
            AttentionReason::TurnFinished,
            AttentionReason::Failed,
        ] {
            let s = db.create_session(&new_session(r"C:\p")).unwrap();
            db.set_session_state(&s.id, SessionState::Active, None)
                .unwrap();
            if matches!(
                reason,
                AttentionReason::Permission | AttentionReason::Question
            ) {
                db.set_waiting_for_user(&s.id, Some(&reason), 10).unwrap();
            } else {
                db.record_turn_end(&s.id, Some(&reason), None, 10).unwrap();
            }
            ids.push(s.id);
        }

        db.recover_after_crash().unwrap();
        let left: Vec<_> = ids
            .iter()
            .map(|id| {
                db.session_summary(id)
                    .unwrap()
                    .and_then(|s| s.attention)
                    .map(|a| a.reason)
            })
            .collect();

        assert_eq!(
            left,
            [
                None,
                None,
                Some(AttentionReason::TurnFinished),
                Some(AttentionReason::Failed)
            ],
            "a request that no longer exists still wants attention"
        );
    }

    fn with_queue(texts: &[&str]) -> (Db, SessionId, Vec<QueueItemId>) {
        let mut db = Db::open_in_memory().unwrap();
        let s = db.create_session(&new_session(r"C:\p")).unwrap();
        let ids = texts
            .iter()
            .map(|t| db.push_queue_item(&s.id, t).unwrap().id)
            .collect();
        (db, s.id, ids)
    }

    fn order(db: &Db, s: &SessionId) -> Vec<(String, i64)> {
        db.queue(s)
            .unwrap()
            .into_iter()
            .filter(|i| i.status == QueueStatus::Queued)
            .map(|i| (i.text, i.position))
            .collect()
    }

    fn pairs(items: &[(&str, i64)]) -> Vec<(String, i64)> {
        items.iter().map(|(t, p)| ((*t).to_owned(), *p)).collect()
    }

    #[test]
    fn push_should_append_at_the_end() {
        let (db, s, _) = with_queue(&["a", "b", "c"]);

        assert_eq!(order(&db, &s), pairs(&[("a", 0), ("b", 1), ("c", 2)]));
    }

    #[test]
    fn attachments_should_be_kept_with_the_message_and_survive_a_claim() {
        let (mut db, s, _) = with_queue(&[]);
        let picture = Attachment {
            id: "a1".to_owned(),
            name: "shot.png".to_owned(),
            kind: navak_core::model::AttachmentKind::Image,
            media_type: "image/png".to_owned(),
            bytes: 10,
            width: Some(3),
            height: Some(2),
            pending: false,
        };
        let pushed = db
            .push_queue_item_with(&s, "look", std::slice::from_ref(&picture))
            .unwrap();
        let plain = db.push_queue_item(&s, "plain").unwrap();

        let claimed = db.claim_queue_item(pushed.id).unwrap().unwrap();

        assert_eq!(claimed.attachments, vec![picture]);
        assert!(db.queue_item(plain.id).unwrap().attachments.is_empty());
    }

    #[test]
    fn unreadable_stored_attachments_should_keep_the_message_and_a_mark() {
        let (db, s, ids) = with_queue(&["text"]);
        db.conn
            .execute(
                "UPDATE queue_items SET attachments = 'not json' WHERE id = ?1",
                [ids[0].0],
            )
            .unwrap();

        let items = db.queue(&s).unwrap();

        // The message stays, and so does the fact that it had attachments.
        let ids: Vec<_> = items[0].attachments.iter().map(|a| a.id.as_str()).collect();
        assert_eq!((items[0].text.as_str(), ids), ("text", vec!["unreadable"]));
    }

    #[test]
    fn steering_should_put_the_message_first_and_refuse_one_already_taken() {
        let (mut db, s, ids) = with_queue(&["a", "b", "c"]);
        db.claim_queue_item(ids[0]).unwrap();

        let steered = db.steer_queue_item(ids[2]).unwrap();
        let taken = db.steer_queue_item(ids[0]);

        assert_eq!(steered.delivery, DeliveryMode::Steer);
        assert_eq!(order(&db, &s), pairs(&[("c", 0), ("b", 1)]));
        assert!(matches!(taken, Err(Error::NotQueued { .. })), "{taken:?}");
    }

    #[test]
    fn a_refused_steer_should_go_back_first_or_not_at_all() {
        let (mut db, s, ids) = with_queue(&["a", "b", "c"]);
        db.steer_queue_item(ids[2]).unwrap();
        db.claim_queue_item(ids[2]).unwrap().unwrap();
        // The store fails in the middle of the change.
        db.conn
            .execute_batch(
                "CREATE TEMP TRIGGER fail_steer BEFORE UPDATE OF delivery ON queue_items
                 BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
            )
            .unwrap();

        let failed = db.requeue_steered_item(ids[2]);
        let after_failure = db.queue_item(ids[2]).unwrap().status;
        let order_after_failure = order(&db, &s);
        db.conn.execute_batch("DROP TRIGGER fail_steer;").unwrap();
        let requeued = db.requeue_steered_item(ids[2]).unwrap();

        assert!(failed.is_err());
        // Never seen waiting at the end of the queue.
        assert_eq!(after_failure, QueueStatus::Sending);
        assert_eq!(order_after_failure, pairs(&[("a", 0), ("b", 1)]));
        assert_eq!(
            (requeued.status, requeued.delivery),
            (QueueStatus::Queued, DeliveryMode::Steer)
        );
        assert_eq!(order(&db, &s), pairs(&[("c", 0), ("a", 1), ("b", 2)]));
    }

    #[test]
    fn a_claim_should_not_count_as_delivery_and_the_first_take_should_count() {
        let (mut db, _, ids) = with_queue(&["a"]);
        let claimed = db.claim_queue_item(ids[0]).unwrap().unwrap();
        let delivered = db.mark_queue_item_delivered(ids[0], 5).unwrap();

        let first = db.mark_queue_item_taken(ids[0], 10).unwrap();
        let again = db.mark_queue_item_taken(ids[0], 20).unwrap();

        assert_eq!(
            (claimed.delivered_at, delivered.delivered_at),
            (None, Some(5))
        );
        assert_eq!(first.and_then(|item| item.taken_at), Some(10));
        assert_eq!(again, None);
    }

    #[test]
    fn a_message_claimed_when_the_engine_stopped_should_not_look_delivered() {
        let (mut db, s, ids) = with_queue(&["a"]);
        db.claim_queue_item(ids[0]).unwrap();

        db.recover_after_crash().unwrap();

        let item = db.queue(&s).unwrap().remove(0);
        assert_eq!(
            (item.status, item.delivered_at),
            (QueueStatus::Interrupted, None)
        );
    }

    #[test]
    fn push_should_fail_for_an_unknown_session() {
        let mut db = Db::open_in_memory().unwrap();

        let result = db.push_queue_item(&SessionId("nope".to_owned()), "x");

        assert!(matches!(result, Err(Error::SessionNotFound(_))));
    }

    #[test]
    fn session_queued_count_should_follow_the_queue() {
        let (mut db, s, ids) = with_queue(&["a", "b", "c"]);
        db.set_queue_status(ids[0], QueueStatus::Sending).unwrap();

        assert_eq!(db.session(&s).unwrap().queued, 2);
    }

    #[test]
    fn next_queued_should_return_the_lowest_position() {
        let (mut db, s, ids) = with_queue(&["a", "b"]);
        db.move_queue_item(ids[1], 0).unwrap();

        assert_eq!(
            db.next_queued(&s).unwrap().map(|i| i.text).as_deref(),
            Some("b")
        );
    }

    #[test]
    fn leaving_the_queue_should_close_the_gap() {
        let (mut db, s, ids) = with_queue(&["a", "b", "c"]);

        db.set_queue_status(ids[1], QueueStatus::Sending).unwrap();

        assert_eq!(order(&db, &s), pairs(&[("a", 0), ("c", 1)]));
    }

    #[test]
    fn requeueing_should_append_at_the_end() {
        let (mut db, s, ids) = with_queue(&["a", "b"]);
        db.set_queue_status(ids[0], QueueStatus::Interrupted)
            .unwrap();

        db.set_queue_status(ids[0], QueueStatus::Queued).unwrap();

        assert_eq!(order(&db, &s), pairs(&[("b", 0), ("a", 1)]));
    }

    #[test]
    fn move_should_keep_positions_unique_and_gap_free() {
        let (mut db, s, ids) = with_queue(&["a", "b", "c", "d"]);

        db.move_queue_item(ids[3], 1).unwrap();
        db.move_queue_item(ids[0], 99).unwrap();
        db.move_queue_item(ids[2], -5).unwrap();

        assert_eq!(
            order(&db, &s),
            pairs(&[("c", 0), ("d", 1), ("b", 2), ("a", 3)])
        );
    }

    #[test]
    fn move_should_reject_an_item_that_is_not_queued() {
        let (mut db, _, ids) = with_queue(&["a", "b"]);
        db.set_queue_status(ids[0], QueueStatus::Sending).unwrap();

        let result = db.move_queue_item(ids[0], 1);

        assert!(matches!(result, Err(Error::NotQueued { .. })));
    }

    #[test]
    fn edit_should_replace_text_while_queued() {
        let (mut db, _, ids) = with_queue(&["a"]);

        let edited = db.edit_queue_item(ids[0], "A").unwrap();

        assert_eq!(edited.text, "A");
    }

    #[test]
    fn edit_should_be_refused_after_sending_started() {
        let (mut db, _, ids) = with_queue(&["a"]);
        db.set_queue_status(ids[0], QueueStatus::Sending).unwrap();

        let result = db.edit_queue_item(ids[0], "A");

        assert!(matches!(
            result,
            Err(Error::NotQueued {
                status: QueueStatus::Sending,
                ..
            })
        ));
    }

    #[test]
    fn cancel_should_mark_cancelled_and_close_the_gap() {
        let (mut db, s, ids) = with_queue(&["a", "b"]);

        let cancelled = db.cancel_queue_item(ids[0]).unwrap();

        assert_eq!(
            (cancelled.status, order(&db, &s)),
            (QueueStatus::Cancelled, pairs(&[("b", 0)]))
        );
    }

    #[test]
    fn queue_should_list_history_before_waiting_items() {
        let (mut db, s, ids) = with_queue(&["a", "b", "c"]);
        db.set_queue_status(ids[0], QueueStatus::Sending).unwrap();
        db.set_queue_status(ids[0], QueueStatus::Done).unwrap();
        db.move_queue_item(ids[2], 0).unwrap();

        let texts: Vec<_> = db.queue(&s).unwrap().into_iter().map(|i| i.text).collect();

        assert_eq!(texts, ["a", "c", "b"]);
    }

    #[test]
    fn unknown_item_should_be_reported() {
        let mut db = Db::open_in_memory().unwrap();

        let result = db.set_queue_status(QueueItemId(7), QueueStatus::Done);

        assert!(matches!(result, Err(Error::QueueItemNotFound(_))));
    }

    #[test]
    fn recover_after_crash_should_interrupt_sending_and_sleep_live_sessions() {
        let (mut db, s, ids) = with_queue(&["a", "b"]);
        db.set_queue_status(ids[0], QueueStatus::Sending).unwrap();
        db.set_session_state(&s, SessionState::Active, None)
            .unwrap();
        let failed = db.create_session(&new_session(r"C:\q")).unwrap();
        db.set_session_state(&failed.id, SessionState::Failed, Some("x"))
            .unwrap();

        let recovery = db.recover_after_crash().unwrap();

        assert_eq!(
            (
                recovery,
                db.queue_item(ids[0]).unwrap().status,
                db.queue_item(ids[1]).unwrap().status,
                db.session(&s).unwrap().state,
                db.session(&failed.id).unwrap().state,
            ),
            (
                Recovery {
                    interrupted: vec![ids[0]],
                    slept: vec![s.clone()],
                },
                QueueStatus::Interrupted,
                QueueStatus::Queued,
                SessionState::Asleep,
                SessionState::Failed,
            )
        );
    }

    #[test]
    fn claim_should_mark_a_queued_item_sending_and_close_the_gap() {
        let (mut db, s, ids) = with_queue(&["a", "b"]);

        let claimed = db.claim_queue_item(ids[0]).unwrap();

        assert_eq!(
            (claimed.map(|i| i.status), order(&db, &s)),
            (Some(QueueStatus::Sending), pairs(&[("b", 0)]))
        );
    }

    #[test]
    fn claim_should_lose_to_a_cancel_that_came_first() {
        let (mut db, _, ids) = with_queue(&["a"]);
        db.cancel_queue_item(ids[0]).unwrap();

        let claimed = db.claim_queue_item(ids[0]).unwrap();

        assert_eq!(
            (claimed, db.queue_item(ids[0]).unwrap().status),
            (None, QueueStatus::Cancelled)
        );
    }

    #[test]
    fn claim_should_report_an_unknown_item() {
        let mut db = Db::open_in_memory().unwrap();

        assert!(matches!(
            db.claim_queue_item(QueueItemId(9)),
            Err(Error::QueueItemNotFound(_))
        ));
    }

    #[test]
    fn recover_after_crash_should_change_nothing_on_a_clean_database() {
        let (mut db, _, _) = with_queue(&["a"]);

        assert_eq!(db.recover_after_crash().unwrap(), Recovery::default());
    }
}

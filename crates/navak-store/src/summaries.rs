//! The session list in its light form, paged by cursor, and its revision.
//!
//! Pages are keyset pages: each one starts after the `(key, id)` of the last
//! row of the previous one. Unlike `LIMIT … OFFSET`, a session created between
//! two pages does not shift the rows that follow, so a walk over the pages
//! never shows a row twice or skips one because of an insert.

use navak_core::model::{
    Attention, AttentionReason, ProjectId, SessionId, SessionState, SessionSummary, SummaryOrder,
    Timestamp,
};
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, Row, params_from_iter};

use crate::codec;
use crate::db::Db;
use crate::error::{Error, Result};
use crate::sessions::title_search;

/// Longest `preview`, in characters. A failure message can be long; the row
/// has room for one line.
const PREVIEW_MAX_CHARS: usize = 120;

const SELECT: &str = "
    SELECT s.id, s.agent, s.project_id, COALESCE(s.custom_title, s.title), s.state,
           s.unread_since, s.pinned, s.archived, s.created_at, s.last_activity_at,
           s.last_error, s.last_result, s.unread_reason, s.list_rev, s.provider
    FROM sessions s";

/// How a reason is stored: its protocol name.
pub(crate) fn reason_db(reason: &AttentionReason) -> &str {
    match reason {
        AttentionReason::TurnFinished => "turn_finished",
        AttentionReason::Failed => "failed",
        AttentionReason::Permission => "permission",
        AttentionReason::Question => "question",
        AttentionReason::Other(other) => other,
    }
}

fn reason_from_db(text: Option<String>) -> AttentionReason {
    match text.as_deref() {
        // Rows marked before reasons were stored were all finished turns.
        None | Some("turn_finished") => AttentionReason::TurnFinished,
        Some("failed") => AttentionReason::Failed,
        Some("permission") => AttentionReason::Permission,
        Some("question") => AttentionReason::Question,
        Some(other) => AttentionReason::Other(other.to_owned()),
    }
}

/// The row with the revision of its last visible change.
fn with_revision(row: &Row<'_>) -> rusqlite::Result<(u64, SessionSummary)> {
    let revision: i64 = row.get(13)?;
    Ok((u64::try_from(revision).unwrap_or(0), from_row(row)?))
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<SessionSummary> {
    let state: SessionState = codec::column(row, 4)?;
    let unread_since: Option<Timestamp> = row.get(5)?;
    let reason: Option<String> = row.get(12)?;
    let last_error: Option<String> = row.get(10)?;
    let last_result: Option<String> = row.get(11)?;
    let preview = match state {
        // An asleep session keeps an error only when it was killed: the reason shows.
        SessionState::Failed | SessionState::Asleep => last_error.or(last_result),
        _ => last_result,
    }
    .map(|text| one_line(&text))
    .filter(|text| !text.is_empty());
    Ok(SessionSummary {
        id: SessionId(row.get(0)?),
        agent: codec::column(row, 1)?,
        project_id: ProjectId(row.get(2)?),
        title: row.get(3)?,
        state,
        attention: unread_since.map(|since| Attention {
            reason: reason_from_db(reason),
            since,
        }),
        pinned: row.get(6)?,
        archived: row.get(7)?,
        created_at: row.get(8)?,
        last_activity_at: row.get(9)?,
        preview,
        // A row whose provider does not read still shows: the list only names it, and
        // the session itself refuses to load (`sessions.get`, a start) until it is fixed.
        provider: codec::provider_column(row, 14).unwrap_or(None),
    })
}

/// The first non-blank line of `text`, cut to [`PREVIEW_MAX_CHARS`].
fn one_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty());
    let line = line.unwrap_or_default();
    if line.chars().count() <= PREVIEW_MAX_CHARS {
        return line.to_owned();
    }
    let mut cut: String = line.chars().take(PREVIEW_MAX_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// Where the next page starts: after this row, in this order.
///
/// Clients see it as an opaque text (`a.<key>.<id>` or `c.<key>.<id>`) and
/// pass it back unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryCursor {
    /// The order the cursor was made in.
    pub order: SummaryOrder,
    /// Sort key of the last row: its activity or creation time.
    pub key: Timestamp,
    /// Id of the last row; breaks ties between equal keys.
    pub id: SessionId,
}

impl SummaryCursor {
    /// The cursor as clients carry it.
    pub fn to_token(&self) -> String {
        let tag = match self.order {
            SummaryOrder::Activity => 'a',
            SummaryOrder::Created => 'c',
        };
        format!("{tag}.{}.{}", self.key, self.id)
    }

    /// Reads a cursor made by [`Self::to_token`] for `order`.
    ///
    /// # Errors
    /// [`Error::BadCursor`] for any other text, including a cursor of another order.
    pub fn parse(token: &str, order: SummaryOrder) -> Result<Self> {
        let bad = || Error::BadCursor(token.to_owned());
        let mut parts = token.splitn(3, '.');
        let tag = parts.next().ok_or_else(bad)?;
        let key = parts.next().ok_or_else(bad)?;
        let id = parts.next().filter(|id| !id.is_empty()).ok_or_else(bad)?;
        let made_in = match tag {
            "a" => SummaryOrder::Activity,
            "c" => SummaryOrder::Created,
            _ => return Err(bad()),
        };
        if made_in != order {
            return Err(bad());
        }
        Ok(Self {
            order,
            key: key.parse().map_err(|_| bad())?,
            id: SessionId(id.to_owned()),
        })
    }

    fn of(order: SummaryOrder, summary: &SessionSummary) -> Self {
        Self {
            order,
            key: match order {
                SummaryOrder::Activity => summary.last_activity_at,
                SummaryOrder::Created => summary.created_at,
            },
            id: summary.id.clone(),
        }
    }
}

/// Which page of the session list [`Db::session_summaries`] returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryFilter {
    /// Only archived sessions (`true`), only the others (`false`), or both.
    pub archived: Option<bool>,
    /// Only sessions of this project.
    pub project: Option<ProjectId>,
    /// Only sessions whose display title contains this text, in any letter case.
    pub query: Option<String>,
    /// Order of the rows.
    pub order: SummaryOrder,
    /// Start after this row; `None` for the first page.
    pub after: Option<SummaryCursor>,
    /// Page size. `0` reads no rows, only the count and the revision.
    pub limit: u32,
}

impl Default for SummaryFilter {
    fn default() -> Self {
        Self {
            archived: Some(false),
            project: None,
            query: None,
            order: SummaryOrder::default(),
            after: None,
            limit: 500,
        }
    }
}

/// One page of the session list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryRows {
    /// The rows, in the filter's order.
    pub rows: Vec<SessionSummary>,
    /// Where the next page starts; `None` on the last page.
    pub next: Option<SummaryCursor>,
    /// How many sessions match the filter over all pages.
    pub total: u64,
    /// Revision of the list, read in the same request as the rows.
    pub revision: u64,
}

/// One change of the session list, with the revision it happened at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListChange {
    /// The row as stored now; `revision` is that of its last visible change.
    Changed {
        /// Revision of the row's last visible change.
        revision: u64,
        /// The row.
        summary: SessionSummary,
    },
    /// The session was deleted at `revision`.
    Removed {
        /// Revision of the deletion.
        revision: u64,
        /// The deleted session.
        session_id: SessionId,
    },
}

impl ListChange {
    /// The revision the change happened at.
    pub fn revision(&self) -> u64 {
        match self {
            Self::Changed { revision, .. } | Self::Removed { revision, .. } => *revision,
        }
    }
}

/// What changed in the list after a revision; see [`Db::list_changes_since`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListChanges {
    /// Revision of the list when the changes were read.
    pub revision: u64,
    /// The changes in increasing revision order, or `None` when there are
    /// more than were asked for and the list is better read again.
    pub changes: Option<Vec<ListChange>>,
}

/// `WHERE` conditions shared by the page and its count, and their arguments.
fn conditions(filter: &SummaryFilter) -> (Vec<String>, Vec<Value>) {
    let mut sql = Vec::new();
    let mut args = Vec::new();
    if let Some(archived) = filter.archived {
        args.push(Value::Integer(i64::from(archived)));
        sql.push(format!("s.archived = ?{}", args.len()));
    }
    if let Some(project) = filter.project {
        args.push(Value::Integer(project.0));
        sql.push(format!("s.project_id = ?{}", args.len()));
    }
    if let Some((clause, value)) = title_search(filter.query.as_deref(), args.len() + 1) {
        args.push(value);
        sql.push(clause);
    }
    (sql, args)
}

fn where_sql(conditions: &[String]) -> String {
    if conditions.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conditions.join(" AND "))
    }
}

impl Db {
    /// Revision of the session list: grows with every stored change of a
    /// row the list shows, and with every insert and delete.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn list_revision(&self) -> Result<u64> {
        let revision: i64 = self
            .conn
            .prepare_cached("SELECT revision FROM list_revision WHERE id = 1")?
            .query_row([], |r| r.get(0))?;
        Ok(u64::try_from(revision).unwrap_or(0))
    }

    /// Every change of the list after revision `since`, one per session, in
    /// increasing revision order: a row changed twice appears once, at its
    /// later revision, carrying its state now. Announced in this order, every
    /// prefix of the changes is consistent: a client that got the change at
    /// revision `r` has every change up to `r`.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn list_changes_since(&self, since: u64, max: usize) -> Result<ListChanges> {
        let revision = self.list_revision()?;
        let since = i64::try_from(since).unwrap_or(i64::MAX);
        let limit = i64::try_from(max.saturating_add(1)).unwrap_or(i64::MAX);
        let rows = self
            .conn
            .prepare_cached(&format!(
                "{SELECT} WHERE s.list_rev > ?1 ORDER BY s.list_rev LIMIT ?2"
            ))?
            .query_map(rusqlite::params![since, limit], with_revision)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let removed = self
            .conn
            .prepare_cached(
                "SELECT session_id, revision FROM list_tombstones
                 WHERE revision > ?1 ORDER BY revision LIMIT ?2",
            )?
            .query_map(rusqlite::params![since, limit], |r| {
                Ok((SessionId(r.get(0)?), r.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if rows.len() + removed.len() > max {
            return Ok(ListChanges {
                revision,
                changes: None,
            });
        }
        let mut changes: Vec<ListChange> = rows
            .into_iter()
            .map(|(revision, summary)| ListChange::Changed { revision, summary })
            .chain(
                removed
                    .into_iter()
                    .map(|(session_id, revision)| ListChange::Removed {
                        revision: u64::try_from(revision).unwrap_or(0),
                        session_id,
                    }),
            )
            .collect();
        changes.sort_by_key(ListChange::revision);
        Ok(ListChanges {
            revision,
            changes: Some(changes),
        })
    }

    /// One session's row of the list, or `None` when it no longer exists.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn session_summary(&self, id: &SessionId) -> Result<Option<SessionSummary>> {
        Ok(self
            .conn
            .prepare_cached(&format!("{SELECT} WHERE s.id = ?1"))?
            .query_row([id.as_str()], from_row)
            .optional()?)
    }

    /// One page of the session list, its total and the list revision.
    ///
    /// # Errors
    /// Fails on a database error.
    pub fn session_summaries(&self, filter: &SummaryFilter) -> Result<SummaryRows> {
        let (mut conditions, args) = conditions(filter);
        let count_sql = format!("SELECT COUNT(*) FROM sessions s{}", where_sql(&conditions));
        let total: i64 = self
            .conn
            .prepare_cached(&count_sql)?
            .query_row(params_from_iter(args.iter()), |r| r.get(0))?;
        let revision = self.list_revision()?;
        let total = u64::try_from(total).unwrap_or(0);
        if filter.limit == 0 {
            return Ok(SummaryRows {
                rows: Vec::new(),
                next: None,
                total,
                revision,
            });
        }

        let key = match filter.order {
            SummaryOrder::Activity => "s.last_activity_at",
            SummaryOrder::Created => "s.created_at",
        };
        let mut args = args;
        if let Some(after) = &filter.after {
            args.push(Value::Integer(after.key));
            let k = args.len();
            args.push(Value::Text(after.id.0.clone()));
            let i = args.len();
            conditions.push(format!("({key} < ?{k} OR ({key} = ?{k} AND s.id < ?{i}))"));
        }
        // One row more than asked tells whether another page follows.
        args.push(Value::Integer(i64::from(filter.limit) + 1));
        let sql = format!(
            "{SELECT}{} ORDER BY {key} DESC, s.id DESC LIMIT ?{}",
            where_sql(&conditions),
            args.len()
        );
        let mut rows = self
            .conn
            .prepare_cached(&sql)?
            .query_map(params_from_iter(args), from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next = if rows.len() > filter.limit as usize {
            rows.truncate(filter.limit as usize);
            rows.last()
                .map(|last| SummaryCursor::of(filter.order, last))
        } else {
            None
        };
        Ok(SummaryRows {
            rows,
            next,
            total,
            revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::sessions::tests::new_session;

    fn seed(db: &mut Db, n: i64) -> Vec<SessionId> {
        (0..n)
            .map(|i| {
                let s = db.create_session(&new_session(r"C:\p")).unwrap();
                db.touch_session(&s.id, 100 + i).unwrap();
                s.id
            })
            .collect()
    }

    /// Every id a walk over all pages of `filter` visits; `between` runs after
    /// each page.
    fn walk(
        db: &mut Db,
        filter: &SummaryFilter,
        mut between: impl FnMut(&mut Db),
    ) -> Vec<SessionId> {
        let mut filter = filter.clone();
        let mut seen = Vec::new();
        loop {
            let page = db.session_summaries(&filter).unwrap();
            seen.extend(page.rows.into_iter().map(|s| s.id));
            between(db);
            match page.next {
                Some(next) => filter.after = Some(next),
                None => return seen,
            }
        }
    }

    #[test]
    fn a_walk_over_pages_should_survive_an_insert_between_pages() {
        let mut db = Db::open_in_memory().unwrap();
        let original = seed(&mut db, 5);
        let filter = SummaryFilter {
            limit: 2,
            ..SummaryFilter::default()
        };

        let mut inserted = false;
        let seen = walk(&mut db, &filter, |db| {
            if !inserted {
                inserted = true;
                let late = db.create_session(&new_session(r"C:\p")).unwrap();
                db.touch_session(&late.id, 1000).unwrap();
            }
        });

        let unique: HashSet<_> = seen.iter().collect();
        assert!(
            unique.len() == seen.len() && original.iter().all(|id| unique.contains(id)),
            "visited {seen:?}"
        );
    }

    #[test]
    fn the_created_order_should_visit_every_row_once_even_when_activity_changes() {
        let mut db = Db::open_in_memory().unwrap();
        let original = seed(&mut db, 7);
        let filter = SummaryFilter {
            order: SummaryOrder::Created,
            limit: 3,
            ..SummaryFilter::default()
        };
        let oldest = original[0].clone();

        let seen = walk(&mut db, &filter, |db| {
            db.touch_session(&oldest, 9_999).unwrap();
        });

        let mut sorted = seen;
        sorted.sort();
        let mut expected = original;
        expected.sort();
        assert_eq!(sorted, expected);
    }

    #[test]
    fn pages_should_follow_activity_and_report_the_total() {
        let mut db = Db::open_in_memory().unwrap();
        let ids = seed(&mut db, 3);

        let page = db
            .session_summaries(&SummaryFilter {
                limit: 2,
                ..SummaryFilter::default()
            })
            .unwrap();

        assert_eq!(
            (
                page.rows.iter().map(|s| s.id.clone()).collect::<Vec<_>>(),
                page.total,
                page.next.is_some()
            ),
            (vec![ids[2].clone(), ids[1].clone()], 3, true)
        );
    }

    #[test]
    fn the_views_should_split_archived_from_the_rest() {
        let mut db = Db::open_in_memory().unwrap();
        let ids = seed(&mut db, 3);
        db.archive_session(&ids[0]).unwrap();
        let view = |archived| SummaryFilter {
            archived,
            ..SummaryFilter::default()
        };

        let count = |db: &Db, archived| db.session_summaries(&view(archived)).unwrap().total;

        assert_eq!(
            (
                count(&db, Some(false)),
                count(&db, Some(true)),
                count(&db, None)
            ),
            (2, 1, 3)
        );
    }

    #[test]
    fn search_should_fold_cyrillic_case_and_use_the_users_title() {
        let mut db = Db::open_in_memory().unwrap();
        let ids = seed(&mut db, 2);
        db.set_session_title(&ids[0], "Починить Сборку").unwrap();
        db.set_custom_title(&ids[1], Some("ДЕПЛОЙ на сервер"))
            .unwrap();
        let search = |q: &str| SummaryFilter {
            query: Some(q.to_owned()),
            ..SummaryFilter::default()
        };

        let titles = |q: &str| -> Vec<String> {
            db.session_summaries(&search(q))
                .unwrap()
                .rows
                .into_iter()
                .map(|s| s.title)
                .collect()
        };

        assert_eq!(
            (titles("сборку"), titles("деплой"), titles("first")),
            (
                vec!["Починить Сборку".to_owned()],
                vec!["ДЕПЛОЙ на сервер".to_owned()],
                Vec::<String>::new()
            )
        );
    }

    #[test]
    fn a_turn_waiting_for_the_user_should_want_attention_until_answered() {
        let mut db = Db::open_in_memory().unwrap();
        let id = seed(&mut db, 1).remove(0);
        db.set_waiting_for_user(&id, Some(&AttentionReason::Permission), 700)
            .unwrap();
        db.set_waiting_for_user(&id, Some(&AttentionReason::Question), 800)
            .unwrap();
        let waiting = db.session_summary(&id).unwrap().unwrap().attention;
        db.set_waiting_for_user(&id, None, 900).unwrap();
        let answered = db.session_summary(&id).unwrap().unwrap().attention;
        db.record_turn_end(&id, Some(&AttentionReason::Failed), None, 950)
            .unwrap();
        db.set_waiting_for_user(&id, None, 990).unwrap();
        let failed = db.session_summary(&id).unwrap().unwrap().attention;

        assert_eq!(
            waiting,
            Some(Attention {
                reason: AttentionReason::Question,
                since: 700
            })
        );
        assert_eq!(answered, None);
        assert_eq!(failed.map(|a| a.reason), Some(AttentionReason::Failed));
    }

    #[test]
    fn a_finished_unread_turn_should_show_as_attention_with_a_preview() {
        let mut db = Db::open_in_memory().unwrap();
        let id = seed(&mut db, 1).remove(0);
        db.record_turn_end(
            &id,
            Some(&AttentionReason::TurnFinished),
            Some("Done: tests pass"),
            500,
        )
        .unwrap();
        db.record_turn_end(&id, Some(&AttentionReason::TurnFinished), None, 600)
            .unwrap();
        let unread = db.session_summary(&id).unwrap().unwrap();

        db.mark_session_read(&id).unwrap();
        let read = db.session_summary(&id).unwrap().unwrap();

        assert_eq!(
            (
                unread.attention,
                unread.preview.as_deref(),
                unread.last_activity_at,
                read.attention
            ),
            (
                Some(Attention {
                    reason: AttentionReason::TurnFinished,
                    since: 500
                }),
                Some("Done: tests pass"),
                600,
                None
            )
        );
    }

    #[test]
    fn a_failed_session_should_preview_its_error_and_want_attention() {
        let mut db = Db::open_in_memory().unwrap();
        let id = seed(&mut db, 1).remove(0);
        db.record_turn_end(&id, None, Some("answer"), 500).unwrap();
        db.set_session_state(&id, SessionState::Failed, Some("spawn failed\nmore"))
            .unwrap();

        let summary = db.session_summary(&id).unwrap().unwrap();

        assert_eq!(
            (
                summary.preview.as_deref(),
                summary.attention.map(|a| a.reason)
            ),
            (Some("spawn failed"), Some(AttentionReason::Failed))
        );
    }

    #[test]
    fn the_revision_should_grow_with_list_changes_only() {
        let mut db = Db::open_in_memory().unwrap();
        let id = seed(&mut db, 1).remove(0);
        let start = db.list_revision().unwrap();

        db.set_transcript_path(&id, r"C:\t.jsonl").unwrap();
        let after_path = db.list_revision().unwrap();
        db.set_session_pinned(&id, true).unwrap();
        let after_pin = db.list_revision().unwrap();
        db.set_session_pinned(&id, true).unwrap();
        let after_same_pin = db.list_revision().unwrap();
        db.delete_session(&id).unwrap();

        assert_eq!(
            (
                after_path - start,
                after_pin - start,
                after_same_pin - start,
                db.list_revision().unwrap() - start
            ),
            (0, 1, 1, 2)
        );
    }

    #[test]
    fn a_cursor_should_round_trip_and_refuse_another_order() {
        let cursor = SummaryCursor {
            order: SummaryOrder::Activity,
            key: 42,
            id: SessionId("ab-cd".to_owned()),
        };

        let token = cursor.to_token();

        assert!(
            SummaryCursor::parse(&token, SummaryOrder::Activity).unwrap() == cursor
                && SummaryCursor::parse(&token, SummaryOrder::Created).is_err()
                && SummaryCursor::parse("x.1.y", SummaryOrder::Activity).is_err()
                && SummaryCursor::parse("a.nope.y", SummaryOrder::Activity).is_err()
        );
    }

    #[test]
    fn changes_should_come_once_per_row_in_revision_order_with_removals() {
        let mut db = Db::open_in_memory().unwrap();
        let ids = seed(&mut db, 3);
        let start = db.list_revision().unwrap();
        db.set_session_pinned(&ids[0], true).unwrap();
        db.set_session_pinned(&ids[1], true).unwrap();
        db.delete_session(&ids[2]).unwrap();
        db.set_custom_title(&ids[0], Some("again")).unwrap();

        let changes = db.list_changes_since(start, 10).unwrap();
        let seen: Vec<(u64, String)> = changes
            .changes
            .unwrap()
            .iter()
            .map(|c| match c {
                ListChange::Changed { revision, summary } => {
                    (*revision - start, summary.id.0.clone())
                }
                ListChange::Removed {
                    revision,
                    session_id,
                } => (*revision - start, session_id.0.clone()),
            })
            .collect();

        assert_eq!(
            (seen, changes.revision - start),
            (
                vec![
                    (2, ids[1].0.clone()),
                    (3, ids[2].0.clone()),
                    (4, ids[0].0.clone())
                ],
                4
            )
        );
    }

    #[test]
    fn too_many_changes_should_ask_for_a_reread() {
        let mut db = Db::open_in_memory().unwrap();
        seed(&mut db, 3);

        assert_eq!(db.list_changes_since(0, 2).unwrap().changes, None);
    }

    /// The rule of `docs/ipc.md`: keep the highest revision received; after
    /// a break, the list is unchanged exactly when the engine reports that
    /// revision. Checked for every prefix of the announced changes.
    #[test]
    fn losing_any_suffix_of_the_changes_should_be_detected_after_reconnecting() {
        let mut db = Db::open_in_memory().unwrap();
        let ids = seed(&mut db, 3);
        let first_page = db.session_summaries(&SummaryFilter::default()).unwrap();
        // X changes at r+1, Y at r+2, X again at r+3, Z is deleted at r+4.
        db.set_session_pinned(&ids[0], true).unwrap();
        db.set_session_pinned(&ids[1], true).unwrap();
        db.set_custom_title(&ids[0], Some("x")).unwrap();
        db.delete_session(&ids[2]).unwrap();
        let announced = db
            .list_changes_since(first_page.revision, 100)
            .unwrap()
            .changes
            .unwrap();
        let now = db.list_revision().unwrap();

        for received in 0..=announced.len() {
            let newest = announced[..received]
                .iter()
                .map(ListChange::revision)
                .fold(first_page.revision, u64::max);
            let complete = received == announced.len();
            assert_eq!(
                newest == now,
                complete,
                "after {received} of {} changes",
                announced.len()
            );
        }
    }

    #[test]
    fn hidden_fields_should_not_move_the_revision() {
        let mut db = Db::open_in_memory().unwrap();
        let id = seed(&mut db, 1).remove(0);
        db.set_custom_title(&id, Some("mine")).unwrap();
        let before = db.list_revision().unwrap();

        db.set_session_title(&id, "automatic").unwrap();
        db.set_transcript_path(&id, r"C:	.jsonl").unwrap();

        assert_eq!(db.list_revision().unwrap(), before);
    }
}

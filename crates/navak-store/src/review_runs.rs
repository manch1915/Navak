//! Reviews of a diff by two agents: `review_runs` and `review_findings`.
//!
//! The two tables are created when the database opens (`CREATE TABLE IF NOT EXISTS`),
//! outside the numbered schema steps of [`crate::migrate`]. A numbered step would raise
//! `user_version`, and an engine older than that step refuses the whole database
//! (`SchemaTooNew`); tables it does not know it simply never reads. Deleting a session
//! deletes its reviews through the foreign keys, in an older engine too, since the
//! constraint is part of the table. A later change of these tables needs tables of
//! new names (or a numbered step, with its cost).
//!
//! Kept small on purpose: at most [`MAX_RUNS_PER_SESSION`] runs per session (older
//! finished ones go first), each with at most two agents' findings of bounded size.

use navak_core::model::{AgentKind, SessionId, Timestamp};
use navak_core::provider::ProviderId;
use navak_core::review_run::{
    FindingStatus, ReviewDiff, ReviewFinding, ReviewNote, ReviewProviders, ReviewRun, ReviewSide,
    ReviewStage, ReviewState, ReviewerPick, Severity, Verdict,
};
use rusqlite::{Connection, OptionalExtension as _, Row, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::db::Db;
use crate::error::{Error, Result};

/// Runs kept per session; the oldest finished ones are deleted past it.
pub const MAX_RUNS_PER_SESSION: usize = 20;

/// Most runs one listing returns.
pub const MAX_RUNS_LISTED: usize = 100;

const TABLES: &str = r"
CREATE TABLE IF NOT EXISTS review_runs (
    id          TEXT PRIMARY KEY,
    session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    -- The estimate the run was started with: starting it again finds this run.
    estimate_id TEXT NOT NULL UNIQUE,
    target      TEXT NOT NULL,
    base        TEXT,
    agent_a     TEXT NOT NULL,
    agent_b     TEXT NOT NULL,
    state       TEXT NOT NULL,
    stage       TEXT NOT NULL,
    files       INTEGER NOT NULL,
    diff_chars  INTEGER NOT NULL,
    notes       TEXT NOT NULL DEFAULT '[]',
    created_at  INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS review_runs_session ON review_runs(session_id, created_at DESC);
CREATE INDEX IF NOT EXISTS review_runs_running ON review_runs(state) WHERE state = 'running';
CREATE TABLE IF NOT EXISTS review_findings (
    run_id    TEXT NOT NULL REFERENCES review_runs(id) ON DELETE CASCADE,
    id        TEXT NOT NULL,
    position  INTEGER NOT NULL,
    side      TEXT NOT NULL,
    file      TEXT NOT NULL,
    line      INTEGER NOT NULL,
    severity  TEXT NOT NULL,
    scenario  TEXT NOT NULL,
    reproduce TEXT NOT NULL,
    verdict   TEXT,
    evidence  TEXT,
    PRIMARY KEY (run_id, id)
) WITHOUT ROWID;
";

/// Columns added after the tables were first made (protocol 1.33): the provider and the
/// model of each side, and whether both sides ran on one provider. An engine that does
/// not know them never opens the database: schema step 10 already makes it refuse.
const PROVIDER_COLUMNS: [(&str, &str); 5] = [
    ("provider_a", "TEXT"),
    ("model_a", "TEXT"),
    ("provider_b", "TEXT"),
    ("model_b", "TEXT"),
    ("single_provider", "INTEGER NOT NULL DEFAULT 0"),
];

/// Creates the tables when they are missing; see the module's documentation.
pub(crate) fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(TABLES)?;
    for (column, kind) in PROVIDER_COLUMNS {
        let present: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('review_runs') WHERE name = ?1)",
            [column],
            |row| row.get(0),
        )?;
        if !present {
            conn.execute_batch(&format!(
                "ALTER TABLE review_runs ADD COLUMN {column} {kind};"
            ))?;
        }
    }
    Ok(())
}

/// A run about to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReviewRun {
    /// Its id.
    pub id: String,
    /// The session.
    pub session_id: SessionId,
    /// The estimate it starts from; one run per estimate.
    pub estimate_id: String,
    /// Which changes.
    pub target: ReviewDiff,
    /// The base revision, for [`ReviewDiff::Base`].
    pub base: Option<String>,
    /// The agent that looks for findings first.
    pub agent_a: AgentKind,
    /// The other agent.
    pub agent_b: AgentKind,
    /// The provider and model of each side; `None`: the built-in providers of the two
    /// agents with their default models.
    pub providers: Option<ReviewProviders>,
    /// Files in the diff.
    pub files: u32,
    /// Characters in the diff.
    pub diff_chars: u64,
    /// When it starts.
    pub created_at: Timestamp,
}

/// A verdict to store on a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredVerdict {
    /// The finding.
    pub finding_id: String,
    /// The verdict.
    pub verdict: Verdict,
    /// What it rests on; empty for none.
    pub evidence: String,
}

/// The stored word of a model enum: its serde name.
fn word<T: Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => Ok(text),
        Ok(other) => Err(Error::Encode(format!("not a word: {other}"))),
        Err(err) => Err(Error::Encode(err.to_string())),
    }
}

fn read_word<T: DeserializeOwned>(row: &Row<'_>, idx: usize) -> rusqlite::Result<T> {
    let text: String = row.get(idx)?;
    serde_json::from_value(serde_json::Value::String(text.clone())).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            idx,
            rusqlite::types::Type::Text,
            format!("unknown value {text:?}").into(),
        )
    })
}

const RUN_COLUMNS: &str = "r.id, r.session_id, r.target, r.base, r.agent_a, r.agent_b, r.state,
    r.stage, r.files, r.diff_chars, r.notes, r.created_at, r.finished_at,
    (SELECT COUNT(*) FROM review_findings f WHERE f.run_id = r.id),
    (SELECT COUNT(*) FROM review_findings f WHERE f.run_id = r.id AND f.verdict = 'VALID'),
    r.provider_a, r.model_a, r.provider_b, r.model_b, r.single_provider";

/// The sides of a run as stored: a column left NULL is the built-in provider of the
/// side's agent, or its default model. A run stored before the columns existed has
/// none of them.
fn providers_from_row(
    row: &Row<'_>,
    agent_a: AgentKind,
    agent_b: AgentKind,
) -> rusqlite::Result<Option<ReviewProviders>> {
    let provider_a = crate::codec::provider_column(row, 15)?;
    let model_a: Option<String> = row.get(16)?;
    let provider_b = crate::codec::provider_column(row, 17)?;
    let model_b: Option<String> = row.get(18)?;
    let single_provider: bool = row.get(19)?;
    if provider_a.is_none()
        && model_a.is_none()
        && provider_b.is_none()
        && model_b.is_none()
        && !single_provider
    {
        return Ok(None);
    }
    Ok(Some(ReviewProviders {
        a: ReviewerPick {
            provider: provider_a.unwrap_or_else(|| ProviderId::builtin(agent_a)),
            model: model_a,
        },
        b: ReviewerPick {
            provider: provider_b.unwrap_or_else(|| ProviderId::builtin(agent_b)),
            model: model_b,
        },
        single_provider,
    }))
}

/// The stored form of one side's provider: NULL for the built-in provider of its agent.
fn stored_provider(pick: &ReviewerPick, agent: AgentKind) -> Option<&str> {
    (pick.provider != ProviderId::builtin(agent)).then(|| pick.provider.as_str())
}

fn run_from_row(row: &Row<'_>) -> rusqlite::Result<ReviewRun> {
    let notes: String = row.get(10)?;
    let findings: i64 = row.get(13)?;
    let confirmed: i64 = row.get(14)?;
    let findings = u32::try_from(findings).unwrap_or(u32::MAX);
    let confirmed = u32::try_from(confirmed).unwrap_or(u32::MAX);
    let agent_a: AgentKind = read_word(row, 4)?;
    let agent_b: AgentKind = read_word(row, 5)?;
    Ok(ReviewRun {
        id: row.get(0)?,
        session_id: SessionId(row.get(1)?),
        target: read_word(row, 2)?,
        base: row.get(3)?,
        agent_a,
        agent_b,
        provider: providers_from_row(row, agent_a, agent_b)?,
        state: read_word(row, 6)?,
        stage: read_word(row, 7)?,
        files: row.get(8)?,
        diff_chars: u64::try_from(row.get::<_, i64>(9)?).unwrap_or(0),
        findings,
        confirmed,
        needs_check: findings.saturating_sub(confirmed),
        // Notes this build cannot read are left out rather than failing the run.
        notes: serde_json::from_str(&notes).unwrap_or_default(),
        created_at: row.get(11)?,
        finished_at: row.get(12)?,
    })
}

fn finding_from_row(row: &Row<'_>) -> rusqlite::Result<ReviewFinding> {
    let verdict: Option<Verdict> = match row.get::<_, Option<String>>(7)? {
        Some(_) => Some(read_word(row, 7)?),
        None => None,
    };
    let status = FindingStatus::of(verdict);
    let side: ReviewSide = read_word(row, 1)?;
    let severity: Severity = read_word(row, 4)?;
    Ok(ReviewFinding {
        id: row.get(0)?,
        side,
        file: row.get(2)?,
        line: row.get(3)?,
        severity,
        scenario: row.get(5)?,
        reproduce: row.get(6)?,
        verdict,
        evidence: row.get::<_, Option<String>>(8)?.filter(|e| !e.is_empty()),
        status,
        needs_check: status.needs_check(),
    })
}

impl Db {
    /// Starts a run, or finds the one already started from the same estimate. Returns
    /// the run and whether it was made now. Runs of the session past
    /// [`MAX_RUNS_PER_SESSION`] go, oldest finished first.
    ///
    /// # Errors
    /// [`Error::SessionNotFound`] for an unknown session, or a database error.
    pub fn create_review_run(&mut self, new: &NewReviewRun) -> Result<(ReviewRun, bool)> {
        if let Some(found) = self.review_run_of_estimate(&new.estimate_id)? {
            return Ok((found, false));
        }
        self.session(&new.session_id)?;
        let sides = new.providers.as_ref();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO review_runs (id, session_id, estimate_id, target, base, agent_a,
                 agent_b, state, stage, files, diff_chars, created_at, provider_a, model_a,
                 provider_b, model_b, single_provider)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'running', 'find', ?8, ?9, ?10, ?11, ?12,
                 ?13, ?14, ?15)",
            params![
                new.id,
                new.session_id.as_str(),
                new.estimate_id,
                word(&new.target)?,
                new.base,
                word(&new.agent_a)?,
                word(&new.agent_b)?,
                new.files,
                i64::try_from(new.diff_chars).unwrap_or(i64::MAX),
                new.created_at,
                sides.and_then(|s| stored_provider(&s.a, new.agent_a)),
                sides.and_then(|s| s.a.model.as_deref()),
                sides.and_then(|s| stored_provider(&s.b, new.agent_b)),
                sides.and_then(|s| s.b.model.as_deref()),
                sides.is_some_and(|s| s.single_provider),
            ],
        )?;
        tx.execute(
            "DELETE FROM review_runs WHERE id IN (
                 SELECT id FROM review_runs
                  WHERE session_id = ?1 AND state <> 'running'
                  ORDER BY created_at DESC, id DESC
                  LIMIT -1 OFFSET ?2)",
            params![
                new.session_id.as_str(),
                i64::try_from(MAX_RUNS_PER_SESSION.saturating_sub(1)).unwrap_or(i64::MAX)
            ],
        )?;
        tx.commit()?;
        Ok((self.review_run(&new.id)?, true))
    }

    /// The run started from `estimate_id`, if any.
    ///
    /// # Errors
    /// A database error.
    pub fn review_run_of_estimate(&self, estimate_id: &str) -> Result<Option<ReviewRun>> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT {RUN_COLUMNS} FROM review_runs r WHERE r.estimate_id = ?1"
            ))?
            .query_row([estimate_id], run_from_row)
            .optional()?)
    }

    /// A run.
    ///
    /// # Errors
    /// [`Error::ReviewNotFound`], or a database error.
    pub fn review_run(&self, id: &str) -> Result<ReviewRun> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {RUN_COLUMNS} FROM review_runs r WHERE r.id = ?1"
            ))?
            .query_row([id], run_from_row)
            .optional()?
            .ok_or_else(|| Error::ReviewNotFound(id.to_owned()))
    }

    /// The findings of a run, agent A's first, each side in the order reported.
    ///
    /// # Errors
    /// [`Error::ReviewNotFound`], or a database error.
    pub fn review_findings(&self, id: &str) -> Result<Vec<ReviewFinding>> {
        self.review_run(id)?;
        let mut statement = self.conn.prepare_cached(
            "SELECT id, side, file, line, severity, scenario, reproduce, verdict, evidence
               FROM review_findings WHERE run_id = ?1 ORDER BY side, position",
        )?;
        let rows = statement.query_map([id], finding_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Runs, newest first: of one session, or of all; at most `limit` (and
    /// [`MAX_RUNS_LISTED`]).
    ///
    /// # Errors
    /// A database error.
    pub fn review_runs(&self, session: Option<&SessionId>, limit: usize) -> Result<Vec<ReviewRun>> {
        let limit = i64::try_from(limit.min(MAX_RUNS_LISTED)).unwrap_or(0);
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {RUN_COLUMNS} FROM review_runs r
              WHERE ?1 IS NULL OR r.session_id = ?1
              ORDER BY r.created_at DESC, r.id DESC LIMIT ?2"
        ))?;
        let rows =
            statement.query_map(params![session.map(SessionId::as_str), limit], run_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Moves a running run to `stage`. Returns whether it still ran.
    ///
    /// # Errors
    /// A database error.
    pub fn set_review_stage(&mut self, id: &str, stage: ReviewStage) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE review_runs SET stage = ?2 WHERE id = ?1 AND state = 'running'",
            params![id, word(&stage)?],
        )?;
        Ok(changed > 0)
    }

    /// Adds findings to a running run, after those it has; ids must be new in the run.
    /// Returns whether the run still ran (nothing is added to a finished one).
    ///
    /// # Errors
    /// A database error (an id already used included).
    pub fn add_review_findings(&mut self, id: &str, findings: &[ReviewFinding]) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let running: bool = tx
            .query_row(
                "SELECT state = 'running' FROM review_runs WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !running {
            return Ok(false);
        }
        let first: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM review_findings WHERE run_id = ?1",
            [id],
            |row| row.get(0),
        )?;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO review_findings (run_id, id, position, side, file, line, severity,
                     scenario, reproduce, verdict, evidence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?;
            for (offset, finding) in (0_i64..).zip(findings) {
                insert.execute(params![
                    id,
                    finding.id,
                    first + offset,
                    word(&finding.side)?,
                    finding.file,
                    finding.line,
                    word(&finding.severity)?,
                    finding.scenario,
                    finding.reproduce,
                    finding.verdict.as_ref().map(word).transpose()?,
                    finding.evidence,
                ])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Sets verdicts on findings of a running run. Returns whether it still ran.
    ///
    /// # Errors
    /// A database error.
    pub fn set_review_verdicts(&mut self, id: &str, verdicts: &[StoredVerdict]) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let running: bool = tx
            .query_row(
                "SELECT state = 'running' FROM review_runs WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(false);
        if !running {
            return Ok(false);
        }
        {
            let mut update = tx.prepare_cached(
                "UPDATE review_findings SET verdict = ?3, evidence = ?4
                  WHERE run_id = ?1 AND id = ?2",
            )?;
            for verdict in verdicts {
                update.execute(params![
                    id,
                    verdict.finding_id,
                    word(&verdict.verdict)?,
                    verdict.evidence
                ])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Adds notes to a run.
    ///
    /// # Errors
    /// [`Error::ReviewNotFound`], or a database error.
    pub fn add_review_notes(&mut self, id: &str, notes: &[ReviewNote]) -> Result<()> {
        if notes.is_empty() {
            return Ok(());
        }
        let mut all = self.review_run(id)?.notes;
        all.extend_from_slice(notes);
        let text = serde_json::to_string(&all).map_err(|err| Error::Encode(err.to_string()))?;
        self.conn.execute(
            "UPDATE review_runs SET notes = ?2 WHERE id = ?1",
            params![id, text],
        )?;
        Ok(())
    }

    /// Ends a running run with `state` at `at`. Returns the run, and whether this call
    /// ended it (a run that had already ended keeps its state).
    ///
    /// # Errors
    /// [`Error::ReviewNotFound`], or a database error.
    pub fn finish_review_run(
        &mut self,
        id: &str,
        state: ReviewState,
        at: Timestamp,
    ) -> Result<(ReviewRun, bool)> {
        let changed = self.conn.execute(
            "UPDATE review_runs SET state = ?2, stage = 'done', finished_at = ?3
              WHERE id = ?1 AND state = 'running'",
            params![id, word(&state)?, at],
        )?;
        Ok((self.review_run(id)?, changed > 0))
    }

    /// Ends every run still marked running: at engine start, they belong to an engine
    /// that is gone. Returns how many.
    ///
    /// # Errors
    /// A database error.
    pub fn cancel_running_reviews(&mut self, at: Timestamp) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE review_runs SET state = 'cancelled', stage = 'done', finished_at = ?1
              WHERE state = 'running'",
            [at],
        )?)
    }
}

#[cfg(test)]
mod tests {
    use navak_core::review_run::NoteKind;

    use super::*;
    use crate::sessions::tests::new_session;

    fn new_run(session: &SessionId, n: i64) -> NewReviewRun {
        NewReviewRun {
            id: format!("run-{n}"),
            session_id: session.clone(),
            estimate_id: format!("est-{n}"),
            target: ReviewDiff::Base,
            base: Some("abc123".to_owned()),
            agent_a: AgentKind::Claude,
            agent_b: AgentKind::Codex,
            files: 2,
            diff_chars: 1234,
            created_at: n,
            providers: None,
        }
    }

    #[test]
    fn a_run_on_one_provider_should_keep_both_sides_and_an_old_table_should_gain_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let session = {
            let mut db = Db::open(&path).unwrap();
            let session = db.create_session(&new_session(r"C:\p")).unwrap().id;
            db.create_review_run(&new_run(&session, 1)).unwrap();
            session
        };
        // What an engine of protocol 1.32 left: the table without the new columns.
        {
            let conn = Connection::open(&path).unwrap();
            for (column, _) in PROVIDER_COLUMNS {
                conn.execute_batch(&format!("ALTER TABLE review_runs DROP COLUMN {column};"))
                    .unwrap();
            }
        }
        let provider = ProviderId::parse("p-deepseek").unwrap();

        let mut db = Db::open(&path).unwrap();
        let old = db.review_run("run-1").unwrap();
        let sides = ReviewProviders {
            a: ReviewerPick {
                provider: provider.clone(),
                model: Some("deepseek-pro".to_owned()),
            },
            b: ReviewerPick {
                provider,
                model: Some("deepseek-flash".to_owned()),
            },
            single_provider: true,
        };
        let builtin = ReviewProviders {
            a: ReviewerPick {
                provider: ProviderId::builtin(AgentKind::Claude),
                model: Some("opus".to_owned()),
            },
            b: ReviewerPick {
                provider: ProviderId::builtin(AgentKind::Codex),
                model: None,
            },
            single_provider: false,
        };
        let (run, _) = db
            .create_review_run(&NewReviewRun {
                agent_b: AgentKind::Claude,
                providers: Some(sides.clone()),
                ..new_run(&session, 2)
            })
            .unwrap();
        let (own, _) = db
            .create_review_run(&NewReviewRun {
                providers: Some(builtin.clone()),
                ..new_run(&session, 3)
            })
            .unwrap();
        let stored_a: Option<String> = db
            .conn
            .query_row(
                "SELECT provider_a FROM review_runs WHERE id = 'run-3'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(old.provider, None);
        assert_eq!(run.provider, Some(sides));
        assert_eq!((own.provider, stored_a), (Some(builtin), None));
    }

    fn finding(id: &str, side: ReviewSide, line: u32) -> ReviewFinding {
        ReviewFinding {
            id: id.to_owned(),
            side,
            file: "src/lib.rs".to_owned(),
            line,
            severity: Severity::High,
            scenario: "s".to_owned(),
            reproduce: "r".to_owned(),
            verdict: None,
            evidence: None,
            status: FindingStatus::Unchecked,
            needs_check: true,
        }
    }

    #[test]
    fn a_run_should_keep_findings_verdicts_and_notes_across_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let session = {
            let mut db = Db::open(&path).unwrap();
            let session = db.create_session(&new_session(r"C:\p")).unwrap().id;
            let (run, created) = db.create_review_run(&new_run(&session, 1)).unwrap();
            assert!(created);
            assert_eq!(
                (run.state, run.stage),
                (ReviewState::Running, ReviewStage::Find)
            );
            db.add_review_findings(
                "run-1",
                &[
                    finding("A1", ReviewSide::A, 3),
                    finding("A2", ReviewSide::A, 9),
                ],
            )
            .unwrap();
            db.set_review_stage("run-1", ReviewStage::Verify).unwrap();
            db.add_review_findings("run-1", &[finding("B1", ReviewSide::B, 1)])
                .unwrap();
            db.set_review_verdicts(
                "run-1",
                &[
                    StoredVerdict {
                        finding_id: "A1".to_owned(),
                        verdict: Verdict::Valid,
                        evidence: "src/lib.rs:3".to_owned(),
                    },
                    StoredVerdict {
                        finding_id: "A2".to_owned(),
                        verdict: Verdict::Invalid,
                        evidence: "checked at line 2".to_owned(),
                    },
                ],
            )
            .unwrap();
            db.add_review_notes(
                "run-1",
                &[ReviewNote {
                    side: ReviewSide::B,
                    stage: ReviewStage::Verify,
                    kind: NoteKind::OutsideDiff,
                    count: 2,
                }],
            )
            .unwrap();
            db.finish_review_run("run-1", ReviewState::Done, 50)
                .unwrap();
            session
        };

        let db = Db::open(&path).unwrap();
        let run = db.review_run("run-1").unwrap();
        let findings = db.review_findings("run-1").unwrap();

        assert_eq!(
            (
                run.state,
                run.stage,
                run.findings,
                run.confirmed,
                run.needs_check
            ),
            (ReviewState::Done, ReviewStage::Done, 3, 1, 2)
        );
        assert_eq!(run.finished_at, Some(50));
        assert_eq!(run.notes.len(), 1);
        assert_eq!(run.session_id, session);
        let rows: Vec<(&str, Option<Verdict>, FindingStatus)> = findings
            .iter()
            .map(|f| (f.id.as_str(), f.verdict, f.status))
            .collect();
        assert_eq!(
            rows,
            [
                ("A1", Some(Verdict::Valid), FindingStatus::Confirmed),
                ("A2", Some(Verdict::Invalid), FindingStatus::Disputed),
                ("B1", None, FindingStatus::Unchecked),
            ]
        );
    }

    #[test]
    fn the_same_estimate_should_find_the_first_run() {
        let mut db = Db::open_in_memory().unwrap();
        let session = db.create_session(&new_session(r"C:\p")).unwrap().id;
        let (first, made) = db.create_review_run(&new_run(&session, 1)).unwrap();
        let mut again = new_run(&session, 1);
        again.id = "run-other".to_owned();

        let (second, made_again) = db.create_review_run(&again).unwrap();

        assert!(made && !made_again);
        assert_eq!(second.id, first.id);
        assert_eq!(db.review_runs(Some(&session), 10).unwrap().len(), 1);
    }

    #[test]
    fn a_finished_run_should_take_no_more_changes() {
        let mut db = Db::open_in_memory().unwrap();
        let session = db.create_session(&new_session(r"C:\p")).unwrap().id;
        db.create_review_run(&new_run(&session, 1)).unwrap();
        let (_, ended) = db
            .finish_review_run("run-1", ReviewState::Cancelled, 5)
            .unwrap();

        let added = db
            .add_review_findings("run-1", &[finding("A1", ReviewSide::A, 1)])
            .unwrap();
        let (run, ended_again) = db.finish_review_run("run-1", ReviewState::Done, 6).unwrap();

        assert!(ended && !added && !ended_again);
        assert_eq!((run.state, run.findings), (ReviewState::Cancelled, 0));
    }

    #[test]
    fn runs_should_be_bounded_per_session_and_go_with_it() {
        let mut db = Db::open_in_memory().unwrap();
        let session = db.create_session(&new_session(r"C:\p")).unwrap().id;
        for n in 0..(MAX_RUNS_PER_SESSION as i64 + 5) {
            db.create_review_run(&new_run(&session, n)).unwrap();
            db.add_review_findings(&format!("run-{n}"), &[finding("A1", ReviewSide::A, 1)])
                .unwrap();
            db.finish_review_run(&format!("run-{n}"), ReviewState::Done, n)
                .unwrap();
        }

        let kept = db.review_runs(Some(&session), 1000).unwrap();
        assert_eq!(kept.len(), MAX_RUNS_PER_SESSION);
        assert_eq!(kept[0].id, format!("run-{}", MAX_RUNS_PER_SESSION + 4));
        assert!(matches!(
            db.review_findings("run-0"),
            Err(Error::ReviewNotFound(_))
        ));

        db.delete_session(&session).unwrap();
        assert!(db.review_runs(None, 10).unwrap().is_empty());
        let orphans: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM review_findings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(orphans, 0);
    }

    #[test]
    fn runs_left_running_should_end_cancelled_at_start() {
        let mut db = Db::open_in_memory().unwrap();
        let session = db.create_session(&new_session(r"C:\p")).unwrap().id;
        db.create_review_run(&new_run(&session, 1)).unwrap();

        assert_eq!(db.cancel_running_reviews(9).unwrap(), 1);
        assert_eq!(
            db.review_run("run-1").unwrap().state,
            ReviewState::Cancelled
        );
    }

    #[test]
    fn an_older_engine_should_still_open_a_database_with_review_tables() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("navak.db");
        let version = {
            let mut db = Db::open(&path).unwrap();
            let session = db.create_session(&new_session(r"C:\p")).unwrap().id;
            db.create_review_run(&new_run(&session, 1)).unwrap();
            db.schema_version().unwrap()
        };

        // An engine of the same numbered schema without the tables in its code: the
        // version did not move, so it opens the file and never reads the tables.
        let mut conn = rusqlite::Connection::open(&path).unwrap();
        crate::migrate::migrate(&mut conn, crate::migrate::MIGRATIONS).unwrap();

        assert_eq!(version, crate::migrate::current_version());
    }
}

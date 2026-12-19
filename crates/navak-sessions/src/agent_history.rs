//! Reading a session's feed from the agent's own history, the same way for
//! every agent ([`AgentHistory`]).
//!
//! Claude Code keeps each conversation in a transcript file Navak reads
//! itself ([`ClaudeHistory`]); Codex keeps its threads itself and is asked
//! through its process ([`CodexHistory`]): the session's live one, or a
//! short-lived one while the session sleeps. A cursor is opaque to the
//! caller: each reader marks its own with a letter and refuses the other's.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use navak_agents::claude::transcript;
use navak_agents::codex::history::{Page, PageQuery};
use navak_core::event::FeedItem;
use navak_core::model::Session;

use crate::agent::{AgentError, AgentSpawner, BoxFuture, ProcessControl};

/// Prefix of a Claude Code cursor: `b<offset>-<fingerprint>`, a byte offset
/// where a line starts and [`transcript::fingerprint`] of the file there.
const CLAUDE_CURSOR_PREFIX: &str = "b";

/// Prefix of a Codex cursor: `c<Codex's own cursor>`.
const CODEX_CURSOR_PREFIX: &str = "c";

/// One page of a session's feed, oldest first.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPage {
    /// The items of the page.
    pub items: Vec<FeedItem>,
    /// The cursor of the page before this one; `None` at the start.
    pub before: Option<String>,
}

/// What a page is asked for.
#[derive(Clone)]
pub struct HistoryRequest {
    /// The session, as stored.
    pub session: Session,
    /// The `before` of the newer page; the newest page without one.
    pub cursor: Option<String>,
    /// Items at most.
    pub limit: usize,
    /// The session's live process, when it has one.
    pub live: Option<Arc<dyn ProcessControl>>,
}

impl std::fmt::Debug for HistoryRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryRequest")
            .field("session", &self.session.id)
            .field("cursor", &self.cursor)
            .field("limit", &self.limit)
            .field("live", &self.live.is_some())
            .finish()
    }
}

/// Why a page could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HistoryError {
    /// The cursor is not one this agent's reader made.
    #[error("not a cursor of this transcript: {0:?}")]
    BadCursor(String),
    /// The cursor points into history that changed or is gone; the newest
    /// page has to be read again.
    #[error("{0}")]
    Stale(&'static str),
    /// The agent could not be asked.
    #[error("{0}")]
    Unavailable(String),
    /// The history could not be read.
    #[error("{0}")]
    Read(String),
}

/// Reads pages of a session's feed from one agent's history.
pub trait AgentHistory: Send + Sync + 'static {
    /// The page before `request.cursor`. `Ok(None)` while the session has
    /// no history yet (the agent has not named its conversation, or not
    /// written it).
    fn page(
        &self,
        request: HistoryRequest,
    ) -> BoxFuture<'static, Result<Option<HistoryPage>, HistoryError>>;
}

/// The history of an agent Navak does not read back (an ACP agent): none.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct NoHistory;

impl AgentHistory for NoHistory {
    fn page(
        &self,
        request: HistoryRequest,
    ) -> BoxFuture<'static, Result<Option<HistoryPage>, HistoryError>> {
        let _ = request;
        Box::pin(async { Ok(None) })
    }
}

/// Claude Code's history: the transcript file of the conversation, under
/// the CLI's projects directory.
#[derive(Debug, Clone)]
pub struct ClaudeHistory {
    projects_dir: Option<PathBuf>,
}

impl ClaudeHistory {
    /// Reads under `projects_dir`, or the CLI's default without it.
    pub fn new(projects_dir: Option<PathBuf>) -> Self {
        Self { projects_dir }
    }

    /// The transcript file of `session`, when there is one.
    pub fn file_of(&self, session: &Session) -> Option<PathBuf> {
        let dir = self
            .projects_dir
            .clone()
            .or_else(navak_agents::claude::history::default_projects_dir)?;
        let agent_id = session.agent_session_id.as_deref()?;
        let known = session.transcript_path.as_deref().map(Path::new);
        transcript::locate(&dir, known, &session.cwd, agent_id)
    }
}

impl AgentHistory for ClaudeHistory {
    fn page(
        &self,
        request: HistoryRequest,
    ) -> BoxFuture<'static, Result<Option<HistoryPage>, HistoryError>> {
        let reader = self.clone();
        Box::pin(async move {
            let cursor = request
                .cursor
                .as_deref()
                .map(parse_claude_cursor)
                .transpose()?;
            // File reading stays off the async workers.
            tokio::task::spawn_blocking(move || {
                let Some(path) = reader.file_of(&request.session) else {
                    return match cursor {
                        Some(_) => Err(HistoryError::Stale(
                            "the transcript this cursor points into is gone; reload the newest page",
                        )),
                        None => Ok(None),
                    };
                };
                read_checked(&path, cursor, request.limit).map(Some)
            })
            .await
            .map_err(|err| HistoryError::Read(format!("transcript reader failed: {err}")))?
        })
    }
}

fn parse_claude_cursor(cursor: &str) -> Result<(u64, u64), HistoryError> {
    cursor
        .strip_prefix(CLAUDE_CURSOR_PREFIX)
        .and_then(|rest| rest.split_once('-'))
        .and_then(|(offset, print)| {
            Some((offset.parse().ok()?, u64::from_str_radix(print, 16).ok()?))
        })
        .ok_or_else(|| HistoryError::BadCursor(cursor.to_owned()))
}

/// Reads the page before `cursor` after checking the cursor still points
/// into the file it came from.
fn read_checked(
    path: &Path,
    cursor: Option<(u64, u64)>,
    limit: usize,
) -> Result<HistoryPage, HistoryError> {
    let failed =
        |err: std::io::Error| HistoryError::Read(format!("cannot read the transcript: {err}"));
    if let Some((offset, expected)) = cursor
        && transcript::fingerprint(path, offset).map_err(failed)? != Some(expected)
    {
        return Err(HistoryError::Stale(
            "the transcript changed under this cursor; reload the newest page",
        ));
    }
    let page =
        transcript::read_page(path, cursor.map(|(offset, _)| offset), limit).map_err(failed)?;
    let before = match page.before {
        Some(offset) => transcript::fingerprint(path, offset)
            .map_err(failed)?
            .map(|print| format!("{CLAUDE_CURSOR_PREFIX}{offset}-{print:016x}")),
        None => None,
    };
    Ok(HistoryPage {
        items: page.items,
        before,
    })
}

/// Codex's history: asked of Codex itself, through the session's live
/// process or a short-lived one started for the read.
#[derive(Clone)]
pub struct CodexHistory {
    spawner: Arc<dyn AgentSpawner>,
    provider_paths: Option<navak_core::paths::Paths>,
}

impl std::fmt::Debug for CodexHistory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexHistory").finish_non_exhaustive()
    }
}

impl CodexHistory {
    /// Reads through `spawner` while a session sleeps.
    pub fn new(spawner: Arc<dyn AgentSpawner>) -> Self {
        Self {
            spawner,
            provider_paths: None,
        }
    }

    pub(crate) fn with_paths(mut self, paths: Option<navak_core::paths::Paths>) -> Self {
        self.provider_paths = paths;
        self
    }

    /// A page in Codex's own form: from `live`, or, without it or once it
    /// is gone, from the same session's on-disk thread.
    pub(crate) async fn codex_page(
        &self,
        live: Option<Arc<dyn ProcessControl>>,
        session: &Session,
        query: PageQuery,
    ) -> Result<Page, AgentError> {
        if let Some(control) = live {
            match control.history_page(query.clone()).await {
                Ok(page) => return Ok(page),
                // The process went away meanwhile: read without it.
                Err(AgentError::SessionClosed) => {}
                Err(err) => return Err(err),
            }
        }
        let cwd = PathBuf::from(&session.cwd);
        if session.provider.as_ref().is_some_and(|id| id.is_custom()) {
            let paths = self.provider_paths.as_ref().ok_or(AgentError::Unsupported(
                "the private Codex history location is not configured",
            ))?;
            self.spawner
                .codex_provider_history(cwd, paths.responses_home(&session.id), query)
                .await
        } else if session
            .provider
            .as_ref()
            .is_none_or(|id| id.builtin_agent() == Some(session.agent))
        {
            self.spawner.codex_history_in(cwd, None, query).await
        } else {
            Err(AgentError::Unsupported(
                "the session's Codex account is unknown",
            ))
        }
    }
}

impl AgentHistory for CodexHistory {
    fn page(
        &self,
        request: HistoryRequest,
    ) -> BoxFuture<'static, Result<Option<HistoryPage>, HistoryError>> {
        let reader = self.clone();
        Box::pin(async move {
            let cursor = match request.cursor.as_deref() {
                None => None,
                Some(before) => Some(
                    before
                        .strip_prefix(CODEX_CURSOR_PREFIX)
                        .filter(|cursor| navak_agents::codex::history::is_cursor(cursor))
                        .ok_or_else(|| HistoryError::BadCursor(before.to_owned()))?
                        .to_owned(),
                ),
            };
            let Some(thread_id) = request.session.agent_session_id.clone() else {
                return Ok(None);
            };
            let had_cursor = cursor.is_some();
            let query = PageQuery {
                thread_id,
                cursor,
                limit: request.limit,
            };
            let page = reader
                .codex_page(request.live, &request.session, query)
                .await
                .map_err(|err| match err {
                    AgentError::Rpc { .. } if had_cursor => HistoryError::Stale(
                        "Codex no longer knows this cursor; reload the newest page",
                    ),
                    err => HistoryError::Unavailable(format!(
                        "could not read the history from Codex: {err}"
                    )),
                })?;
            Ok(Some(HistoryPage {
                items: page.items,
                before: page
                    .next_cursor
                    .map(|cursor| format!("{CODEX_CURSOR_PREFIX}{cursor}")),
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use navak_agents::codex::history::page_of;
    use navak_agents::codex::{Incoming, RpcId, classify};
    use navak_core::model::{
        AgentKind, JobAccounting, ProjectId, SessionClass, SessionId, SessionOrigin, SessionState,
    };
    use serde_json::Value;

    use super::*;
    use crate::agent::{SpawnOptions, Spawned};

    fn fixture(path: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../navak-agents/tests/fixtures")
            .join(path)
    }

    fn session(agent: AgentKind, agent_id: Option<&str>, transcript: Option<&Path>) -> Session {
        Session {
            provider: None,
            id: SessionId("s".to_owned()),
            agent,
            agent_session_id: agent_id.map(str::to_owned),
            project_id: ProjectId(1),
            cwd: r"C:\work".to_owned(),
            title: "t".to_owned(),
            state: SessionState::Asleep,
            class: SessionClass::Interactive,
            origin: SessionOrigin::Navak,
            model: None,
            effort: None,
            permission_mode: None,
            transcript_path: transcript.map(|p| p.display().to_string()),
            last_error: None,
            failure: None,
            created_at: 1,
            last_activity_at: 1,
            queued: 0,
            mcp_profile: None,
            custom_title: None,
            pinned: false,
            archived: false,
            unread_since: None,
            worktree: None,
            handoff_from: None,
        }
    }

    fn request(session: Session, cursor: Option<&str>, limit: usize) -> HistoryRequest {
        HistoryRequest {
            session,
            cursor: cursor.map(str::to_owned),
            limit,
            live: None,
        }
    }

    /// A projects directory holding the recorded transcript.
    fn claude_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("C--work").join("conversation.jsonl");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::copy(fixture("claude/transcript/session.jsonl"), &file).unwrap();
        (dir, file)
    }

    #[tokio::test]
    async fn claude_pages_should_walk_the_transcript_back_to_its_start() {
        let (dir, file) = claude_dir();
        let reader = ClaudeHistory::new(Some(dir.path().to_path_buf()));
        let stored = session(AgentKind::Claude, Some("conversation"), Some(&file));

        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = reader
                .page(request(stored.clone(), cursor.as_deref(), 2))
                .await
                .unwrap()
                .expect("the transcript is there");
            assert!(page.items.len() <= 2);
            seen.splice(0..0, page.items);
            match page.before {
                Some(before) => {
                    assert!(before.starts_with(CLAUDE_CURSOR_PREFIX), "{before}");
                    cursor = Some(before);
                }
                None => break,
            }
        }
        let whole = reader
            .page(request(stored, None, 1000))
            .await
            .unwrap()
            .unwrap();

        assert!(!whole.items.is_empty());
        assert_eq!(seen, whole.items);
        assert_eq!(whole.before, None);
    }

    #[tokio::test]
    async fn a_claude_cursor_should_be_refused_when_foreign_and_stale_when_the_file_changed() {
        let (dir, file) = claude_dir();
        let reader = ClaudeHistory::new(Some(dir.path().to_path_buf()));
        let stored = session(AgentKind::Claude, Some("conversation"), Some(&file));
        let newest = reader
            .page(request(stored.clone(), None, 2))
            .await
            .unwrap()
            .unwrap();
        let cursor = newest.before.expect("older items exist");

        let foreign = reader.page(request(stored.clone(), Some("c123"), 2)).await;
        std::fs::write(&file, "{}\n").unwrap();
        let stale = reader.page(request(stored.clone(), Some(&cursor), 2)).await;
        let unnamed = reader
            .page(request(session(AgentKind::Claude, None, None), None, 2))
            .await;

        assert_eq!(foreign, Err(HistoryError::BadCursor("c123".to_owned())));
        assert!(matches!(stale, Err(HistoryError::Stale(_))), "{stale:?}");
        assert_eq!(unnamed, Ok(None));
    }

    /// The answer Codex gave to our request `id` in a recording.
    fn codex_result(name: &str, id: i64) -> Value {
        std::fs::read_to_string(fixture(&format!("codex/{name}.jsonl")))
            .unwrap()
            .lines()
            .find_map(|line| match classify(line).unwrap() {
                Incoming::Response { id: got, result } if got == RpcId::Number(id) => Some(result),
                _ => None,
            })
            .unwrap()
    }

    fn recorded_page() -> Page {
        page_of(codex_result("history", 4)).unwrap()
    }

    /// A live Codex process: answers from the recording, or is gone.
    #[derive(Debug)]
    struct Live {
        gone: bool,
        asked: Mutex<Vec<PageQuery>>,
    }

    impl ProcessControl for Live {
        fn terminate(&self) -> bool {
            false
        }

        fn accounting(&self) -> Option<JobAccounting> {
            None
        }

        fn hold(&self) -> Option<Arc<dyn ProcessControl>> {
            None
        }

        fn history_page(&self, query: PageQuery) -> BoxFuture<'static, Result<Page, AgentError>> {
            self.asked.lock().unwrap().push(query);
            let gone = self.gone;
            Box::pin(async move {
                if gone {
                    Err(AgentError::SessionClosed)
                } else {
                    Ok(recorded_page())
                }
            })
        }
    }

    /// Starts nothing; reads a sleeping session's page from the recording,
    /// or fails the way Codex refuses an unknown cursor.
    #[derive(Default)]
    struct Sleeping {
        refuse: bool,
        asked: Mutex<Vec<(PathBuf, PageQuery)>>,
    }

    impl AgentSpawner for Sleeping {
        fn spawn(&self, _: SpawnOptions) -> BoxFuture<'static, Result<Spawned, AgentError>> {
            Box::pin(async { Err(AgentError::Unsupported("starting a process")) })
        }

        fn codex_history(
            &self,
            cwd: PathBuf,
            query: PageQuery,
        ) -> BoxFuture<'static, Result<Page, AgentError>> {
            self.asked.lock().unwrap().push((cwd, query));
            let refuse = self.refuse;
            Box::pin(async move {
                if refuse {
                    Err(AgentError::Rpc {
                        code: -32600,
                        message: "unknown cursor".to_owned(),
                    })
                } else {
                    Ok(recorded_page())
                }
            })
        }
    }

    #[tokio::test]
    async fn codex_pages_should_come_from_the_live_process_or_a_short_lived_one() {
        let sleeping = Arc::new(Sleeping::default());
        let reader = CodexHistory::new(Arc::clone(&sleeping) as Arc<dyn AgentSpawner>);
        let stored = session(AgentKind::Codex, Some("thread-1"), None);
        let live = Arc::new(Live {
            gone: false,
            asked: Mutex::new(Vec::new()),
        });
        let gone = Arc::new(Live {
            gone: true,
            asked: Mutex::new(Vec::new()),
        });

        let mut from_live = request(stored.clone(), None, 50);
        from_live.live = Some(Arc::clone(&live) as Arc<dyn ProcessControl>);
        let mut after_exit = request(stored.clone(), None, 50);
        after_exit.live = Some(Arc::clone(&gone) as Arc<dyn ProcessControl>);
        let first = reader.page(from_live).await.unwrap().unwrap();
        let second = reader.page(after_exit).await.unwrap().unwrap();
        let asleep = reader
            .page(request(stored, None, 50))
            .await
            .unwrap()
            .unwrap();

        let recorded = recorded_page();
        assert!(!recorded.items.is_empty());
        for page in [&first, &second, &asleep] {
            assert_eq!(page.items, recorded.items);
            assert_eq!(
                page.before,
                recorded.next_cursor.as_ref().map(|c| format!("c{c}"))
            );
        }
        assert_eq!(live.asked.lock().unwrap()[0].thread_id, "thread-1");
        assert_eq!(gone.asked.lock().unwrap().len(), 1);
        let asked = sleeping.asked.lock().unwrap();
        assert_eq!(asked.len(), 2, "after the exit and while asleep");
        assert_eq!(asked[0].0, PathBuf::from(r"C:\work"));
    }

    #[tokio::test]
    async fn missing_private_paths_never_read_a_responses_thread_from_the_builtin_home() {
        let sleeping = Arc::new(Sleeping::default());
        let reader = CodexHistory::new(sleeping.clone());
        let mut stored = session(AgentKind::Codex, Some("thread-1"), None);
        stored.provider = Some(navak_core::provider::ProviderId::parse("p-removed").unwrap());
        let answer = reader.page(request(stored, None, 5)).await;
        assert!(matches!(answer, Err(HistoryError::Unavailable(_))));
        assert!(sleeping.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_codex_cursor_should_lose_its_mark_and_go_stale_when_codex_forgets_it() {
        let refusing = Arc::new(Sleeping {
            refuse: true,
            ..Sleeping::default()
        });
        let reader = CodexHistory::new(Arc::clone(&refusing) as Arc<dyn AgentSpawner>);
        let stored = session(AgentKind::Codex, Some("thread-1"), None);

        let foreign = reader.page(request(stored.clone(), Some("b1-00"), 5)).await;
        let stale = reader.page(request(stored.clone(), Some("cabc"), 5)).await;
        let newest = reader.page(request(stored, None, 5)).await;
        let unnamed = reader
            .page(request(session(AgentKind::Codex, None, None), None, 5))
            .await;

        assert_eq!(foreign, Err(HistoryError::BadCursor("b1-00".to_owned())));
        assert!(matches!(stale, Err(HistoryError::Stale(_))), "{stale:?}");
        assert_eq!(
            refusing.asked.lock().unwrap()[0].1.cursor.as_deref(),
            Some("abc")
        );
        assert!(
            matches!(newest, Err(HistoryError::Unavailable(_))),
            "{newest:?}"
        );
        assert_eq!(unnamed, Ok(None));
    }
}

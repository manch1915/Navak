//! Searching the text of past sessions: the index in the data folder, the background
//! indexer that keeps it up to date, and the `search.*` methods.
//!
//! - **Lazy.** Nothing is opened at the start. The index opens at the first search or
//!   when the start delay ends, whichever comes first; the writer exists only while a
//!   pass runs and is closed after it, so the engine at rest holds only the reader.
//! - **Background.** Passes run on a blocking thread, never on the threads that answer
//!   calls, one at a time, with pauses (see [`pass`]). A pass after the first picks up
//!   only new, appended, replaced and removed transcripts.
//! - **Masked.** Every text goes through `navak-redact` on its way into the index
//!   (`navak_search::PreparedSession`); without the masking rules nothing is indexed.
//! - **Recoverable.** An index of another schema version or with damaged files is
//!   deleted and built again; `search.rebuild` clears it and builds it again.
//! - **Quiet.** The log gets counts and durations only: no search text, no paths, no
//!   project or session names.

mod history;
mod local;
mod parse;
mod pass;
mod remask;
mod state;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use navak_core::config::SearchConfig;
use navak_core::model::AgentKind;
use navak_ipc::{
    DEFAULT_SEARCH_LIMIT, ErrorCode, MAX_SEARCH_LIMIT, RpcError, SearchHighlight, SearchHit,
    SearchQuery, SearchResults, SearchRole, SearchStatus,
};
use navak_redact::Lang;

use crate::secrets::Masking;
use navak_search::{Query, Role, SearchError, SearchIndex};
use tokio::sync::Notify;

pub(crate) use pass::{HistoryFolders, Sources};
use pass::{Pass, PassError};

/// Why `search.query` and `search.rebuild` are refused when the search is off.
const OFF: &str = "search is off in the settings: set [search] enabled = true in config.toml";

/// The search of an engine; cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct Search {
    inner: Option<Arc<Inner>>,
}

struct Inner {
    /// The index folder.
    dir: PathBuf,
    /// The record of indexed files.
    state_file: PathBuf,
    sources: Sources,
    start_delay: Duration,
    rescan_every: Option<Duration>,
    /// The engine's masking. Nothing is indexed when its rules did not load.
    masking: Masking,
    /// The open index, once opened.
    index: Mutex<Option<Arc<OpenIndex>>>,
    /// Serializes transcript commits, remasking and their matching offset records.
    writer: Mutex<()>,
    remask: remask::Remask,
    history: history::History,
    progress: Mutex<Progress>,
    /// Wakes the indexer: the first search, a rebuild, the engine's stop.
    wake: Notify,
    /// A search or a rebuild asked for the first pass before the delay ended.
    asked: AtomicBool,
    rebuild: AtomicBool,
    stop: AtomicBool,
}

struct OpenIndex {
    index: SearchIndex,
    directory: local::LocalRoot,
    _version: navak_files::PinnedLocalFile,
}

impl std::ops::Deref for OpenIndex {
    type Target = SearchIndex;
    fn deref(&self) -> &SearchIndex {
        &self.index
    }
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner").finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct Progress {
    indexing: bool,
    files: u64,
    last_pass_at: Option<i64>,
    error: Option<String>,
    remask_error: Option<String>,
    retry_cleanup: bool,
}

impl Search {
    /// The search of an engine whose data folder is `data_dir`; off with
    /// `config.enabled` false. `claude_dir` is Claude Code's projects folder as the
    /// history settings name it (`None`: the CLI's default). `extra` names further
    /// configuration folders of the agents, whose history is indexed too. Text is masked
    /// with `masking` before it is indexed, and excerpts again before they are returned.
    pub(crate) fn new(
        config: &SearchConfig,
        data_dir: &std::path::Path,
        claude_dir: Option<PathBuf>,
        extra: Option<HistoryFolders>,
        masking: Masking,
    ) -> Self {
        if !config.enabled {
            tracing::info!("search: off in the settings");
            return Self { inner: None };
        }
        let sources = Sources {
            claude: claude_dir.or_else(navak_agents::claude::history::default_projects_dir),
            codex: config
                .codex_sessions_dir
                .clone()
                .or_else(default_codex_sessions),
            extra,
        };
        if masking.redactor().is_none() {
            tracing::error!("search: the masking rules did not load; nothing will be indexed");
        }
        let rescan_every = match config.rescan_minutes {
            0 => None,
            m => Some(Duration::from_secs(u64::from(m) * 60)),
        };
        let remask = remask::Remask::new(data_dir);
        let progress = Progress {
            remask_error: remask
                .needed()
                .then(|| "search is recovering an interrupted masking pass".into()),
            ..Progress::default()
        };
        let inner = Arc::new(Inner {
            dir: data_dir.join("index"),
            state_file: data_dir.join("index-files.json"),
            sources,
            start_delay: Duration::from_secs(config.start_delay_secs),
            rescan_every,
            masking,
            index: Mutex::new(None),
            writer: Mutex::new(()),
            remask,
            history: history::History::new(data_dir),
            progress: Mutex::new(progress),
            wake: Notify::new(),
            asked: AtomicBool::new(false),
            rebuild: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&inner);
        inner.masking.known().on_growth(move |known| {
            if let Some(inner) = weak.upgrade()
                && (inner.history.inventoried() || !matches!(inner.dir.try_exists(), Ok(false)))
            {
                inner.remask.add(known);
                inner.wake.notify_one();
            }
        });
        Self { inner: Some(inner) }
    }

    /// Starts the indexer; `None` when the search is off.
    pub(crate) fn start(&self) -> Option<tokio::task::JoinHandle<()>> {
        let inner = Arc::clone(self.inner.as_ref()?);
        Some(tokio::spawn(run(inner)))
    }

    /// Asks a running pass to stop at the next file; the engine is stopping.
    pub(crate) fn stop(&self) {
        if let Some(inner) = &self.inner {
            inner.stop.store(true, Ordering::SeqCst);
            inner.wake.notify_one();
        }
    }

    fn on(&self) -> Result<&Arc<Inner>, RpcError> {
        self.inner
            .as_ref()
            .ok_or_else(|| RpcError::new(ErrorCode::Unavailable, OFF))
    }

    /// Builds the IPC reply under one mask revision, including the store lookup.
    pub(crate) async fn query_named(
        &self,
        query: SearchQuery,
        store: &navak_store::Store,
    ) -> Result<SearchResults, RpcError> {
        let known = self.on()?.masking.known();
        for _ in 0..2 {
            let Some((revision, _)) = known.settled_snapshot() else {
                continue;
            };
            let mut results = self.query(query.clone()).await?;
            name_sessions(store, &mut results).await;
            if known
                .settled_snapshot()
                .is_some_and(|(current, _)| current == revision)
            {
                return Ok(results);
            }
        }
        Err(RpcError::conflict(
            "search masking changed during the query",
        ))
    }

    async fn query(&self, q: SearchQuery) -> Result<SearchResults, RpcError> {
        let inner = Arc::clone(self.on()?);
        inner.ask_first_pass();
        let query = to_query(q)?;
        let searching = Arc::clone(&inner);
        // A value learned after its text was indexed is still in the index: hidden in the
        // excerpt, found over the whole stored text so an excerpt edge never shows a piece.
        let (_, known) = inner
            .masking
            .known()
            .settled_snapshot()
            .ok_or_else(|| RpcError::conflict("search masking is being published"))?;
        let page = tokio::task::spawn_blocking(move || {
            if searching.remask.needed() || searching.history.recovery_requested()? {
                let _writer = searching
                    .writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                searching.remask_now()?;
            }
            let index = searching.open()?;
            let label = Lang::En.label(navak_redact::KNOWN_SECRET);
            index.search_hiding(&query, &|text| known.find_ranges(text), &label)
        })
        .await
        .map_err(|_| RpcError::internal("the search stopped unexpectedly"))?
        .map_err(search_error)?;
        let hits = page.hits.into_iter().filter_map(to_hit).collect();
        Ok(SearchResults {
            total: u64::try_from(page.total).unwrap_or(u64::MAX),
            hits,
            indexing: inner.progress().indexing,
        })
    }

    /// `search.status`.
    pub(crate) async fn status(&self) -> SearchStatus {
        let Some(inner) = &self.inner else {
            return SearchStatus::default();
        };
        let opened = inner.opened();
        let documents = match opened {
            Some(index) => tokio::task::spawn_blocking(move || index.num_docs().unwrap_or(0))
                .await
                .unwrap_or(0),
            None => 0,
        };
        let p = inner.progress();
        SearchStatus {
            enabled: true,
            open: inner.opened().is_some(),
            indexing: p.indexing,
            files: p.files,
            documents,
            last_pass_at: p.last_pass_at,
            error: match (
                p.remask_error.as_ref().or(p.error.as_ref()),
                inner.history.limited(),
            ) {
                (Some(error), true) => Some(format!("{error}. {}", history::LIMITED)),
                (None, true) => Some(history::LIMITED.to_owned()),
                (other, false) => other.cloned(),
            },
        }
    }

    /// `search.rebuild`: the next pass clears the index first; a running pass stops at
    /// the next file to let it.
    pub(crate) async fn rebuild(&self) -> Result<SearchStatus, RpcError> {
        let inner = self.on()?;
        let checking = Arc::clone(inner);
        let recovered = tokio::task::spawn_blocking(move || {
            let recovery = checking.history.recovery_requested()?;
            if recovery || checking.remask.needed() {
                let _writer = checking
                    .writer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                checking.remask_now()?;
            }
            if !recovery {
                checking.open()?;
                checking.history.require_replayable()?;
            }
            Ok::<_, SearchError>(recovery)
        })
        .await
        .map_err(|_| RpcError::internal("search masking stopped unexpectedly"))?
        .map_err(search_error)?;
        if !recovered {
            inner.rebuild.store(true, Ordering::SeqCst);
        }
        inner.ask_first_pass();
        inner.wake.notify_one();
        tracing::info!("search: rebuild asked");
        Ok(self.status().await)
    }
}

impl Inner {
    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn opened(&self) -> Option<Arc<OpenIndex>> {
        self.index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn ask_first_pass(&self) {
        if !self.asked.swap(true, Ordering::SeqCst) {
            self.wake.notify_one();
        }
    }

    /// The open index, opening it first. Blocking. An index of another schema version
    /// or with damaged files is deleted and created empty; nothing else in the folder
    /// is ever deleted.
    fn open(&self) -> Result<Arc<OpenIndex>, SearchError> {
        let mut slot = self
            .index
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = slot.as_ref() {
            index.directory.checked()?;
            self.history.initialize(index, &self.state_file)?;
            return Ok(Arc::clone(index));
        }
        let directory = local::LocalRoot::ensure(&self.dir)?;
        let version = local::hold_index_marker(&directory)?;
        history::registered_files(&directory)?;
        let index = match SearchIndex::open_or_create(directory.checked()?) {
            Err(err @ (SearchError::SchemaVersion { .. } | SearchError::Corrupt)) => {
                let permit = self.history.recovery_permit()?;
                if permit.is_some() {
                    self.history.fence_all_sources()?;
                } else if self.remask.needed() || !self.history.can_replace_unreadable()? {
                    return Err(SearchError::MaskingIncomplete(history::RECOVERY));
                }
                tracing::warn!(error = %err, "search: the index is unusable; building it again");
                history::discard_damaged_cache(&directory)?;
                let _ = local::remove_reserved(&self.state_file);
                let ready = SearchIndex::open_or_create(directory.checked()?)?;
                drop(permit);
                ready
            }
            other => other?,
        };
        self.history.initialize(&index, &self.state_file)?;
        directory.checked()?;
        let index = Arc::new(OpenIndex {
            index,
            directory,
            _version: version,
        });
        *slot = Some(Arc::clone(&index));
        Ok(index)
    }

    fn remask_now(&self) -> Result<(), SearchError> {
        if let Some(permit) = self.history.recovery_permit()? {
            self.history.fence_all_sources()?;
            let index = self.open()?;
            let result = self.remask.reset_for_future_appends(
                &index,
                &self.state_file,
                &self.history,
                permit,
            );
            self.mask_result(&result);
            result?;
            self.progress().error = None;
            self.wake.notify_one();
        } else if self.remask.needed() {
            let index = self.open()?;
            let result = self.remask.run(&index, &self.state_file, &self.history);
            self.mask_result(&result);
            result?;
        }
        Ok(())
    }

    fn mask_result(&self, result: &Result<(), SearchError>) {
        if matches!(result, Err(SearchError::MaskingIncomplete(_))) {
            self.remask.require_owner_recovery();
        }
        let mut p = self.progress();
        p.remask_error = result.as_ref().err().map(ToString::to_string);
        p.retry_cleanup = matches!(
            result,
            Err(SearchError::Io(std::io::ErrorKind::WouldBlock) | SearchError::Locked)
        );
    }

    /// One pass, on the calling (blocking) thread.
    fn pass(&self) {
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(live) = self.masking.live() else {
            self.progress().error =
                Some("the masking rules did not load; nothing is indexed".to_owned());
            return;
        };
        if let Err(error) = self.remask_now() {
            self.progress().remask_error = Some(error.to_string());
            self.rebuild.store(false, Ordering::SeqCst);
            return;
        }
        let index = match self.open() {
            Ok(index) => index,
            Err(err) => {
                tracing::warn!(error = %err, "search: the index could not be opened");
                self.progress().error = Some(err.to_string());
                return;
            }
        };
        let redactor = live.get();
        let clear = self.rebuild.swap(false, Ordering::SeqCst);
        self.progress().indexing = true;
        let started = Instant::now();
        let stop = || self.stop.load(Ordering::SeqCst) || self.rebuild.load(Ordering::SeqCst);
        let progress = |files: usize| {
            self.progress().files = u64::try_from(files).unwrap_or(u64::MAX);
        };
        let result = Pass {
            index: &index,
            state_file: &self.state_file,
            history: &self.history,
            sources: &self.sources,
            redactor: &redactor,
            clear,
            stop: &stop,
            progress: &progress,
        }
        .run();
        let mut p = self.progress();
        p.indexing = false;
        match result {
            Ok(stats) => {
                p.error = (stats.held_sources!=0).then(|| format!("{} changed transcript(s) skipped: file identity or protected prefix cannot be verified. Other sources continue normally. {}",stats.held_sources,history::RECOVERY));
                p.last_pass_at = Some(now_ms());
                tracing::info!(
                    files = stats.files,
                    read_whole = stats.full,
                    appended = stats.appended,
                    removed = stats.removed,
                    documents = stats.documents,
                    cleared = clear,
                    took_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "search: pass done"
                );
            }
            Err(PassError::Interrupted) => {
                tracing::info!("search: pass interrupted");
            }
            Err(err) => {
                tracing::warn!(error = %err, "search: pass failed");
                p.error = Some(err.to_string());
            }
        }
    }
}

/// Names the Navak session of each found place, where Navak knows the conversation.
/// A store error leaves the places without names: the search itself still answers.
async fn name_sessions(store: &navak_store::Store, results: &mut SearchResults) {
    if results.hits.is_empty() {
        return;
    }
    let wanted: Vec<(navak_core::model::AgentKind, String)> = results
        .hits
        .iter()
        .map(|hit| (hit.agent, hit.agent_session_id.clone()))
        .collect();
    match store
        .call(move |db| db.session_ids_by_agent_ids(&wanted))
        .await
    {
        Ok(found) => {
            for hit in &mut results.hits {
                hit.session_id = found
                    .get(&(hit.agent, hit.agent_session_id.clone()))
                    .cloned();
            }
        }
        Err(err) => {
            tracing::warn!(%err, "search: the sessions of the found places could not be read")
        }
    }
}

/// Waits for the start delay (or the first search), then runs passes: one after
/// another while a rebuild waits, otherwise every `rescan_every` or when woken.
async fn run(inner: Arc<Inner>) {
    tokio::select! {
        () = tokio::time::sleep(inner.start_delay) => {}
        () = inner.wake.notified() => {}
    }
    loop {
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        let passing = Arc::clone(&inner);
        if tokio::task::spawn_blocking(move || passing.pass())
            .await
            .is_err()
        {
            tracing::error!("search: a pass ended abnormally");
        }
        if inner.stop.load(Ordering::SeqCst) {
            return;
        }
        if inner.rebuild.load(Ordering::SeqCst) {
            continue;
        }
        let rescan = if inner.progress().retry_cleanup {
            Some(
                inner
                    .rescan_every
                    .unwrap_or(Duration::from_secs(2))
                    .min(Duration::from_secs(2)),
            )
        } else {
            inner.rescan_every
        };
        match rescan {
            Some(every) => tokio::select! {
                () = tokio::time::sleep(every) => {}
                () = inner.wake.notified() => {}
            },
            None => inner.wake.notified().await,
        }
    }
}

pub(crate) fn default_codex_sessions() -> Option<PathBuf> {
    let home = std::env::var_os("CODEX_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|h| !h.is_empty())
                .map(|h| PathBuf::from(h).join(".codex"))
        })?;
    Some(home.join("sessions"))
}

fn to_query(q: SearchQuery) -> Result<Query, RpcError> {
    if let (Some(from), Some(to)) = (q.from, q.to)
        && from > to
    {
        return Err(RpcError::bad_request("`from` is after `to`"));
    }
    let limit = q.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
    if limit == 0 || limit > MAX_SEARCH_LIMIT {
        return Err(RpcError::bad_request(format!(
            "`limit` must be 1 to {MAX_SEARCH_LIMIT}"
        )));
    }
    let blank = |s: Option<String>| s.filter(|s| !s.is_empty());
    Ok(Query {
        text: q.text,
        project: blank(q.project),
        agent: q.agent.map(|a| pass::agent_name(a).to_owned()),
        tool: blank(q.tool),
        // Milliseconds to the index's seconds, widening: a bound inside a second keeps
        // that second.
        from: q.from.map(|ms| ms.div_euclid(1000)),
        to: q.to.map(|ms| ms.div_euclid(1000)),
        offset: q.offset.unwrap_or(0) as usize,
        limit: limit as usize,
    })
}

fn to_hit(hit: navak_search::Hit) -> Option<SearchHit> {
    let agent = match hit.agent.as_str() {
        "claude" => AgentKind::Claude,
        "codex" => AgentKind::Codex,
        _ => return None,
    };
    let role = match hit.role {
        Role::User => SearchRole::User,
        Role::Assistant => SearchRole::Assistant,
        Role::ToolCall => SearchRole::ToolCall,
        Role::ToolOutput => SearchRole::ToolOutput,
    };
    let highlights = hit
        .excerpt
        .highlights
        .iter()
        .filter_map(|r| {
            Some(SearchHighlight {
                start: u32::try_from(r.start).ok()?,
                end: u32::try_from(r.end).ok()?,
            })
        })
        .collect();
    Some(SearchHit {
        agent,
        agent_session_id: hit.session,
        project: hit.project,
        time: hit.time.saturating_mul(1000),
        role,
        tool: hit.tool,
        position: hit.position,
        excerpt: hit.excerpt.text,
        highlights,
        // Named by the handler, which reads the store.
        session_id: None,
    })
}

fn search_error(err: SearchError) -> RpcError {
    let code = match err {
        SearchError::MaskingIncomplete(_) | SearchError::Io(std::io::ErrorKind::WouldBlock) => {
            ErrorCode::Unavailable
        }
        SearchError::SchemaVersion { .. }
        | SearchError::Corrupt
        | SearchError::Foreign
        | SearchError::Locked => ErrorCode::Conflict,
        _ => ErrorCode::Internal,
    };
    RpcError::new(code, err.to_string())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests;

//! `files.list`, `files.read`, `files.watch` and `files.unwatch`: the file tree of a
//! session's folder, through `navak-files`.
//!
//! The folder comes from the session (its worktree, or its `cwd`), never from the client;
//! the client names paths below it, and `navak-files` checks them part by part and never
//! follows a link. Every call that touches the disk runs on a blocking thread.
//!
//! Watching: one [`navak_files::Watcher`] per session with at least one watched directory,
//! and for each directory the connections that asked for it. A batch of changes goes to
//! those connections alone as `files.changed`. A directory without connections is no longer
//! watched, a session without directories drops its watcher (which stops its threads), and
//! a connection that ends loses all its directories. Nothing is held while nothing is
//! watched.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use navak_core::model::SessionId;
use navak_files::{Change, Content, Cursor, Encoding, GitMarks, NodeKind, ReadOptions, RelPath};
use navak_ipc::{
    ConnectionContext, ConnectionId, DEFAULT_FILES_PAGE, DEFAULT_READ_PAGE_BYTES, ErrorCode, Event,
    FileContent, FileEncoding, FileKind, FileListing, FileMark, FileNode, FilePage, FilesList,
    FilesRead, FilesWatch, MAX_FILES_PAGE, MAX_READ_PAGE_BYTES, RpcError,
};
use navak_sessions::SessionManager;

use crate::git::session_dir;
use crate::handler::sessions_error;

/// Most directories watched at once over every session and connection: each holds a
/// system watch with its buffer, and the tree shows only the folders a user opened.
pub(crate) const MAX_WATCHED_DIRS: usize = 512;

/// Where `files.changed` goes: a connection, or a stand-in in tests.
pub(crate) trait Subscriber: Send + Sync + 'static {
    /// The connection.
    fn id(&self) -> ConnectionId;
    /// Sends one event to it; `false` when it could not take it.
    fn send(&self, event: &Event) -> bool;
}

impl Subscriber for ConnectionContext {
    fn id(&self) -> ConnectionId {
        ConnectionContext::id(self)
    }

    fn send(&self, event: &Event) -> bool {
        self.send_event(event)
    }
}

/// The file tree for the engine. Cheap to clone.
#[derive(Clone)]
pub(crate) struct FilesOps {
    manager: SessionManager,
    git: navak_git::Git,
    watches: Watches,
}

impl std::fmt::Debug for FilesOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilesOps").finish_non_exhaustive()
    }
}

impl FilesOps {
    pub(crate) fn new(manager: SessionManager) -> Self {
        Self {
            manager,
            git: navak_git::Git::new(),
            watches: Watches::default(),
        }
    }

    /// The session's folder.
    async fn dir_of(&self, id: &SessionId) -> Result<PathBuf, RpcError> {
        let session = self.manager.session(id).await.map_err(sessions_error)?;
        Ok(session_dir(&session))
    }

    /// `files.list`.
    pub(crate) async fn list(&self, query: FilesList) -> Result<FileListing, RpcError> {
        let dir = self.dir_of(&query.session_id).await?;
        let git = self.git.clone();
        blocking(move || list(&git, &dir, &query)).await
    }

    /// `files.read`.
    pub(crate) async fn read(&self, query: FilesRead) -> Result<FilePage, RpcError> {
        let dir = self.dir_of(&query.session_id).await?;
        blocking(move || read(&dir, &query)).await
    }

    /// `files.watch` for the connection behind `ctx`; the connection's directories go
    /// when it ends.
    pub(crate) async fn watch(
        &self,
        query: FilesWatch,
        ctx: &ConnectionContext,
    ) -> Result<(), RpcError> {
        let dir = self.dir_of(&query.session_id).await?;
        let closed = {
            let ctx = ctx.clone();
            async move { ctx.closed().await }
        };
        self.watches
            .watch(
                query.session_id,
                dir,
                &query.path,
                Arc::new(ctx.clone()),
                closed,
            )
            .await
    }

    /// `files.unwatch` for the connection behind `ctx`. Not watched is not an error.
    pub(crate) async fn unwatch(
        &self,
        query: FilesWatch,
        ctx: &ConnectionContext,
    ) -> Result<(), RpcError> {
        let rel = parse_path(&query.path)?;
        self.watches.unwatch(query.session_id, rel, ctx.id()).await;
        Ok(())
    }
}

/// Runs `work` on a blocking thread.
async fn blocking<T, F>(work: F) -> Result<T, RpcError>
where
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| RpcError::internal(format!("a file task failed: {err}")))?
}

fn parse_path(path: &str) -> Result<RelPath, RpcError> {
    RelPath::parse(path).map_err(files_error)
}

fn root_of(dir: &Path) -> Result<navak_files::Root, RpcError> {
    navak_files::Root::new(dir).map_err(|err| match err {
        navak_files::Error::InvalidRoot(_) | navak_files::Error::NotFound => RpcError::new(
            ErrorCode::NotFound,
            "the session's folder is not an existing local folder reached without links",
        ),
        other => files_error(other),
    })
}

/// The error for the client; like the crate's own text, it names no path.
pub(crate) fn files_error(err: navak_files::Error) -> RpcError {
    use navak_files::Error as E;
    let code = match &err {
        E::InvalidPath(_) | E::InvalidCursor | E::Link | E::NotADirectory | E::NotAFile => {
            ErrorCode::BadRequest
        }
        E::NotFound => ErrorCode::NotFound,
        E::TooLarge { .. } => ErrorCode::TooLarge,
        E::Denied => ErrorCode::Conflict,
        _ => ErrorCode::Internal,
    };
    RpcError::new(code, err.to_string())
}

fn list(git: &navak_git::Git, dir: &Path, query: &FilesList) -> Result<FileListing, RpcError> {
    let root = root_of(dir)?;
    let rel = parse_path(&query.path)?;
    let (marks, has_git) = match git_marks(git, &root) {
        Some(marks) => (marks, true),
        None => (GitMarks::new(), false),
    };
    let limit = query
        .limit
        .unwrap_or(DEFAULT_FILES_PAGE)
        .clamp(1, MAX_FILES_PAGE) as usize;
    let cursor = query.cursor.as_ref().map(Cursor::from_text);
    let page =
        navak_files::list(&root, &rel, cursor.as_ref(), limit, &marks).map_err(files_error)?;
    Ok(FileListing {
        root: plain_path(root.path()),
        path: rel.as_slash(),
        nodes: page
            .nodes
            .into_iter()
            .map(|node| FileNode {
                name: node.name,
                path: node.path.as_slash(),
                kind: match node.kind {
                    NodeKind::Dir => FileKind::Dir,
                    NodeKind::File => FileKind::File,
                    NodeKind::Link { dir: true } => FileKind::DirLink,
                    NodeKind::Link { dir: false } => FileKind::Link,
                },
                size: node.size,
                ignored: node.ignored,
                git: node.git,
                marks_inside: node.marks_inside,
            })
            .collect(),
        next_cursor: page.next.map(|c| c.as_str().to_owned()),
        total: page.total as u64,
        truncated: page.truncated,
        skipped: page.skipped as u64,
        git: has_git,
    })
}

/// The path without the `\\?\` prefix the canonical form carries, for showing.
pub(crate) fn plain_path(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text
            .strip_prefix(r"\\?\")
            .map_or(text.clone(), str::to_owned),
    }
}

/// Git marks of the paths below `root`, from `git status` of its repository; `None`
/// outside a repository or when git fails (the tree is shown without marks).
fn git_marks(git: &navak_git::Git, root: &navak_files::Root) -> Option<GitMarks<FileMark>> {
    let repo = match navak_git::Repo::open(git.clone(), root.path()) {
        Ok(repo) => repo,
        Err(navak_git::Error::NotARepository) => return None,
        Err(err) => {
            tracing::debug!(%err, "no git marks for the file tree");
            return None;
        }
    };
    let top = std::fs::canonicalize(repo.root()).ok()?;
    // Status paths are relative to the top of the repository; the folder may lie below it.
    let prefix = root.path().strip_prefix(&top).ok()?;
    let prefix: Vec<String> = prefix
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let status = match repo.status() {
        Ok(status) => status,
        Err(err) => {
            tracing::debug!(%err, "no git marks for the file tree");
            return None;
        }
    };
    let mut marks = GitMarks::new();
    for entry in status.entries {
        let Some(mark) = file_mark(entry.index, entry.worktree) else {
            continue;
        };
        if let Some(below) = strip_parts(&entry.path, &prefix) {
            marks.insert(&below, mark);
        }
    }
    Some(marks)
}

/// `path` (`/`-separated) without the leading `prefix` parts, compared as Windows compares
/// names; `None` when it does not start with them.
fn strip_parts(path: &str, prefix: &[String]) -> Option<String> {
    let mut parts = path.split('/');
    for want in prefix {
        let part = parts.next()?;
        if !part.eq_ignore_ascii_case(want) && part.to_lowercase() != want.to_lowercase() {
            return None;
        }
    }
    let rest: Vec<&str> = parts.collect();
    let rest = rest.join("/");
    (!rest.is_empty()).then_some(rest)
}

/// One word for the tree from the two sides of a status entry.
pub(crate) fn file_mark(index: navak_git::Change, worktree: navak_git::Change) -> Option<FileMark> {
    use navak_git::Change as C;
    if index == C::Unmerged || worktree == C::Unmerged {
        return Some(FileMark::Conflicted);
    }
    let side = if worktree == C::Unmodified {
        index
    } else {
        worktree
    };
    Some(match side {
        C::Unmodified | C::Ignored => return None,
        C::Modified => FileMark::Modified,
        C::TypeChanged => FileMark::TypeChanged,
        C::Added => FileMark::Added,
        C::Deleted => FileMark::Deleted,
        C::Renamed => FileMark::Renamed,
        C::Copied => FileMark::Copied,
        C::Untracked => FileMark::Untracked,
        _ => FileMark::Other,
    })
}

fn read(dir: &Path, query: &FilesRead) -> Result<FilePage, RpcError> {
    let root = root_of(dir)?;
    let rel = parse_path(&query.path)?;
    let page_bytes = query
        .page_bytes
        .unwrap_or(DEFAULT_READ_PAGE_BYTES)
        .min(MAX_READ_PAGE_BYTES) as usize;
    let options = ReadOptions {
        offset: query.offset.unwrap_or(0),
        page_bytes,
        ..ReadOptions::default()
    };
    let page = navak_files::read(&root, &rel, &options).map_err(files_error)?;
    let content = match page.content {
        Content::Text {
            encoding,
            text,
            lossy,
        } => FileContent::Text {
            encoding: match encoding {
                Encoding::Utf8 { bom: false } => FileEncoding::Utf8,
                Encoding::Utf8 { bom: true } => FileEncoding::Utf8Bom,
                Encoding::Utf16Le => FileEncoding::Utf16Le,
                Encoding::Utf16Be => FileEncoding::Utf16Be,
            },
            text,
            lossy,
        },
        Content::Binary(bytes) => FileContent::Binary {
            data: navak_agents::base64::encode(&bytes),
        },
    };
    Ok(FilePage {
        path: rel.as_slash(),
        offset: page.offset,
        next_offset: page.next_offset,
        len: page.len,
        content,
    })
}

/// Who watches what: per session, a watcher and the connections of each directory.
#[derive(Clone, Default)]
pub(crate) struct Watches {
    inner: Arc<Mutex<WatchState>>,
}

#[derive(Default)]
struct WatchState {
    sessions: HashMap<SessionId, SessionWatch>,
    /// Connections whose end is already awaited, so one task waits per connection.
    awaited: HashSet<ConnectionId>,
}

struct SessionWatch {
    watcher: navak_files::Watcher,
    /// Read by the watcher's thread, so kept apart from the watcher: the thread may be
    /// joined (when the watcher stops) only while this lock is free.
    subscribers: Arc<Mutex<Subscribers>>,
}

type Subscribers = BTreeMap<RelPath, HashMap<ConnectionId, Arc<dyn Subscriber>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watches {
    /// Starts sending changes of `path` below `dir` (the folder of `session`) to
    /// `subscriber`, until it unwatches or `closed` completes.
    pub(crate) async fn watch(
        &self,
        session: SessionId,
        dir: PathBuf,
        path: &str,
        subscriber: Arc<dyn Subscriber>,
        closed: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), RpcError> {
        let rel = parse_path(path)?;
        let connection = subscriber.id();
        let this = self.clone();
        blocking(move || this.watch_now(&session, &dir, rel, subscriber)).await?;
        let first = lock(&self.inner).awaited.insert(connection);
        if first {
            let this = self.clone();
            tokio::spawn(async move {
                closed.await;
                this.forget(connection).await;
            });
        }
        Ok(())
    }

    fn watch_now(
        &self,
        session: &SessionId,
        dir: &Path,
        rel: RelPath,
        subscriber: Arc<dyn Subscriber>,
    ) -> Result<(), RpcError> {
        let mut state = lock(&self.inner);
        let already = state
            .sessions
            .get(session)
            .is_some_and(|w| lock(&w.subscribers).contains_key(&rel));
        if !already && state.watched_dirs() >= MAX_WATCHED_DIRS {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                format!("at most {MAX_WATCHED_DIRS} directories are watched at once"),
            ));
        }
        if !state.sessions.contains_key(session) {
            let root = root_of(dir)?;
            let subscribers: Arc<Mutex<Subscribers>> = Arc::default();
            let watcher = navak_files::Watcher::new(root, {
                let subscribers = Arc::clone(&subscribers);
                let session = session.clone();
                move |batch| deliver(&session, &subscribers, batch)
            });
            state.sessions.insert(
                session.clone(),
                SessionWatch {
                    watcher,
                    subscribers,
                },
            );
        }
        let Some(watch) = state.sessions.get_mut(session) else {
            return Err(RpcError::internal("the watch of the session went missing"));
        };
        if let Err(err) = watch.watcher.watch(&rel) {
            let idle = lock(&watch.subscribers).is_empty();
            if idle {
                // Made for this call: nothing else watches there.
                state.sessions.remove(session);
            }
            return Err(files_error(err));
        }
        lock(&watch.subscribers)
            .entry(rel)
            .or_default()
            .insert(subscriber.id(), subscriber);
        Ok(())
    }

    /// Stops sending changes of `rel` of `session` to `connection`.
    pub(crate) async fn unwatch(&self, session: SessionId, rel: RelPath, connection: ConnectionId) {
        let this = self.clone();
        let done = tokio::task::spawn_blocking(move || {
            let mut state = lock(&this.inner);
            state.drop_subscriber(&session, &rel, connection);
        })
        .await;
        if let Err(err) = done {
            tracing::warn!(%err, "files.unwatch failed");
        }
    }

    /// The connection ended: all its directories go.
    pub(crate) async fn forget(&self, connection: ConnectionId) {
        let this = self.clone();
        let done = tokio::task::spawn_blocking(move || {
            let mut state = lock(&this.inner);
            state.awaited.remove(&connection);
            let watched: Vec<(SessionId, RelPath)> = state
                .sessions
                .iter()
                .flat_map(|(session, watch)| {
                    lock(&watch.subscribers)
                        .iter()
                        .filter(|(_, conns)| conns.contains_key(&connection))
                        .map(|(rel, _)| (session.clone(), rel.clone()))
                        .collect::<Vec<_>>()
                })
                .collect();
            for (session, rel) in watched {
                state.drop_subscriber(&session, &rel, connection);
            }
        })
        .await;
        if let Err(err) = done {
            tracing::warn!(%err, "could not release the watches of a connection");
        }
    }

    /// Sessions with a watcher, and directories watched over all of them.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (usize, usize) {
        let state = lock(&self.inner);
        let dirs = state
            .sessions
            .values()
            .map(|w| w.watcher.watched().len())
            .sum();
        (state.sessions.len(), dirs)
    }
}

impl WatchState {
    /// Directories watched over every session.
    fn watched_dirs(&self) -> usize {
        self.sessions
            .values()
            .map(|w| lock(&w.subscribers).len())
            .sum()
    }

    fn drop_subscriber(&mut self, session: &SessionId, rel: &RelPath, connection: ConnectionId) {
        let Some(watch) = self.sessions.get_mut(session) else {
            return;
        };
        let (dir_empty, all_empty) = {
            let mut subscribers = lock(&watch.subscribers);
            let dir_empty = match subscribers.get_mut(rel) {
                Some(conns) => {
                    conns.remove(&connection);
                    conns.is_empty()
                }
                None => false,
            };
            if dir_empty {
                subscribers.remove(rel);
            }
            (dir_empty, subscribers.is_empty())
        };
        // The subscribers' lock is free here: stopping the watcher joins its thread.
        if dir_empty {
            watch.watcher.unwatch(rel);
        }
        if all_empty {
            self.sessions.remove(session);
        }
    }
}

/// Hands one batch to the connections of each directory, on the watcher's thread.
fn deliver(session: &SessionId, subscribers: &Mutex<Subscribers>, batch: Vec<Change>) {
    let subscribers = lock(subscribers);
    for change in batch {
        let (dir, names, rescan) = match change {
            Change::Entries { dir, names } => (dir, names, false),
            Change::Rescan { dir } => (dir, Vec::new(), true),
        };
        let Some(conns) = subscribers.get(&dir) else {
            continue;
        };
        let event = Event::FilesChanged {
            session_id: session.clone(),
            path: dir.as_slash(),
            names,
            rescan,
        };
        for subscriber in conns.values() {
            subscriber.send(&event);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    struct Probe {
        id: ConnectionId,
        events: Mutex<Vec<Event>>,
        sent: AtomicUsize,
    }

    impl Subscriber for Probe {
        fn id(&self) -> ConnectionId {
            self.id
        }

        fn send(&self, event: &Event) -> bool {
            self.sent.fetch_add(1, Ordering::SeqCst);
            lock(&self.events).push(event.clone());
            true
        }
    }

    fn probe(id: u64) -> Arc<Probe> {
        Arc::new(Probe {
            id: ConnectionId(id),
            events: Mutex::new(Vec::new()),
            sent: AtomicUsize::new(0),
        })
    }

    async fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
        for _ in 0..200 {
            if check() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_closed_connection_should_release_its_watches_and_stop_the_watcher() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let watches = Watches::default();
        let session = SessionId("s1".to_owned());
        let (close_a, closed_a) = tokio::sync::oneshot::channel::<()>();
        let (_close_b, closed_b) = tokio::sync::oneshot::channel::<()>();
        let a = probe(1);
        let b = probe(2);

        watches
            .watch(
                session.clone(),
                dir.path().to_owned(),
                "",
                a.clone(),
                async move {
                    let _ = closed_a.await;
                },
            )
            .await
            .unwrap();
        // The second directory of the same connection: its end is already awaited.
        watches
            .watch(
                session.clone(),
                dir.path().to_owned(),
                "src",
                a.clone(),
                std::future::pending(),
            )
            .await
            .unwrap();
        watches
            .watch(
                session.clone(),
                dir.path().to_owned(),
                "src",
                b.clone(),
                async move {
                    let _ = closed_b.await;
                },
            )
            .await
            .unwrap();
        assert_eq!(watches.counts(), (1, 2));

        std::fs::write(dir.path().join("src").join("new.txt"), b"x").unwrap();
        wait_for("both connections to hear of the new file", || {
            a.sent.load(Ordering::SeqCst) > 0 && b.sent.load(Ordering::SeqCst) > 0
        })
        .await;
        let heard = lock(&b.events).clone();
        assert!(
            heard.iter().any(|e| matches!(
                e,
                Event::FilesChanged { path, names, rescan: false, .. }
                    if path == "src" && names.contains(&"new.txt".to_owned())
            )),
            "{heard:?}"
        );

        // `a` ends: the root goes (only `a` watched it), `src` stays for `b`.
        drop(close_a);
        wait_for("the root to be released", || watches.counts() == (1, 1)).await;

        watches
            .unwatch(session.clone(), RelPath::parse("src").unwrap(), b.id)
            .await;
        assert_eq!(
            watches.counts(),
            (0, 0),
            "nothing is held when nothing is watched"
        );
        let after = b.sent.load(Ordering::SeqCst);
        std::fs::write(dir.path().join("src").join("later.txt"), b"x").unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(b.sent.load(Ordering::SeqCst), after);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_watch_should_leave_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), b"x").unwrap();
        let watches = Watches::default();
        let session = SessionId("s1".to_owned());

        let outside = watches
            .watch(
                session.clone(),
                dir.path().to_owned(),
                "../x",
                probe(1),
                std::future::pending(),
            )
            .await;
        let a_file = watches
            .watch(
                session,
                dir.path().to_owned(),
                "file.txt",
                probe(1),
                std::future::pending(),
            )
            .await;

        assert_eq!(outside.unwrap_err().code, ErrorCode::BadRequest);
        assert_eq!(a_file.unwrap_err().code, ErrorCode::BadRequest);
        assert_eq!(watches.counts(), (0, 0));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watched_directories_should_be_capped_over_all_sessions() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..=MAX_WATCHED_DIRS {
            std::fs::create_dir(dir.path().join(format!("d{n}"))).unwrap();
        }
        let watches = Watches::default();
        let watcher = probe(1);
        for n in 0..MAX_WATCHED_DIRS {
            // Two sessions share the cap.
            let session = SessionId(format!("s{}", n % 2));
            watches
                .watch(
                    session,
                    dir.path().to_owned(),
                    &format!("d{n}"),
                    watcher.clone(),
                    std::future::pending(),
                )
                .await
                .unwrap();
        }
        let over_path = format!("d{MAX_WATCHED_DIRS}");
        let mut results = Vec::new();
        for path in [over_path.as_str(), "d0"] {
            results.push(
                watches
                    .watch(
                        SessionId("s0".to_owned()),
                        dir.path().to_owned(),
                        path,
                        watcher.clone(),
                        std::future::pending(),
                    )
                    .await,
            );
        }
        let again = results.pop().unwrap();
        let over = results.pop().unwrap();

        assert_eq!(over.unwrap_err().code, ErrorCode::TooLarge);
        assert!(again.is_ok(), "a directory already watched is not one more");
        watches.forget(watcher.id).await;
        assert_eq!(watches.counts(), (0, 0));
    }

    #[test]
    fn marks_should_follow_the_changed_side_and_conflicts_first() {
        use navak_git::Change as C;
        assert_eq!(file_mark(C::Unmodified, C::Unmodified), None);
        assert_eq!(
            file_mark(C::Modified, C::Unmodified),
            Some(FileMark::Modified)
        );
        assert_eq!(file_mark(C::Added, C::Modified), Some(FileMark::Modified));
        assert_eq!(file_mark(C::Added, C::Unmodified), Some(FileMark::Added));
        assert_eq!(
            file_mark(C::Untracked, C::Untracked),
            Some(FileMark::Untracked)
        );
        assert_eq!(
            file_mark(C::Unmerged, C::Modified),
            Some(FileMark::Conflicted)
        );
        assert_eq!(file_mark(C::Ignored, C::Ignored), None);
    }

    #[test]
    fn status_paths_should_be_cut_to_the_folder() {
        let prefix = vec!["Sub".to_owned(), "Папка".to_owned()];
        assert_eq!(
            strip_parts("sub/папка/a/b.rs", &prefix).as_deref(),
            Some("a/b.rs")
        );
        assert_eq!(strip_parts("other/a.rs", &prefix), None);
        assert_eq!(strip_parts("sub/папка", &prefix), None);
        assert_eq!(strip_parts("a.rs", &[]).as_deref(), Some("a.rs"));
        assert_eq!(plain_path(Path::new(r"\\?\C:\x\y")), r"C:\x\y".to_owned());
    }
}

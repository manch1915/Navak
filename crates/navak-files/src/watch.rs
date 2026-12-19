//! Watching the directories that are open in the tree.
//!
//! A [`Watcher`] follows a set of directories, each without its subdirectories (the tree
//! shows one level per open node, so it watches the same). Events are merged for
//! [`DEBOUNCE`]: the first change opens a window, and when it closes the sink gets one batch
//! with at most one [`Change`] per directory. A directory with more than
//! [`MAX_NAMES_PER_DIR`] changed names in a window, and every directory when the system
//! reports lost events (the `ReadDirectoryChangesW` buffer overflowed), gets
//! [`Change::Rescan`] instead: read it again. So the memory held and the number of batches
//! stay bounded whatever the rate of changes.
//!
//! With nothing watched nothing is held: the system watch, its thread and the merging
//! thread start with the first directory and stop with the last.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::Error;
use crate::path::{RelPath, Root, pin};

/// How long changes are merged before the sink hears of them.
pub const DEBOUNCE: Duration = Duration::from_millis(150);
/// Most changed names kept per directory in one window; more turn into a rescan.
pub const MAX_NAMES_PER_DIR: usize = 64;
/// Most directories watched at once.
pub const MAX_WATCHED: usize = 512;

/// What changed in a watched directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// These entries of `dir` were created, changed, removed or renamed.
    Entries {
        /// The watched directory.
        dir: RelPath,
        /// Names of the entries, sorted.
        names: Vec<String>,
    },
    /// Read `dir` again: too many changes to list, events were lost, or the directory
    /// itself was removed or renamed.
    Rescan {
        /// The watched directory.
        dir: RelPath,
    },
}

/// Receives batches of changes, on the watcher's own thread.
pub type Sink = Arc<dyn Fn(Vec<Change>) + Send + Sync>;

/// Watches the open directories of one root.
pub struct Watcher {
    root: Root,
    sink: Sink,
    debounce: Duration,
    active: Option<Active>,
}

struct Active {
    system: RecommendedWatcher,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Default)]
struct State {
    /// Full path, exactly as given to the system watch, to the directory's relative path.
    watched: HashMap<PathBuf, RelPath>,
    pending: Pending,
    stop: bool,
}

/// Changes not yet delivered; bounded by the watched set and [`MAX_NAMES_PER_DIR`].
#[derive(Debug, Default)]
pub(crate) struct Pending {
    dirs: BTreeMap<RelPath, DirChanges>,
    since: Option<Instant>,
}

#[derive(Debug)]
enum DirChanges {
    Names(BTreeSet<String>),
    Rescan,
}

impl Pending {
    pub(crate) fn add_name(&mut self, dir: &RelPath, name: &str) {
        self.open_window();
        let entry = self
            .dirs
            .entry(dir.clone())
            .or_insert_with(|| DirChanges::Names(BTreeSet::new()));
        if let DirChanges::Names(names) = entry {
            if names.contains(name) {
                return;
            }
            if names.len() == MAX_NAMES_PER_DIR {
                *entry = DirChanges::Rescan;
            } else {
                names.insert(name.to_owned());
            }
        }
    }

    pub(crate) fn add_rescan(&mut self, dir: &RelPath) {
        self.open_window();
        self.dirs.insert(dir.clone(), DirChanges::Rescan);
    }

    fn open_window(&mut self) {
        if self.since.is_none() {
            self.since = Some(Instant::now());
        }
    }

    #[cfg(test)]
    pub(crate) fn names_held(&self) -> usize {
        self.dirs
            .values()
            .map(|c| match c {
                DirChanges::Names(names) => names.len(),
                DirChanges::Rescan => 0,
            })
            .sum()
    }

    pub(crate) fn take(&mut self) -> Vec<Change> {
        self.since = None;
        std::mem::take(&mut self.dirs)
            .into_iter()
            .map(|(dir, changes)| match changes {
                DirChanges::Names(names) => Change::Entries {
                    dir,
                    names: names.into_iter().collect(),
                },
                DirChanges::Rescan => Change::Rescan { dir },
            })
            .collect()
    }
}

impl State {
    fn record(&mut self, event: notify::Result<Event>) {
        match event {
            Ok(event) if !event.need_rescan() => {
                for path in &event.paths {
                    self.record_path(path, event.kind);
                }
            }
            Ok(_) => self.rescan_all(),
            Err(error) => {
                let mut matched = false;
                for path in &error.paths {
                    if let Some(dir) = self.watched.get(path.as_path()).cloned() {
                        self.pending.add_rescan(&dir);
                        matched = true;
                    }
                }
                if !matched {
                    self.rescan_all();
                }
            }
        }
    }

    fn record_path(&mut self, path: &Path, kind: notify::EventKind) {
        if let Some(dir) = self.watched.get(path).cloned()
            && may_be_gone(kind)
        {
            // The watched directory itself was removed or renamed; its parent, when
            // watched, also hears of the name below. A change of its contents also
            // reaches the parent's watch as `modified`, which is not a reason to read
            // it again: its own watch names the entries.
            self.pending.add_rescan(&dir);
        }
        let Some(parent) = path.parent() else { return };
        let Some(dir) = self.watched.get(parent).cloned() else {
            return;
        };
        match path.file_name().and_then(|n| n.to_str()) {
            Some(name) => self.pending.add_name(&dir, name),
            None => self.pending.add_rescan(&dir),
        }
    }

    fn rescan_all(&mut self) {
        let dirs: Vec<RelPath> = self.watched.values().cloned().collect();
        for dir in &dirs {
            self.pending.add_rescan(dir);
        }
    }
}

/// Whether an event about a path may mean the path is gone: removed, renamed, or of a kind
/// that does not say.
fn may_be_gone(kind: notify::EventKind) -> bool {
    use notify::EventKind as K;
    use notify::event::ModifyKind as M;
    !matches!(
        kind,
        K::Create(_) | K::Access(_) | K::Modify(M::Any | M::Data(_) | M::Metadata(_))
    )
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watcher {
    /// A watcher for directories below `root` that sends batches to `sink`. Starts nothing
    /// until the first [`Watcher::watch`].
    pub fn new(root: Root, sink: impl Fn(Vec<Change>) + Send + Sync + 'static) -> Self {
        Self {
            root,
            sink: Arc::new(sink),
            debounce: DEBOUNCE,
            active: None,
        }
    }

    /// Changes the merge window from [`DEBOUNCE`]; takes effect at the next start.
    pub fn with_debounce(mut self, debounce: Duration) -> Self {
        self.debounce = debounce;
        self
    }

    /// Starts watching the directory `dir` (its entries, not its subdirectories). Watching a
    /// directory twice is the same as once.
    pub fn watch(&mut self, dir: &RelPath) -> Result<(), Error> {
        // Held while the system watch opens the directory, so it opens what was checked.
        let pinned = pin(&self.root, dir)?;
        if !pinned.meta.is_dir() {
            return Err(Error::NotADirectory);
        }
        crate::path::between_steps();
        let path = pinned.path.clone();
        if let Some(active) = &self.active {
            let state = lock(&active.shared);
            if state.watched.contains_key(&path) {
                return Ok(());
            }
            if state.watched.len() >= MAX_WATCHED {
                return Err(Error::Watch("too many directories watched".into()));
            }
        }
        let active = match self.active.take() {
            Some(active) => active,
            None => start(self.sink.clone(), self.debounce)?,
        };
        let active = self.active.insert(active);
        lock(&active.shared)
            .watched
            .insert(path.clone(), dir.clone());
        let watched = active.system.watch(&path, RecursiveMode::NonRecursive);
        drop(pinned);
        if let Err(error) = watched {
            lock(&active.shared).watched.remove(&path);
            self.stop_if_idle();
            return Err(Error::Watch(error.kind_text()));
        }
        Ok(())
    }

    /// Stops watching `dir`; with nothing left, stops everything. Not watched is not an error.
    pub fn unwatch(&mut self, dir: &RelPath) {
        let path = dir.under(&self.root);
        if let Some(active) = &mut self.active {
            let removed = lock(&active.shared).watched.remove(&path).is_some();
            if removed {
                // The directory may be gone already, which ends the system watch by itself.
                let _ = active.system.unwatch(&path);
            }
        }
        self.stop_if_idle();
    }

    /// The directories watched now, sorted.
    pub fn watched(&self) -> Vec<RelPath> {
        let mut dirs: Vec<RelPath> = match &self.active {
            Some(active) => lock(&active.shared).watched.values().cloned().collect(),
            None => Vec::new(),
        };
        dirs.sort();
        dirs
    }

    /// Whether the system watch and the merging thread are running.
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn stop_if_idle(&mut self) {
        let idle = self
            .active
            .as_ref()
            .is_some_and(|active| lock(&active.shared).watched.is_empty());
        if idle && let Some(active) = self.active.take() {
            active.stop();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        if let Some(active) = self.active.take() {
            active.stop();
        }
    }
}

impl std::fmt::Debug for Watcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Watcher")
            .field("root", &self.root)
            .field("watched", &self.watched())
            .finish_non_exhaustive()
    }
}

impl Active {
    fn stop(mut self) {
        lock(&self.shared).stop = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Dropping `system` ends the system watch and its thread.
    }
}

fn start(sink: Sink, debounce: Duration) -> Result<Active, Error> {
    let shared = Arc::new(Shared::default());
    let weak: Weak<Shared> = Arc::downgrade(&shared);
    let system = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let Some(shared) = weak.upgrade() else { return };
        let mut state = lock(&shared);
        if state.stop {
            return;
        }
        let was_open = state.pending.since.is_some();
        state.record(event);
        if !was_open && state.pending.since.is_some() {
            shared.wake.notify_all();
        }
    })
    .map_err(|e| Error::Watch(e.kind_text()))?;
    let thread = thread::Builder::new()
        .name("navak-files watch".into())
        .spawn({
            let shared = shared.clone();
            move || deliver(&shared, &sink, debounce)
        })
        .map_err(|e| Error::io("watch", e))?;
    Ok(Active {
        system,
        shared,
        thread: Some(thread),
    })
}

/// The merging thread: waits for a window to open, lets it run for `debounce`, hands the
/// batch to the sink outside the lock.
fn deliver(shared: &Shared, sink: &Sink, debounce: Duration) {
    let mut state = lock(shared);
    loop {
        if state.stop {
            return;
        }
        let Some(since) = state.pending.since else {
            state = shared
                .wake
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let now = Instant::now();
        let due = since + debounce;
        if now < due {
            state = shared
                .wake
                .wait_timeout(state, due - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            continue;
        }
        let batch = state.pending.take();
        drop(state);
        if !batch.is_empty() {
            sink(batch);
        }
        state = lock(shared);
    }
}

trait KindText {
    fn kind_text(&self) -> String;
}

impl KindText for notify::Error {
    /// The error without the paths it carries, which are the user's file names.
    fn kind_text(&self) -> String {
        match &self.kind {
            notify::ErrorKind::Io(e) => e.to_string(),
            other => format!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(text: &str) -> RelPath {
        RelPath::parse(text).unwrap_or_default()
    }

    #[test]
    fn a_burst_of_names_should_stay_bounded_and_become_a_rescan() {
        let mut pending = Pending::default();
        let dir = rel("src");
        for i in 0..5_000 {
            pending.add_name(&dir, &format!("file{i}.rs"));
            assert!(pending.names_held() <= MAX_NAMES_PER_DIR);
        }
        assert_eq!(pending.take(), vec![Change::Rescan { dir }]);
        assert!(pending.since.is_none());
        assert_eq!(pending.names_held(), 0);
    }

    #[test]
    fn repeated_names_should_merge() {
        let mut pending = Pending::default();
        let dir = rel("");
        for _ in 0..1_000 {
            pending.add_name(&dir, "a.txt");
            pending.add_name(&dir, "b.txt");
        }
        assert_eq!(
            pending.take(),
            vec![Change::Entries {
                dir,
                names: vec!["a.txt".into(), "b.txt".into()],
            }]
        );
    }

    #[test]
    fn events_should_map_to_their_watched_directory() {
        let mut state = State::default();
        let base = PathBuf::from(r"\\?\C:\p");
        state.watched.insert(base.clone(), rel(""));
        state.watched.insert(base.join("src"), rel("src"));
        let event = Event::new(notify::EventKind::Any)
            .add_path(base.join("a.txt"))
            .add_path(base.join("src").join("b.rs"))
            .add_path(base.join("src").join("deep").join("c.rs"))
            .add_path(PathBuf::from(r"\\?\C:\other\d.txt"));
        state.record(Ok(event));
        let mut batch = state.pending.take();
        batch.sort_by_key(|c| format!("{c:?}"));
        assert_eq!(
            batch,
            vec![
                Change::Entries {
                    dir: rel(""),
                    names: vec!["a.txt".into()],
                },
                Change::Entries {
                    dir: rel("src"),
                    names: vec!["b.rs".into()],
                },
            ]
        );
    }

    #[test]
    fn lost_events_should_rescan_every_watched_directory() {
        let mut state = State::default();
        let base = PathBuf::from(r"\\?\C:\p");
        state.watched.insert(base.clone(), rel(""));
        state.watched.insert(base.join("src"), rel("src"));
        state.record(Ok(
            Event::new(notify::EventKind::Other).set_flag(notify::event::Flag::Rescan)
        ));
        let mut batch = state.pending.take();
        batch.sort_by_key(|c| format!("{c:?}"));
        assert_eq!(
            batch,
            vec![
                Change::Rescan { dir: rel("") },
                Change::Rescan { dir: rel("src") }
            ]
        );
        state.record(Err(notify::Error::generic("overflow")));
        assert_eq!(state.pending.take().len(), 2);
    }

    #[test]
    fn removing_the_watched_directory_should_ask_for_a_rescan() {
        let mut state = State::default();
        let base = PathBuf::from(r"\\?\C:\p");
        state.watched.insert(base.join("src"), rel("src"));
        state.record(Ok(
            Event::new(notify::EventKind::Any).add_path(base.join("src"))
        ));
        assert_eq!(
            state.pending.take(),
            vec![Change::Rescan { dir: rel("src") }]
        );
    }

    #[test]
    fn a_change_inside_a_watched_directory_should_not_rescan_it() {
        use notify::event::{ModifyKind, RemoveKind, RenameMode};
        let mut state = State::default();
        let base = PathBuf::from(r"\\?\C:\p");
        state.watched.insert(base.clone(), rel(""));
        state.watched.insert(base.join("src"), rel("src"));
        // The parent's watch reports `src` as modified when a file inside it changes.
        state.record(Ok(
            Event::new(notify::EventKind::Modify(ModifyKind::Any)).add_path(base.join("src"))
        ));
        assert_eq!(
            state.pending.take(),
            vec![Change::Entries {
                dir: rel(""),
                names: vec!["src".into()],
            }]
        );
        for kind in [
            notify::EventKind::Remove(RemoveKind::Folder),
            notify::EventKind::Modify(ModifyKind::Name(RenameMode::From)),
        ] {
            state.record(Ok(Event::new(kind).add_path(base.join("src"))));
            let mut batch = state.pending.take();
            batch.sort_by_key(|c| format!("{c:?}"));
            assert_eq!(
                batch,
                vec![
                    Change::Entries {
                        dir: rel(""),
                        names: vec!["src".into()],
                    },
                    Change::Rescan { dir: rel("src") },
                ],
                "{kind:?}"
            );
        }
    }
}

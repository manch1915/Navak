//! The file index of the `@` menu: every file and folder under a session's
//! folder that `.gitignore` and the global git excludes let through, hidden
//! ones left out, read on a background thread and searched there.
//!
//! The index is bounded: at most [`Limits::entries`] entries and
//! [`Limits::bytes`] bytes of path text, and the walk stops after
//! [`Limits::time`]; an index that hit a bound says so ([`FileIndex::truncated`]).
//! Paths are kept in one string with their ends in a second array, so
//! 200,000 paths cost their text and four bytes each, not an allocation
//! apiece. The view builds it when the `@` menu first opens, rebuilds it
//! when it is older than [`STALE_AFTER`] at the next opening, and drops it
//! when the session is no longer shown or the menu has been idle.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use std::time::{Duration, Instant};

use ignore::WalkBuilder;

use super::buffer::ChipKind;
use super::fuzzy::{self, Kind, Needle, Scratch};
use super::menu::{Group, MenuItem};
use crate::sessions::search::Ticket;

/// An index older than this is rebuilt the next time the menu opens; until
/// the new one is ready the old one answers.
pub const STALE_AFTER: Duration = Duration::from_secs(10);

/// The most rows a search hands to the menu.
pub const MAX_HITS: usize = 200;

/// How many entries are scored between two looks at the ticket.
const CANCEL_CHECK_EVERY: usize = 1024;

/// Bounds of one index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Entries (files and folders).
    pub entries: usize,
    /// Bytes of path text.
    pub bytes: usize,
    /// How long the walk may take.
    pub time: Duration,
}

impl Default for Limits {
    /// 250,000 entries (200,000 files and their folders), 24 MiB of text,
    /// 20 seconds: a large monorepo with its build output ignored fits; a
    /// home folder does not, and says so.
    fn default() -> Self {
        Self {
            entries: 250_000,
            bytes: 24 * 1024 * 1024,
            time: Duration::from_secs(20),
        }
    }
}

/// The paths of one folder, relative to it, with `/` between parts; a
/// folder ends in `/`. Sorted.
#[derive(Debug)]
pub struct FileIndex {
    root: PathBuf,
    text: String,
    /// The end of each path in `text`; a path starts where the previous ends.
    ends: Vec<u32>,
    truncated: bool,
    built_at: Instant,
    took: Duration,
}

impl FileIndex {
    /// Walks `root` within `limits`. Blocks: meant for a background thread.
    /// A folder that cannot be read gives an empty index.
    pub fn build(root: &Path, limits: Limits) -> Self {
        Self::build_until(root, limits, &AtomicBool::new(false))
            .unwrap_or_else(|| Self::from_sorted(root, Vec::new(), true, Instant::now()))
    }

    /// [`Self::build`] that stops as soon as `cancel` is set and then gives
    /// `None`: the session was left or the window closed.
    ///
    /// One thread and the walker's iterator: it reads each folder as it
    /// goes (`walkdir` keeps at most a few folders open and streams their
    /// entries), so a folder of a million entries is never held in memory
    /// whole. The parallel walker of `ignore` reads every folder into a list
    /// before the first entry reaches the bounds. Bounds, the time and
    /// `cancel` are checked at every entry, error or not.
    pub fn build_until(root: &Path, limits: Limits, cancel: &AtomicBool) -> Option<Self> {
        let started = Instant::now();
        let deadline = started + limits.time;
        let mut paths = Vec::new();
        let mut bytes = 0usize;
        let mut truncated = false;
        let walk = WalkBuilder::new(root)
            .hidden(true)
            .parents(true)
            // In this walker every rule file costs a probe per folder, and a
            // probe for a file that is not there costs about as much as a
            // read on Windows: `.ignore` and `.git/info/exclude` would treble
            // the walk for rules few projects have. `.gitignore` and the
            // global excludes stay.
            .ignore(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(false)
            // Not every project is a repository; its `.gitignore` still says
            // what is not worth offering.
            .require_git(false)
            .follow_links(false)
            .build();
        for entry in walk {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            if Instant::now() >= deadline {
                truncated = true;
                break;
            }
            // An unreadable folder or a broken link is left out, not fatal.
            let Ok(entry) = entry else {
                continue;
            };
            if entry.depth() == 0 {
                continue;
            }
            let Ok(relative) = entry.path().strip_prefix(root) else {
                continue;
            };
            // A name that is not UTF-8 cannot be written into a message.
            let Some(relative) = relative.to_str() else {
                continue;
            };
            let mut path = relative.replace('\\', "/");
            if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                path.push('/');
            }
            if paths.len() >= limits.entries || bytes + path.len() > limits.bytes {
                truncated = true;
                break;
            }
            bytes += path.len();
            paths.push(path);
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        paths.sort_unstable();
        Some(Self::from_sorted(root, paths, truncated, started))
    }

    /// An index of `paths` as they are (sorted by the caller), for tests and
    /// for a walk that already gathered them.
    fn from_sorted(root: &Path, paths: Vec<String>, truncated: bool, started: Instant) -> Self {
        let total: usize = paths.iter().map(String::len).sum();
        let mut text = String::with_capacity(total);
        let mut ends = Vec::with_capacity(paths.len());
        for path in &paths {
            // The byte bound keeps `text` far below 4 GiB.
            let end = u32::try_from(text.len() + path.len()).unwrap_or(u32::MAX);
            if end == u32::MAX {
                break;
            }
            text.push_str(path);
            ends.push(end);
        }
        Self {
            root: root.to_owned(),
            text,
            ends,
            truncated,
            built_at: Instant::now(),
            took: started.elapsed(),
        }
    }

    /// The folder it indexes.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// How many entries it holds.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether it holds nothing.
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Whether the walk stopped at a bound before the end.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// How long the walk took.
    pub fn took(&self) -> Duration {
        self.took
    }

    /// Whether it is older than [`STALE_AFTER`].
    pub fn is_stale(&self) -> bool {
        self.built_at.elapsed() > STALE_AFTER
    }

    /// Bytes it keeps in memory.
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.text.capacity()
            + self.ends.capacity() * std::mem::size_of::<u32>()
            + self.root.as_os_str().len()
    }

    /// The path of entry `index`.
    pub fn path(&self, index: usize) -> &str {
        let start = match index.checked_sub(1) {
            Some(previous) => self.ends.get(previous).copied().unwrap_or(0) as usize,
            None => 0,
        };
        let end = self.ends.get(index).copied().unwrap_or(0) as usize;
        self.text.get(start..end).unwrap_or_default()
    }

    /// Every path, in order.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        (0..self.len()).map(|index| self.path(index))
    }
}

/// Walks running at once in the whole window; a walk stuck in a slow
/// file system call cannot make more pile up behind it.
pub const MAX_WALKS: usize = 2;

static WALKS: AtomicUsize = AtomicUsize::new(0);

/// A place among the [`MAX_WALKS`] walks; given back when dropped.
#[derive(Debug)]
pub struct WalkSlot(());

impl WalkSlot {
    /// A place, or `None` when all are taken.
    pub fn take() -> Option<Self> {
        let mut taken = WALKS.load(Ordering::Acquire);
        loop {
            if taken >= MAX_WALKS {
                return None;
            }
            match WALKS.compare_exchange(taken, taken + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self(())),
                Err(now) => taken = now,
            }
        }
    }
}

impl Drop for WalkSlot {
    fn drop(&mut self) {
        WALKS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// How deep a path lies: its `/`s, a folder's own trailing one left out.
fn depth(path: &str) -> usize {
    path.trim_end_matches('/').matches('/').count()
}

/// Entries scored by one thread at least: below this a second thread
/// costs more than it saves.
const PER_THREAD: usize = 16_384;

/// Every matching entry as `(score, index)`, in index order. A large index
/// is scored on up to four threads, each over its own slice. `None` when
/// `ticket` was cancelled.
fn score_all(
    index: &FileIndex,
    needle: Option<&Needle>,
    ticket: &Ticket,
) -> Option<Vec<(u32, usize)>> {
    let score_range = |range: std::ops::Range<usize>| {
        let mut scratch = Scratch::default();
        fuzzy::with_matcher(Kind::Paths, |matcher| {
            let mut found = Vec::new();
            for at in range {
                if at % CANCEL_CHECK_EVERY == 0 && ticket.is_cancelled() {
                    return None;
                }
                if let Some(score) = fuzzy::score(needle, index.path(at), matcher, &mut scratch) {
                    found.push((score, at));
                }
            }
            Some(found)
        })
    };
    let len = index.len();
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 4)
        .min(len.div_ceil(PER_THREAD).max(1));
    if threads <= 1 {
        return score_range(0..len);
    }
    let chunk = len.div_ceil(threads);
    let parts: Vec<Option<Vec<(u32, usize)>>> = std::thread::scope(|scope| {
        // Every part starts before any is joined: they run side by side.
        let mut handles = Vec::with_capacity(threads);
        for part in 0..threads {
            let range = part * chunk..((part + 1) * chunk).min(len);
            handles.push(scope.spawn(move || score_range(range)));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().ok().flatten())
            .collect()
    });
    let mut found = Vec::new();
    for part in parts {
        found.extend(part?);
    }
    Some(found)
}

/// The best [`MAX_HITS`] entries for `text` typed after `@`, best first:
/// higher score, then the shorter path, then the path itself. With nothing
/// typed, the shallowest entries come first. `None` when `ticket` was
/// cancelled on the way.
pub fn search(index: &FileIndex, text: &str, ticket: &Ticket) -> Option<Vec<MenuItem>> {
    let needle = Needle::parse(text);
    let mut scratch = Scratch::default();
    let found = score_all(index, needle.as_ref(), ticket)?;
    let mut hits: Vec<(u32, usize)> = found;
    let order = |a: &(u32, usize), b: &(u32, usize)| {
        let (pa, pb) = (index.path(a.1), index.path(b.1));
        b.0.cmp(&a.0)
            .then_with(|| {
                if needle.is_none() {
                    depth(pa).cmp(&depth(pb))
                } else {
                    pa.len().cmp(&pb.len())
                }
            })
            .then_with(|| pa.cmp(pb))
    };
    if hits.len() > MAX_HITS {
        hits.select_nth_unstable_by(MAX_HITS - 1, order);
        hits.truncate(MAX_HITS);
    }
    hits.sort_unstable_by(order);
    if ticket.is_cancelled() {
        return None;
    }
    let items = fuzzy::with_matcher(Kind::Paths, |matcher| {
        hits.iter()
            .map(|&(score, at)| {
                let path = index.path(at);
                MenuItem {
                    label: path.to_owned(),
                    detail: None,
                    hint: None,
                    group: Group::Files,
                    chip: ChipKind::Path(path.to_owned()),
                    highlights: fuzzy::highlights(needle.as_ref(), path, matcher, &mut scratch),
                    score,
                }
            })
            .collect()
    });
    Some(items)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::sessions::search::Searches;

    fn write(root: &Path, path: &str) {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("folder");
        }
        fs::write(full, b"x").expect("file");
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp");
        let root = dir.path();
        fs::write(root.join(".gitignore"), "target/\n*.log\n").expect("gitignore");
        for path in [
            "src/main.rs",
            "src/composer/menu.rs",
            "docs/Отчёт за ноябрь.md",
            "docs/ёлка.txt",
            "target/debug/navak.exe",
            "build.log",
            ".hidden/secret.txt",
            ".env",
        ] {
            write(root, path);
        }
        dir
    }

    fn found(index: &FileIndex, text: &str) -> Vec<String> {
        let searches = Searches::default();
        search(index, text, &searches.begin())
            .unwrap_or_default()
            .into_iter()
            .map(|item| item.label)
            .collect()
    }

    #[test]
    fn gitignore_and_hidden_entries_stay_out_and_folders_end_in_a_slash() {
        let dir = tree();
        let index = FileIndex::build(dir.path(), Limits::default());
        let paths: Vec<&str> = index.paths().collect();
        assert_eq!(
            paths,
            [
                "docs/",
                // Byte order: «О» (U+041E) before «ё» (U+0451).
                "docs/Отчёт за ноябрь.md",
                "docs/ёлка.txt",
                "src/",
                "src/composer/",
                "src/composer/menu.rs",
                "src/main.rs",
            ]
        );
        assert!(!index.truncated());
        assert!(index.bytes() > 0);
    }

    #[test]
    fn cyrillic_names_with_yo_and_spaces_are_found_and_chip_in_quotes() {
        let dir = tree();
        let index = FileIndex::build(dir.path(), Limits::default());
        assert_eq!(found(&index, "елка"), ["docs/ёлка.txt"]);
        let searches = Searches::default();
        let hits = search(&index, "отчет ноябрь", &searches.begin()).unwrap_or_default();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].chip.wire(), "@\"docs/Отчёт за ноябрь.md\"");
    }

    #[test]
    fn a_name_match_comes_before_a_longer_path_and_nothing_typed_shows_the_top() {
        let dir = tree();
        let index = FileIndex::build(dir.path(), Limits::default());
        assert_eq!(
            found(&index, "main").first().map(String::as_str),
            Some("src/main.rs")
        );
        assert_eq!(
            found(&index, ""),
            [
                "docs/",
                "src/",
                "docs/Отчёт за ноябрь.md",
                "docs/ёлка.txt",
                "src/composer/",
                "src/main.rs",
                "src/composer/menu.rs",
            ]
        );
    }

    #[test]
    fn the_index_stops_at_its_bound_and_says_so() {
        let dir = tempfile::tempdir().expect("temp");
        for n in 0..50 {
            write(dir.path(), &format!("f{n:02}.txt"));
        }
        let limits = Limits {
            entries: 20,
            ..Limits::default()
        };
        let index = FileIndex::build(dir.path(), limits);
        assert!(index.truncated());
        assert!(index.len() <= 20, "{}", index.len());
    }

    #[test]
    fn a_cancelled_walk_stops_and_gives_nothing() {
        let dir = tree();
        let cancel = AtomicBool::new(true);
        assert!(
            FileIndex::build_until(dir.path(), Limits::default(), &cancel).is_none(),
            "a walk went on after the session was left"
        );
    }

    #[test]
    fn the_time_bound_holds_for_a_walk_of_few_entries() {
        let dir = tree();
        let limits = Limits {
            time: Duration::ZERO,
            ..Limits::default()
        };
        let index = FileIndex::build(dir.path(), limits);
        assert!(
            index.truncated(),
            "a walk past its time bound said it was complete"
        );
    }

    #[test]
    fn no_more_walks_run_at_once_than_the_bound() {
        let held: Vec<WalkSlot> = std::iter::from_fn(WalkSlot::take)
            .take(MAX_WALKS + 5)
            .collect();
        assert!(
            held.len() <= MAX_WALKS,
            "{} walks at once, the bound is {MAX_WALKS}",
            held.len()
        );
        drop(held);
        assert!(WalkSlot::take().is_some(), "a slot came back");
    }

    #[test]
    fn a_wide_folder_stops_at_the_entry_bound() {
        let dir = tempfile::tempdir().expect("temp");
        for n in 0..3000 {
            write(dir.path(), &format!("w{n:04}.txt"));
        }
        let limits = Limits {
            entries: 100,
            ..Limits::default()
        };
        let index = FileIndex::build(dir.path(), limits);
        assert!(index.truncated());
        assert!(index.len() <= 100, "{}", index.len());
    }

    #[test]
    fn a_cancelled_search_hands_back_nothing() {
        let index = FileIndex::from_sorted(
            Path::new("."),
            (0..5000).map(|n| format!("a/{n}.rs")).collect(),
            false,
            Instant::now(),
        );
        let searches = Searches::default();
        let ticket = searches.begin();
        let _newer = searches.begin();
        assert!(search(&index, "rs", &ticket).is_none());
    }

    #[test]
    fn a_missing_folder_gives_an_empty_index() {
        let index = FileIndex::build(Path::new("Z:/no/such/folder/navak"), Limits::default());
        assert!(index.is_empty());
    }

    /// Writes `count` files into `root`: nested folders like a source tree,
    /// with an ignored build folder of as many files again.
    fn generate(root: &Path, count: usize) {
        fs::write(
            root.join(".gitignore"),
            "target/
",
        )
        .expect("gitignore");
        for n in 0..count {
            // One name in twenty in Cyrillic, about twenty files a folder.
            let name = if n % 20 == 7 {
                format!("отчёт_{n:06}.md")
            } else {
                format!("module_{n:06}.rs")
            };
            let path = format!("crates/c{:02}/src/m{:03}/{name}", n % 40, (n / 40) % 250);
            write(root, &path);
        }
        for n in 0..count.min(20_000) {
            write(root, &format!("target/debug/deps/o{n:06}.o"));
        }
    }

    /// Walk and search times and the index's memory on generated trees of
    /// 15,000 and 200,000 files: `cargo test -p navak-app --release --lib
    /// file_index_measure -- --ignored --nocapture`. Prints `INDEX` lines.
    #[test]
    #[ignore = "a measurement: writes 235,000 files into a temporary folder"]
    fn file_index_measure() {
        for count in [15_000usize, 200_000] {
            let dir = tempfile::tempdir().expect("temp");
            let made = Instant::now();
            generate(dir.path(), count);
            let made = made.elapsed();
            let before = navak_win::process::memory_of(std::process::id())
                .map(|m| m.private_bytes)
                .unwrap_or_default();
            let index = FileIndex::build(dir.path(), Limits::default());
            let after = navak_win::process::memory_of(std::process::id())
                .map(|m| m.private_bytes)
                .unwrap_or_default();
            // A second walk: the folder is in the system's cache now.
            let warm = FileIndex::build(dir.path(), Limits::default());
            println!(
                "INDEX files={count} entries={} truncated={} walk_cold_ms={} walk_warm_ms={} index_bytes={} private_delta_bytes={} generate_s={:.1}",
                index.len(),
                index.truncated(),
                index.took().as_millis(),
                warm.took().as_millis(),
                index.bytes(),
                after.saturating_sub(before),
                made.as_secs_f64(),
            );
            drop(warm);
            let searches = Searches::default();
            for query in ["", "m", "module", "отчет 0123", "c07 m120 rs", "zzzz"] {
                let mut times = Vec::new();
                let mut hits = 0;
                for _ in 0..5 {
                    let start = Instant::now();
                    hits = search(&index, query, &searches.begin()).map_or(0, |h| h.len());
                    times.push(start.elapsed().as_secs_f64() * 1000.);
                }
                times.sort_by(f64::total_cmp);
                println!(
                    "INDEX files={count} query={query:?} hits={hits} search_ms_median={:.1} search_ms_max={:.1}",
                    times[2], times[4]
                );
            }
        }
    }
}

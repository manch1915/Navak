//! One directory of the tree, in pages.
//!
//! [`list`] reads one directory (never the whole tree) and returns its entries sorted
//! directories first, then by name without regard to case. Each entry says whether it is a
//! directory, a file or a link, its size, and whether git ignores it. Ignore rules come from
//! the `ignore` crate, the same rules git uses: `.gitignore` files from the root down,
//! `.git/info/exclude`, the global excludes file and `.ignore`. Ignored entries are listed
//! and marked, not hidden; the `.git` directory itself is not listed.
//!
//! Git status is not computed here: the caller passes what it already knows as
//! [`GitMarks`], and each node carries its mark.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::windows::fs::FileTypeExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use ignore::WalkBuilder;

use crate::Error;
use crate::path::{RelPath, Root, pin};

/// Page size when the caller passes `0`.
pub const DEFAULT_PAGE: usize = 200;
/// Largest page.
pub const MAX_PAGE: usize = 2000;
/// Most entries read from one directory; the rest are left out and the page says so.
pub const MAX_DIR_ENTRIES: usize = 100_000;

/// What an entry is. Links are reported as links and never followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A directory.
    Dir,
    /// A regular file.
    File,
    /// A symbolic link or a junction; `dir` when it is a directory link.
    Link {
        /// Whether the link is a directory link (junctions always are).
        dir: bool,
    },
}

/// One entry of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node<S> {
    /// The entry's name.
    pub name: String,
    /// Its path from the root.
    pub path: RelPath,
    /// Directory, file or link.
    pub kind: NodeKind,
    /// Size in bytes, for files.
    pub size: Option<u64>,
    /// Whether git ignore rules exclude it (or a directory above it).
    pub ignored: bool,
    /// The caller's git mark for exactly this path.
    pub git: Option<S>,
    /// For directories: whether any path below it has a git mark.
    pub marks_inside: bool,
}

/// Where the next page starts. Opaque: pass back what [`Page::next`] gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor(String);

impl Cursor {
    /// The cursor as text, for sending to a client.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// A cursor from text a client sent back; checked when used.
    pub fn from_text(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    fn of(key: &SortKey) -> Self {
        Self(format!("{}:{}", u8::from(!key.dir), key.name))
    }

    fn key(&self) -> Result<SortKey, Error> {
        let (rank, name) = self.0.split_once(':').ok_or(Error::InvalidCursor)?;
        let dir = match rank {
            "0" => true,
            "1" => false,
            _ => return Err(Error::InvalidCursor),
        };
        if name.is_empty() {
            return Err(Error::InvalidCursor);
        }
        Ok(SortKey::new(dir, name.to_owned()))
    }
}

/// One page of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<S> {
    /// Entries of this page, in order.
    pub nodes: Vec<Node<S>>,
    /// Where the next page starts, or `None` on the last page.
    pub next: Option<Cursor>,
    /// Entries in the whole directory (after leaving out `.git` and unreadable names).
    pub total: usize,
    /// Whether the directory had more than [`MAX_DIR_ENTRIES`] entries and some were left out.
    pub truncated: bool,
    /// Entries left out because their names are not valid Unicode.
    pub skipped: usize,
}

/// Git marks for paths, from the caller: `/`-separated paths relative to the root.
#[derive(Debug, Clone)]
pub struct GitMarks<S> {
    map: BTreeMap<String, S>,
}

impl<S> Default for GitMarks<S> {
    fn default() -> Self {
        Self {
            map: BTreeMap::new(),
        }
    }
}

impl<S> GitMarks<S> {
    /// No marks.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a mark; `\` in `path` counts as `/`.
    pub fn insert(&mut self, path: &str, mark: S) {
        self.map.insert(normalize(path), mark);
    }

    fn get(&self, path: &str) -> Option<&S> {
        self.map.get(path)
    }

    fn any_below(&self, dir: &str) -> bool {
        let prefix = format!("{dir}/");
        self.map
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(key, _)| key.starts_with(&prefix))
    }
}

impl<S> FromIterator<(String, S)> for GitMarks<S> {
    fn from_iter<I: IntoIterator<Item = (String, S)>>(iter: I) -> Self {
        let mut marks = Self::new();
        for (path, mark) in iter {
            marks.insert(&path, mark);
        }
        marks
    }
}

fn normalize(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SortKey {
    dir: bool,
    folded: String,
    name: String,
}

impl SortKey {
    fn new(dir: bool, name: String) -> Self {
        Self {
            dir,
            folded: name.to_lowercase(),
            name,
        }
    }
}

impl Ord for SortKey {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .dir
            .cmp(&self.dir)
            .then_with(|| self.folded.cmp(&other.folded))
            .then_with(|| self.name.cmp(&other.name))
    }
}

impl PartialOrd for SortKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct Entry {
    key: SortKey,
    kind: NodeKind,
    size: Option<u64>,
}

/// One page of the directory `path` below `root`.
///
/// `limit` is the page size (`0` means [`DEFAULT_PAGE`], larger than [`MAX_PAGE`] is cut).
/// `cursor` is `None` for the first page, then [`Page::next`] of the previous one. A
/// directory that changes between pages is read again each time, so no entry is shown twice
/// and none that existed throughout is skipped.
pub fn list<S: Clone>(
    root: &Root,
    path: &RelPath,
    cursor: Option<&Cursor>,
    limit: usize,
    git: &GitMarks<S>,
) -> Result<Page<S>, Error> {
    list_within(root, path, cursor, limit, git, IGNORE_WALK_BUDGET)
}

/// Most entries the ignore-rule walk looks at for one page; past it the page carries no
/// ignore marks.
pub const IGNORE_WALK_BUDGET: usize = 2 * MAX_DIR_ENTRIES;
/// Deepest directory whose entries get ignore marks: one rule file is read per level.
pub const MAX_IGNORE_DEPTH: usize = 64;

/// [`list`] with the ignore-rule walk held to `budget` entries.
fn list_within<S: Clone>(
    root: &Root,
    path: &RelPath,
    cursor: Option<&Cursor>,
    limit: usize,
    git: &GitMarks<S>,
    budget: usize,
) -> Result<Page<S>, Error> {
    let after = cursor.map(Cursor::key).transpose()?;
    let limit = match limit {
        0 => DEFAULT_PAGE,
        n => n.min(MAX_PAGE),
    };
    // Held until the page is built: the directory and every folder above it stay what
    // was checked while they are read.
    let pinned = pin(root, path)?;
    if !pinned.meta.is_dir() {
        return Err(Error::NotADirectory);
    }

    crate::path::between_steps();
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut skipped = 0;
    let reader = fs::read_dir(&pinned.path).map_err(|e| Error::io("list", e))?;
    for item in reader {
        let item = item.map_err(|e| Error::io("list", e))?;
        let Ok(name) = item.file_name().into_string() else {
            skipped += 1;
            continue;
        };
        if name.eq_ignore_ascii_case(".git") {
            continue;
        }
        if entries.len() == MAX_DIR_ENTRIES {
            truncated = true;
            break;
        }
        // On Windows both come from the directory listing itself and do not follow links.
        let file_type = item.file_type().map_err(|e| Error::io("list", e))?;
        let (kind, size) = if file_type.is_symlink() {
            (
                NodeKind::Link {
                    dir: file_type.is_symlink_dir(),
                },
                None,
            )
        } else if file_type.is_dir() {
            (NodeKind::Dir, None)
        } else {
            let len = item.metadata().map(|m| m.len()).ok();
            (NodeKind::File, len)
        };
        let dir = matches!(kind, NodeKind::Dir | NodeKind::Link { dir: true });
        entries.push(Entry {
            key: SortKey::new(dir, name),
            kind,
            size,
        });
    }
    entries.sort_unstable_by(|a, b| a.key.cmp(&b.key));
    let total = entries.len();

    let start = match &after {
        Some(key) => entries.partition_point(|e| e.key <= *key),
        None => 0,
    };
    let end = (start + limit).min(total);
    let next = (end < total)
        .then(|| entries.get(end.wrapping_sub(1)).map(|e| Cursor::of(&e.key)))
        .flatten();

    let page = entries.get(start..end).unwrap_or_default();
    let wanted: HashSet<&str> = page.iter().map(|e| e.key.name.as_str()).collect();
    // `None`: the walk would cost too much; the page goes without ignore marks.
    let visible = if page.is_empty() {
        None
    } else {
        not_ignored(root, path, &wanted, budget)
    };
    drop(pinned);
    let dir_slash = path.as_slash();
    let mut nodes = Vec::with_capacity(page.len());
    for entry in page {
        let name = entry.key.name.clone();
        let rel = path.join(&name);
        let Ok(rel) = rel else {
            // A name Windows allows but a RelPath refuses (for example a trailing dot made
            // by a POSIX tool): it could not be opened by path anyway.
            continue;
        };
        let slash = if dir_slash.is_empty() {
            name.clone()
        } else {
            format!("{dir_slash}/{name}")
        };
        nodes.push(Node {
            ignored: visible.as_ref().is_some_and(|v| !v.contains(&name)),
            git: git.get(&slash).cloned(),
            marks_inside: matches!(entry.kind, NodeKind::Dir) && git.any_below(&slash),
            name,
            path: rel,
            kind: entry.kind,
            size: entry.size,
        });
    }
    Ok(Page {
        nodes,
        next,
        total,
        truncated,
        skipped,
    })
}

/// The names of `wanted` in `dir` that ignore rules let through, or `None` when finding
/// out would mean looking at more than `budget` entries or `dir` is deeper than
/// [`MAX_IGNORE_DEPTH`].
///
/// Walks from the root down the chain of `dir`'s parts only, so every `.gitignore` on the
/// way applies, and a directory ignored higher up yields nothing (all its entries are
/// ignored). Links are not followed. Only names of `wanted` are kept.
fn not_ignored(
    root: &Root,
    dir: &RelPath,
    wanted: &HashSet<&str>,
    budget: usize,
) -> Option<HashSet<String>> {
    let chain: Vec<String> = dir.parts().iter().map(|p| p.to_lowercase()).collect();
    let depth = chain.len();
    if depth > MAX_IGNORE_DEPTH {
        return None;
    }
    let seen = Arc::new(AtomicUsize::new(0));
    let mut builder = WalkBuilder::new(root.path());
    builder
        .hidden(false)
        .parents(true)
        .follow_links(false)
        .max_depth(Some(depth + 1))
        .filter_entry({
            let seen = Arc::clone(&seen);
            move |entry| {
                // Past the budget every entry is let through, so that the walk below gets
                // control back at once and stops.
                if seen.fetch_add(1, AtomicOrdering::Relaxed) >= budget {
                    return true;
                }
                let d = entry.depth();
                if d == 0 || d > depth {
                    return true;
                }
                let want = chain.get(d - 1);
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| Some(&name.to_lowercase()) == want)
            }
        });
    let mut visible = HashSet::new();
    for entry in builder.build() {
        if seen.load(AtomicOrdering::Relaxed) > budget {
            return None;
        }
        let Ok(entry) = entry else { continue };
        if entry.depth() != depth + 1 {
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && wanted.contains(name)
        {
            visible.insert(name.to_owned());
        }
    }
    (seen.load(AtomicOrdering::Relaxed) <= budget).then_some(visible)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_should_sort_first_then_names_without_case() {
        let mut keys = [
            SortKey::new(false, "b.txt".into()),
            SortKey::new(true, "Zeta".into()),
            SortKey::new(false, "A.txt".into()),
            SortKey::new(true, "alpha".into()),
        ];
        keys.sort();
        let names: Vec<&str> = keys.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Zeta", "A.txt", "b.txt"]);
    }

    #[test]
    fn a_cursor_should_round_trip_and_refuse_garbage() {
        let key = SortKey::new(true, "src".into());
        assert_eq!(Cursor::of(&key).key().ok(), Some(key));
        for bad in ["", "x", "2:a", "0:", "src"] {
            assert!(Cursor::from_text(bad).key().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_directory_over_the_ignore_walk_budget_should_list_without_ignore_marks() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir(dir.path().join(".git")).unwrap_or_default();
        std::fs::write(dir.path().join(".gitignore"), "*.log\n").unwrap_or_default();
        for n in 0..50 {
            std::fs::write(dir.path().join(format!("f{n:02}.txt")), b"x").unwrap_or_default();
        }
        std::fs::write(dir.path().join("a.log"), b"x").unwrap_or_default();
        let root = Root::new(dir.path()).unwrap_or_else(|e| panic!("{e}"));

        let within = list_within::<()>(&root, &RelPath::root(), None, 5, &GitMarks::new(), 10)
            .unwrap_or_else(|e| panic!("{e}"));
        let roomy = list_within::<()>(
            &root,
            &RelPath::root(),
            None,
            5,
            &GitMarks::new(),
            IGNORE_WALK_BUDGET,
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let marked = |page: &Page<()>| {
            page.nodes
                .iter()
                .filter(|n| n.ignored)
                .map(|n| n.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            marked(&within),
            Vec::<String>::new(),
            "the walk went past its budget"
        );
        assert_eq!(marked(&roomy), ["a.log"]);
    }

    #[test]
    fn a_directory_deeper_than_the_ignore_depth_should_get_no_marks() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = Root::new(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        let deep = RelPath::parse(&vec!["d"; MAX_IGNORE_DEPTH + 1].join("/"))
            .unwrap_or_else(|e| panic!("{e}"));
        let wanted: HashSet<&str> = ["a.log"].into_iter().collect();

        assert_eq!(not_ignored(&root, &deep, &wanted, IGNORE_WALK_BUDGET), None);
    }

    #[test]
    fn marks_should_answer_for_a_path_and_below_a_directory() {
        let marks: GitMarks<char> = [("src\\main.rs".to_owned(), 'M'), ("docs/".to_owned(), '?')]
            .into_iter()
            .collect();
        assert_eq!(marks.get("src/main.rs"), Some(&'M'));
        assert_eq!(marks.get("docs"), Some(&'?'));
        assert!(marks.any_below("src"));
        assert!(!marks.any_below("sr"));
        assert!(!marks.any_below("docs"));
    }
}

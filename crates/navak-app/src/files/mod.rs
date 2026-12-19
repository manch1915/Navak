//! The file tree of the session in front, without GPUI: what is loaded,
//! what shows, where the cursor is and what to ask of the engine
//! (`files.list`, `files.watch`, `files.unwatch`, protocol 1.18). The view
//! is [`crate::files_view`].
//!
//! - **Lazy, page by page.** A directory is listed when it is opened, a
//!   page of [`PAGE`] entries at a time; the rest waits behind a «more» row
//!   that the cursor or `Enter` fetches. A closed directory forgets its
//!   children: opening it again lists it afresh, so nothing is kept that
//!   is not shown.
//! - **Flat rows.** What shows is a flat list of rows ([`Row`]) for a
//!   virtual list. Opening, closing or re-reading a directory replaces only
//!   the rows of its subtree ([`FileTree::rows_built`] counts what was
//!   built), so a tree of tens of thousands of rows never rebuilds whole.
//! - **Watching only what is open.** Every open directory is watched
//!   (`files.watch`); closing it, closing the panel or another session in
//!   front unwatches it. A `files.changed` for an open directory reads that
//!   directory again — only it — and keeps what is open below it.
//! - **Quick search.** Letters typed in the tree move the cursor to the
//!   next row shown whose name starts with them (then contains them); the
//!   search covers what is loaded and shown, never asks the engine.

pub mod external;
pub mod strings;
#[cfg(test)]
mod tests;
pub mod viewer;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_ipc::{FileKind, FileListing, FileMark, FileNode, FilesList, FilesWatch, MAX_FILES_PAGE};

use crate::engine::{
    ActionError, FILES_REQUESTS, FileRefusal, PanelOp, PanelReply, PanelRequest, RequestId,
    WORKTREE_REQUESTS,
};

/// Entries asked for per page.
pub const PAGE: u32 = 200;

/// A pause in typing this long starts a new quick search.
pub const SEARCH_RESET: Duration = Duration::from_millis(1000);

/// Index of a node in the tree's arena.
pub type NodeId = usize;

/// The root: the session's folder itself, never shown as a row.
pub const ROOT: NodeId = 0;

/// Why a read did not come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The call failed (the engine, the link).
    Action(ActionError),
    /// The engine refused for a reason the tree tells apart.
    File(FileRefusal),
}

impl Failure {
    fn of(outcome: Result<PanelReply, ActionError>) -> Option<Self> {
        match outcome {
            Ok(PanelReply::FileRefused(refusal)) => Some(Self::File(refusal)),
            Ok(_) => None,
            Err(error) => Some(Self::Action(error)),
        }
    }
}

/// How the listing of a directory stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Load {
    /// Nothing under way.
    #[default]
    Idle,
    /// A page is being read.
    Loading,
    /// The last read failed.
    Failed(Failure),
}

#[derive(Clone, Debug, Default)]
struct Dir {
    expanded: bool,
    children: Vec<NodeId>,
    /// The first page came.
    loaded: bool,
    next_cursor: Option<String>,
    total: u64,
    truncated: bool,
    skipped: u64,
    load: Load,
    /// A `files.watch` went for it and no `files.unwatch` since.
    watched: bool,
    /// Read it again once the read under way is answered.
    again: bool,
}

/// One entry of the tree.
#[derive(Clone, Debug)]
pub struct Node {
    /// The entry's name.
    pub name: String,
    /// Its path from the session's folder, `/`-separated.
    pub path: String,
    /// Directory, file or link.
    pub kind: FileKind,
    /// Size in bytes, for files.
    pub size: Option<u64>,
    /// Excluded by git's ignore rules.
    pub ignored: bool,
    /// Its git state.
    pub git: Option<FileMark>,
    /// For directories: a path below has a git mark.
    pub marks_inside: bool,
    /// 1 for the entries of the folder itself.
    pub depth: u16,
    parent: Option<NodeId>,
    dir: Option<Dir>,
}

impl Node {
    /// Whether it is a directory the tree opens (links are never followed).
    pub fn is_dir(&self) -> bool {
        self.kind == FileKind::Dir
    }

    /// Whether it is open.
    pub fn expanded(&self) -> bool {
        self.dir.as_ref().is_some_and(|dir| dir.expanded)
    }

    fn from_listing(node: FileNode, depth: u16, parent: NodeId) -> Self {
        let dir = (node.kind == FileKind::Dir).then(Dir::default);
        Self {
            name: node.name,
            path: node.path,
            kind: node.kind,
            size: node.size,
            ignored: node.ignored,
            git: node.git,
            marks_inside: node.marks_inside,
            depth,
            parent: Some(parent),
            dir,
        }
    }
}

/// One row the list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// An entry.
    Node(NodeId),
    /// More entries of this directory wait: the next page.
    More(NodeId),
    /// The directory is being read.
    Loading(NodeId),
    /// The directory could not be read.
    Failed(NodeId),
    /// The directory is empty.
    Empty(NodeId),
}

impl Row {
    /// The node the row is of: the entry, or the directory a status row
    /// belongs to.
    pub fn node(self) -> NodeId {
        match self {
            Self::Node(id)
            | Self::More(id)
            | Self::Loading(id)
            | Self::Failed(id)
            | Self::Empty(id) => id,
        }
    }
}

/// What a press of `Enter` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opened {
    /// Nothing.
    Nothing,
    /// A directory opened or closed, or more entries were asked for.
    Tree,
    /// A file to show: its path.
    File(String),
}

/// What the tree tells the user, without its words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The quick search found nothing.
    NotFound(String),
    /// The engine watches too many directories: changes of this one are
    /// not followed.
    WatchRefused,
    /// A link: the tree does not go into it.
    Link,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Asked {
    List {
        session: SessionId,
        path: String,
        /// A read of the directory again (merge), not a next page.
        refresh: bool,
    },
    Watch {
        session: SessionId,
        path: String,
    },
    Unwatch,
}

/// The tree. See the module documentation.
#[derive(Debug)]
pub struct FileTree {
    open: bool,
    session: Option<SessionId>,
    /// The session's folder, as the engine resolved it.
    root_path: Option<String>,
    /// Whether the engine filled in git marks.
    git: bool,
    nodes: Vec<Option<Node>>,
    free: Vec<NodeId>,
    by_path: HashMap<String, NodeId>,
    rows: Vec<Row>,
    cursor: usize,
    asked: Vec<(RequestId, Asked)>,
    next_request: u64,
    rows_built: u64,
    search: String,
    searched_at: Option<Instant>,
    notice: Option<Notice>,
}

impl Default for FileTree {
    fn default() -> Self {
        Self::new()
    }
}

fn root_node() -> Node {
    Node {
        name: String::new(),
        path: String::new(),
        kind: FileKind::Dir,
        size: None,
        ignored: false,
        git: None,
        marks_inside: false,
        depth: 0,
        parent: None,
        dir: Some(Dir::default()),
    }
}

impl FileTree {
    /// A closed tree with nothing loaded.
    pub fn new() -> Self {
        let mut by_path = HashMap::new();
        by_path.insert(String::new(), ROOT);
        Self {
            open: false,
            session: None,
            root_path: None,
            git: false,
            nodes: vec![Some(root_node())],
            free: Vec::new(),
            by_path,
            rows: Vec::new(),
            cursor: 0,
            asked: Vec::new(),
            next_request: 0,
            rows_built: 0,
            search: String::new(),
            searched_at: None,
            notice: None,
        }
    }

    /// Whether a request is the tree's (the lower half of the files'
    /// numbers; the viewer has the upper, [`viewer::VIEWER_REQUESTS`]).
    pub fn owns(request: RequestId) -> bool {
        (FILES_REQUESTS..viewer::VIEWER_REQUESTS).contains(&request.0)
    }

    /// Whether a request is the tree's or the viewer's.
    pub fn owns_any(request: RequestId) -> bool {
        (FILES_REQUESTS..WORKTREE_REQUESTS).contains(&request.0)
    }

    fn ask(&mut self, op: PanelOp, asked: Asked) -> PanelRequest {
        self.next_request += 1;
        let request = RequestId(FILES_REQUESTS + self.next_request);
        self.asked.push((request, asked));
        PanelRequest { request, op }
    }

    // --- Reading the state ---------------------------------------------------------

    /// Whether the panel shows.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The session in front.
    pub fn session(&self) -> Option<&SessionId> {
        self.session.as_ref()
    }

    /// The session's folder, once the engine named it.
    pub fn root_path(&self) -> Option<&str> {
        self.root_path.as_deref()
    }

    /// Whether git marks are shown.
    pub fn has_git(&self) -> bool {
        self.git
    }

    /// The rows shown.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The row under the cursor.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The node of `id`.
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id)?.as_ref()
    }

    /// The loaded node at `path`.
    pub fn id_of(&self, path: &str) -> Option<NodeId> {
        self.by_path.get(path).copied()
    }

    /// The node under the cursor.
    pub fn cursor_node(&self) -> Option<&Node> {
        match self.rows.get(self.cursor)? {
            Row::Node(id) => self.node(*id),
            _ => None,
        }
    }

    /// Rows built since the tree was made: opening a directory builds the
    /// rows of its subtree only.
    pub fn rows_built(&self) -> u64 {
        self.rows_built
    }

    /// Entries loaded, the root left out.
    pub fn loaded(&self) -> usize {
        self.by_path.len() - 1
    }

    /// Directories watched now, the folder itself included.
    pub fn watched(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .nodes
            .iter()
            .flatten()
            .filter(|node| node.dir.as_ref().is_some_and(|dir| dir.watched))
            .map(|node| node.path.clone())
            .collect();
        paths.sort();
        paths
    }

    /// Entries of the directory of `id` the engine counted, and whether it
    /// was cut at its limit, and names it left out.
    pub fn dir_counts(&self, id: NodeId) -> Option<(u64, bool, u64)> {
        let dir = self.node(id)?.dir.as_ref()?;
        Some((dir.total, dir.truncated, dir.skipped))
    }

    /// How the listing of `id` stands.
    pub fn load_of(&self, id: NodeId) -> Load {
        self.node(id)
            .and_then(|node| node.dir.as_ref())
            .map_or(Load::Idle, |dir| dir.load)
    }

    /// Entries of `id` still not loaded.
    pub fn remaining(&self, id: NodeId) -> u64 {
        self.node(id)
            .and_then(|node| node.dir.as_ref())
            .map_or(0, |dir| dir.total.saturating_sub(dir.children.len() as u64))
    }

    /// The quick search typed so far.
    pub fn search(&self) -> &str {
        &self.search
    }

    /// What the tree tells the user.
    pub fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// Whether any read is under way.
    pub fn busy(&self) -> bool {
        self.asked
            .iter()
            .any(|(_, asked)| matches!(asked, Asked::List { .. }))
    }

    // --- Showing -------------------------------------------------------------------

    /// The session in front now; another session forgets the tree and
    /// unwatches what was watched.
    pub fn follow(&mut self, session: Option<SessionId>) -> Vec<PanelRequest> {
        if self.session == session {
            return Vec::new();
        }
        let mut asks = self.unwatch_all();
        self.reset();
        self.session = session;
        if self.open {
            asks.extend(self.expand_dir(ROOT));
        }
        asks
    }

    /// Opens the panel: the folder is listed and watched.
    pub fn show(&mut self) -> Vec<PanelRequest> {
        if self.open {
            return Vec::new();
        }
        self.open = true;
        self.reset();
        self.expand_dir(ROOT)
    }

    /// Closes the panel: everything is unwatched and forgotten.
    pub fn hide(&mut self) -> Vec<PanelRequest> {
        if !self.open {
            return Vec::new();
        }
        self.open = false;
        let asks = self.unwatch_all();
        self.reset();
        asks
    }

    fn reset(&mut self) {
        self.nodes = vec![Some(root_node())];
        self.free.clear();
        self.by_path.clear();
        self.by_path.insert(String::new(), ROOT);
        self.rows.clear();
        self.cursor = 0;
        self.root_path = None;
        self.git = false;
        self.search.clear();
        self.searched_at = None;
        self.notice = None;
        // Answers of what was asked for find nothing now.
        self.asked
            .retain(|(_, asked)| matches!(asked, Asked::Unwatch));
    }

    /// The link is back after an outage: the engine forgot this
    /// connection's watches, so every open directory is watched and read
    /// again.
    pub fn on_connected(&mut self) -> Vec<PanelRequest> {
        if !self.open {
            return Vec::new();
        }
        let open: Vec<NodeId> = self.open_dirs();
        let mut asks = Vec::new();
        for id in open {
            if let Some(dir) = self.dir_mut(id) {
                dir.watched = false;
                dir.load = Load::Idle;
            }
            asks.extend(self.watch(id));
            asks.extend(self.refresh_dir(id));
        }
        self.asked
            .retain(|(request, _)| asks.iter().any(|ask| ask.request == *request));
        asks
    }

    fn open_dirs(&self) -> Vec<NodeId> {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(|(id, node)| {
                let node = node.as_ref()?;
                node.dir.as_ref()?.expanded.then_some(id)
            })
            .collect()
    }

    fn dir_mut(&mut self, id: NodeId) -> Option<&mut Dir> {
        self.nodes.get_mut(id)?.as_mut()?.dir.as_mut()
    }

    fn dir(&self, id: NodeId) -> Option<&Dir> {
        self.node(id)?.dir.as_ref()
    }

    // --- Requests ------------------------------------------------------------------

    fn list(
        &mut self,
        id: NodeId,
        cursor: Option<String>,
        limit: u32,
        refresh: bool,
    ) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let path = self.node(id)?.path.clone();
        let dir = self.dir_mut(id)?;
        if dir.load == Load::Loading {
            // One read of a directory at a time; a change meanwhile reads
            // it again after.
            if refresh {
                dir.again = true;
            }
            return None;
        }
        dir.load = Load::Loading;
        Some(self.ask(
            PanelOp::FilesList(FilesList {
                session_id: session.clone(),
                path: path.clone(),
                cursor,
                limit: Some(limit),
            }),
            Asked::List {
                session,
                path,
                refresh,
            },
        ))
    }

    fn watch(&mut self, id: NodeId) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let path = self.node(id)?.path.clone();
        let dir = self.dir_mut(id)?;
        if dir.watched {
            return None;
        }
        dir.watched = true;
        Some(self.ask(
            PanelOp::FilesWatch(FilesWatch {
                session_id: session.clone(),
                path: path.clone(),
            }),
            Asked::Watch { session, path },
        ))
    }

    fn unwatch(&mut self, id: NodeId) -> Option<PanelRequest> {
        let session = self.session.clone()?;
        let path = self.node(id)?.path.clone();
        let dir = self.dir_mut(id)?;
        if !dir.watched {
            return None;
        }
        dir.watched = false;
        Some(self.ask(
            PanelOp::FilesUnwatch(FilesWatch {
                session_id: session,
                path,
            }),
            Asked::Unwatch,
        ))
    }

    fn unwatch_all(&mut self) -> Vec<PanelRequest> {
        let mut asks = Vec::new();
        for id in 0..self.nodes.len() {
            asks.extend(self.unwatch(id));
        }
        asks
    }

    fn expand_dir(&mut self, id: NodeId) -> Vec<PanelRequest> {
        let Some(dir) = self.dir_mut(id) else {
            return Vec::new();
        };
        dir.expanded = true;
        let mut asks: Vec<PanelRequest> = Vec::new();
        asks.extend(self.watch(id));
        asks.extend(self.list(id, None, PAGE, false));
        self.replace_subtree(id);
        asks
    }

    /// Reads the directory again, as many entries as it shows now (at
    /// least a page), keeping what is open below it.
    fn refresh_dir(&mut self, id: NodeId) -> Option<PanelRequest> {
        let shown = self.dir(id)?.children.len();
        let limit = u32::try_from(shown)
            .unwrap_or(MAX_FILES_PAGE)
            .clamp(PAGE, MAX_FILES_PAGE);
        self.list(id, None, limit, true)
    }

    // --- Answers -------------------------------------------------------------------

    /// The engine answered one of the tree's requests. Returns what to ask
    /// next.
    pub fn on_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let Some(at) = self.asked.iter().position(|(id, _)| *id == request) else {
            return Vec::new();
        };
        let (_, asked) = self.asked.remove(at);
        match asked {
            Asked::Unwatch => Vec::new(),
            Asked::Watch { session, path } => {
                if Some(&session) != self.session.as_ref() {
                    return Vec::new();
                }
                if let Some(failure) = Failure::of(outcome) {
                    if let Some(&id) = self.by_path.get(&path)
                        && let Some(dir) = self.dir_mut(id)
                    {
                        dir.watched = false;
                    }
                    if failure == Failure::File(FileRefusal::TooLarge) {
                        self.notice = Some(Notice::WatchRefused);
                    }
                }
                Vec::new()
            }
            Asked::List {
                session,
                path,
                refresh,
            } => {
                if Some(&session) != self.session.as_ref() {
                    return Vec::new();
                }
                let Some(&id) = self.by_path.get(&path) else {
                    return Vec::new();
                };
                self.listed(id, refresh, outcome)
            }
        }
    }

    fn listed(
        &mut self,
        id: NodeId,
        refresh: bool,
        outcome: Result<PanelReply, ActionError>,
    ) -> Vec<PanelRequest> {
        let expanded = self.dir(id).is_some_and(|dir| dir.expanded);
        let again = self.dir_mut(id).is_some_and(|dir| {
            dir.load = Load::Idle;
            std::mem::take(&mut dir.again)
        });
        if !expanded {
            // Closed meanwhile: what came is not shown.
            return Vec::new();
        }
        match outcome {
            Ok(PanelReply::FileListing(listing)) => {
                if id == ROOT {
                    self.root_path = Some(listing.root.clone());
                    self.git = listing.git;
                }
                let mut asks = if refresh {
                    self.merge(id, *listing)
                } else {
                    self.append(id, *listing);
                    Vec::new()
                };
                if again {
                    asks.extend(self.refresh_dir(id));
                }
                self.replace_subtree(id);
                asks
            }
            other => {
                let failure = Failure::of(other).unwrap_or(Failure::Action(ActionError::Failed));
                if let Some(dir) = self.dir_mut(id) {
                    dir.load = Load::Failed(failure);
                }
                self.replace_subtree(id);
                Vec::new()
            }
        }
    }

    fn alloc(&mut self, node: Node) -> NodeId {
        let path = node.path.clone();
        let id = match self.free.pop() {
            Some(id) => {
                self.nodes[id] = Some(node);
                id
            }
            None => {
                self.nodes.push(Some(node));
                self.nodes.len() - 1
            }
        };
        self.by_path.insert(path, id);
        id
    }

    /// Frees `id` and everything below it; returns the unwatches.
    fn free_subtree(&mut self, id: NodeId) -> Vec<PanelRequest> {
        let mut asks = Vec::new();
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            asks.extend(self.unwatch(at));
            let Some(node) = self.nodes.get_mut(at).and_then(Option::take) else {
                continue;
            };
            self.by_path.remove(&node.path);
            if let Some(dir) = node.dir {
                stack.extend(dir.children);
            }
            self.free.push(at);
        }
        asks
    }

    fn update_dir_counts(&mut self, id: NodeId, listing: &FileListing) {
        if let Some(dir) = self.dir_mut(id) {
            dir.loaded = true;
            dir.next_cursor.clone_from(&listing.next_cursor);
            dir.total = listing.total;
            dir.truncated = listing.truncated;
            dir.skipped = listing.skipped;
        }
    }

    /// A next page: its entries go after those shown; a name already shown
    /// (the directory changed between pages) is not added twice.
    fn append(&mut self, id: NodeId, listing: FileListing) {
        self.update_dir_counts(id, &listing);
        let depth = self.node(id).map_or(1, |node| node.depth + 1);
        let mut added = Vec::new();
        for entry in listing.nodes {
            if self.by_path.contains_key(&entry.path) {
                continue;
            }
            added.push(self.alloc(Node::from_listing(entry, depth, id)));
        }
        if let Some(dir) = self.dir_mut(id) {
            dir.children.extend(added);
        }
    }

    /// The directory read again: entries still there keep their node (and
    /// what is open below them), gone ones are dropped and unwatched, new
    /// ones added, in the engine's order.
    fn merge(&mut self, id: NodeId, listing: FileListing) -> Vec<PanelRequest> {
        self.update_dir_counts(id, &listing);
        let depth = self.node(id).map_or(1, |node| node.depth + 1);
        let old = self
            .dir(id)
            .map(|dir| dir.children.clone())
            .unwrap_or_default();
        let mut keep: Vec<NodeId> = Vec::with_capacity(listing.nodes.len());
        let mut kept = std::collections::HashSet::new();
        for entry in listing.nodes {
            let same = self.by_path.get(&entry.path).copied().filter(|&known| {
                self.node(known)
                    .is_some_and(|node| node.parent == Some(id) && node.kind == entry.kind)
            });
            match same {
                Some(known) => {
                    if let Some(node) = self.nodes.get_mut(known).and_then(Option::as_mut) {
                        node.size = entry.size;
                        node.ignored = entry.ignored;
                        node.git = entry.git;
                        node.marks_inside = entry.marks_inside;
                    }
                    kept.insert(known);
                    keep.push(known);
                }
                // New, or the same name of another kind: the old node, if
                // any, is freed below as gone.
                None => keep.push(self.alloc(Node::from_listing(entry, depth, id))),
            }
        }
        let mut asks = Vec::new();
        for gone in old.into_iter().filter(|child| !kept.contains(child)) {
            // A node replaced under the same path was re-allocated already.
            if self
                .node(gone)
                .is_some_and(|node| self.by_path.get(&node.path) == Some(&gone))
            {
                asks.extend(self.free_subtree(gone));
            } else {
                asks.extend(self.free_orphan(gone));
            }
        }
        if let Some(dir) = self.dir_mut(id) {
            dir.children = keep;
        }
        asks
    }

    /// Frees a node whose path now names another node: only its own
    /// subtree's paths that still point at it leave the index.
    fn free_orphan(&mut self, id: NodeId) -> Vec<PanelRequest> {
        let mut asks = Vec::new();
        let mut stack = vec![id];
        while let Some(at) = stack.pop() {
            asks.extend(self.unwatch(at));
            let Some(node) = self.nodes.get_mut(at).and_then(Option::take) else {
                continue;
            };
            if self.by_path.get(&node.path) == Some(&at) {
                self.by_path.remove(&node.path);
            }
            if let Some(dir) = node.dir {
                stack.extend(dir.children);
            }
            self.free.push(at);
        }
        asks
    }

    // --- Rows ----------------------------------------------------------------------

    /// The depth a row stands at. A row of a node freed a moment ago is one
    /// of the subtree being replaced (nodes are freed only right before
    /// their parent's rows are built again), so it counts as deepest.
    fn row_depth(&self, row: Row) -> u16 {
        match row {
            Row::Node(id) => self.node(id).map_or(u16::MAX, |node| node.depth),
            Row::More(id) | Row::Loading(id) | Row::Failed(id) | Row::Empty(id) => {
                self.node(id).map_or(u16::MAX, |node| node.depth + 1)
            }
        }
    }

    /// The row of node `id`, or `None` (the root has none).
    pub fn row_of(&self, id: NodeId) -> Option<usize> {
        self.rows.iter().position(|row| *row == Row::Node(id))
    }

    /// Rows of what shows below `id`.
    fn subtree_rows(&self, id: NodeId, out: &mut Vec<Row>) {
        let Some(dir) = self.dir(id) else {
            return;
        };
        if !dir.expanded {
            return;
        }
        for &child in &dir.children {
            out.push(Row::Node(child));
            self.subtree_rows(child, out);
        }
        match dir.load {
            Load::Loading => out.push(Row::Loading(id)),
            Load::Failed(_) => out.push(Row::Failed(id)),
            Load::Idle if dir.next_cursor.is_some() => out.push(Row::More(id)),
            Load::Idle if dir.loaded && dir.children.is_empty() => out.push(Row::Empty(id)),
            Load::Idle => {}
        }
    }

    /// Replaces the rows below `id` with what shows now, keeping the
    /// cursor on the same row where it can.
    fn replace_subtree(&mut self, id: NodeId) {
        let (start, depth) = if id == ROOT {
            (0, 0)
        } else {
            match (self.row_of(id), self.node(id)) {
                (Some(row), Some(node)) => (row + 1, node.depth),
                // Not shown: nothing to replace.
                _ => return,
            }
        };
        let mut end = start;
        while end < self.rows.len() && self.row_depth(self.rows[end]) > depth {
            end += 1;
        }
        let mut fresh = Vec::new();
        self.subtree_rows(id, &mut fresh);
        self.rows_built += fresh.len() as u64;
        let under = self.rows.get(self.cursor).copied();
        let added = fresh.len();
        let removed = end - start;
        self.rows.splice(start..end, fresh);
        if self.cursor >= end {
            self.cursor = self.cursor + added - removed;
        } else if self.cursor >= start {
            self.cursor = under
                .and_then(|row| {
                    self.rows[start..start + added]
                        .iter()
                        .position(|r| *r == row)
                        .map(|at| start + at)
                })
                .unwrap_or_else(|| start.saturating_sub(1).min(start + added));
        }
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
    }

    // --- Moving --------------------------------------------------------------------

    /// One row down or up; stepping onto a «more» row fetches the next page.
    pub fn step(&mut self, forward: bool) -> Option<PanelRequest> {
        if self.rows.is_empty() {
            return None;
        }
        self.cursor = if forward {
            (self.cursor + 1).min(self.rows.len() - 1)
        } else {
            self.cursor.saturating_sub(1)
        };
        self.search.clear();
        self.more_under_cursor()
    }

    /// `rows` rows down or up.
    pub fn page(&mut self, forward: bool, rows: usize) -> Option<PanelRequest> {
        if self.rows.is_empty() {
            return None;
        }
        self.cursor = if forward {
            (self.cursor + rows).min(self.rows.len() - 1)
        } else {
            self.cursor.saturating_sub(rows)
        };
        self.search.clear();
        self.more_under_cursor()
    }

    /// The first or the last row.
    pub fn edge(&mut self, last: bool) -> Option<PanelRequest> {
        self.cursor = if last {
            self.rows.len().saturating_sub(1)
        } else {
            0
        };
        self.more_under_cursor()
    }

    /// Puts the cursor on `row` (a click).
    pub fn move_to(&mut self, row: usize) -> Option<PanelRequest> {
        if row < self.rows.len() {
            self.cursor = row;
        }
        self.more_under_cursor()
    }

    fn more_under_cursor(&mut self) -> Option<PanelRequest> {
        match self.rows.get(self.cursor) {
            Some(Row::More(dir)) => self.more(*dir),
            _ => None,
        }
    }

    /// The next page of `dir`.
    pub fn more(&mut self, dir: NodeId) -> Option<PanelRequest> {
        let cursor = self.dir(dir)?.next_cursor.clone()?;
        let ask = self.list(dir, Some(cursor), PAGE, false);
        self.replace_subtree(dir);
        ask
    }

    /// `→`: opens the directory under the cursor, or steps into it when it
    /// is open.
    pub fn expand(&mut self) -> Vec<PanelRequest> {
        let Some(Row::Node(id)) = self.rows.get(self.cursor).copied() else {
            return Vec::new();
        };
        let Some(node) = self.node(id) else {
            return Vec::new();
        };
        if node.kind == FileKind::DirLink {
            self.notice = Some(Notice::Link);
            return Vec::new();
        }
        if !node.is_dir() {
            return Vec::new();
        }
        if node.expanded() {
            if self
                .rows
                .get(self.cursor + 1)
                .is_some_and(|row| self.row_depth(*row) > node.depth)
            {
                self.cursor += 1;
            }
            return Vec::new();
        }
        self.expand_dir(id)
    }

    /// `←`: closes the directory under the cursor, or goes to its parent.
    pub fn collapse(&mut self) -> Vec<PanelRequest> {
        let Some(row) = self.rows.get(self.cursor).copied() else {
            return Vec::new();
        };
        if let Row::Node(id) = row
            && self.node(id).is_some_and(Node::expanded)
        {
            return self.close_dir(id);
        }
        let parent = match row {
            Row::Node(id) => self.node(id).and_then(|node| node.parent),
            other => Some(other.node()),
        };
        if let Some(parent) = parent.filter(|&p| p != ROOT)
            && let Some(at) = self.row_of(parent)
        {
            self.cursor = at;
        }
        Vec::new()
    }

    /// Closes `id`: its children are forgotten and it and everything
    /// open below it unwatched.
    pub fn close_dir(&mut self, id: NodeId) -> Vec<PanelRequest> {
        let children = match self.dir_mut(id) {
            Some(dir) => {
                dir.expanded = false;
                dir.loaded = false;
                dir.next_cursor = None;
                dir.again = false;
                std::mem::take(&mut dir.children)
            }
            None => return Vec::new(),
        };
        let mut asks: Vec<PanelRequest> = self.unwatch(id).into_iter().collect();
        for child in children {
            asks.extend(self.free_subtree(child));
        }
        self.replace_subtree(id);
        asks
    }

    /// `Enter`: a directory opens or closes, a «more» row reads on, a file
    /// is shown.
    pub fn enter(&mut self) -> (Opened, Vec<PanelRequest>) {
        let Some(row) = self.rows.get(self.cursor).copied() else {
            return (Opened::Nothing, Vec::new());
        };
        match row {
            Row::Node(id) => {
                let Some(node) = self.node(id) else {
                    return (Opened::Nothing, Vec::new());
                };
                match node.kind {
                    FileKind::Dir if node.expanded() => (Opened::Tree, self.close_dir(id)),
                    FileKind::Dir => (Opened::Tree, self.expand_dir(id)),
                    FileKind::File => (Opened::File(node.path.clone()), Vec::new()),
                    FileKind::Link | FileKind::DirLink | FileKind::Other => {
                        self.notice = Some(Notice::Link);
                        (Opened::Nothing, Vec::new())
                    }
                }
            }
            Row::More(dir) => (Opened::Tree, self.more(dir).into_iter().collect()),
            Row::Failed(dir) => {
                let ask = if dir == ROOT || self.dir(dir).is_some_and(|d| !d.loaded) {
                    self.list(dir, None, PAGE, false)
                } else {
                    self.refresh_dir(dir)
                };
                self.replace_subtree(dir);
                (Opened::Tree, ask.into_iter().collect())
            }
            Row::Loading(_) | Row::Empty(_) => (Opened::Nothing, Vec::new()),
        }
    }

    /// «Read the node again»: the directory under the cursor (or the one
    /// the file under it is in) is listed again; nothing else is.
    pub fn reload_node(&mut self) -> Option<PanelRequest> {
        let row = self.rows.get(self.cursor).copied();
        let dir = match row {
            None => ROOT,
            Some(Row::Node(id)) => match self.node(id) {
                Some(node) if node.expanded() => id,
                Some(node) => node.parent.unwrap_or(ROOT),
                None => ROOT,
            },
            Some(other) => other.node(),
        };
        let ask = self.refresh_dir(dir);
        self.replace_subtree(dir);
        ask
    }

    /// `files.changed` came for `path` of `session`: an open directory is
    /// read again; nothing else is.
    pub fn on_changed(&mut self, session: &SessionId, path: &str) -> Option<PanelRequest> {
        if self.session.as_ref() != Some(session) || !self.open {
            return None;
        }
        let id = *self.by_path.get(path)?;
        if !self.dir(id).is_some_and(|dir| dir.expanded && dir.loaded) {
            return None;
        }
        let ask = self.refresh_dir(id);
        self.replace_subtree(id);
        ask
    }

    // --- Quick search -------------------------------------------------------------

    /// A letter typed in the tree at `now`: the cursor goes to the first row
    /// from it whose name starts with what was typed (then contains it).
    pub fn type_ahead(&mut self, text: &str, now: Instant) {
        if self
            .searched_at
            .is_none_or(|at| now.saturating_duration_since(at) >= SEARCH_RESET)
        {
            self.search.clear();
        }
        self.searched_at = Some(now);
        self.search.push_str(text);
        self.find(false);
    }

    /// The search without its last letter.
    pub fn search_back(&mut self, now: Instant) {
        self.search.pop();
        self.searched_at = Some(now);
        if !self.search.is_empty() {
            self.find(false);
        }
    }

    /// Ends the search; whether there was one.
    pub fn clear_search(&mut self) -> bool {
        self.searched_at = None;
        let had = !self.search.is_empty();
        self.search.clear();
        if matches!(self.notice, Some(Notice::NotFound(_))) {
            self.notice = None;
        }
        had
    }

    /// The next match after the cursor.
    pub fn search_next(&mut self) {
        if !self.search.is_empty() {
            self.find(true);
        }
    }

    fn find(&mut self, after: bool) {
        let query = self.search.to_lowercase();
        if query.is_empty() || self.rows.is_empty() {
            return;
        }
        let count = self.rows.len();
        let from = if after { self.cursor + 1 } else { self.cursor };
        let name_at = |at: usize| match self.rows[at % count] {
            Row::Node(id) => self.node(id).map(|node| node.name.to_lowercase()),
            _ => None,
        };
        let mut hit = (0..count)
            .map(|step| (from + step) % count)
            .find(|&at| name_at(at).is_some_and(|name| name.starts_with(&query)));
        if hit.is_none() {
            hit = (0..count)
                .map(|step| (from + step) % count)
                .find(|&at| name_at(at).is_some_and(|name| name.contains(&query)));
        }
        match hit {
            Some(at) => {
                self.cursor = at;
                if matches!(self.notice, Some(Notice::NotFound(_))) {
                    self.notice = None;
                }
            }
            None => self.notice = Some(Notice::NotFound(self.search.clone())),
        }
    }

    /// Drops the notice.
    pub fn clear_notice(&mut self) {
        self.notice = None;
    }

    /// The parent directory of the row under the cursor's node, for the
    /// guides drawn at each depth: whether `id` is the last child of its
    /// parent.
    pub fn is_last_child(&self, id: NodeId) -> bool {
        let Some(parent) = self.node(id).and_then(|node| node.parent) else {
            return true;
        };
        self.dir(parent)
            .is_some_and(|dir| dir.children.last() == Some(&id) && dir.next_cursor.is_none())
    }
}

/// The one-letter mark of a git state.
pub fn mark_letter(mark: FileMark) -> &'static str {
    match mark {
        FileMark::Modified => "M",
        FileMark::Added => "A",
        FileMark::Deleted => "D",
        FileMark::Renamed => "R",
        FileMark::Copied => "C",
        FileMark::TypeChanged => "T",
        FileMark::Untracked => "U",
        FileMark::Conflicted => "!",
        FileMark::Other => "?",
    }
}

/// A size as people read it: `512 B`, `1.5 KB`, `12 MB`.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

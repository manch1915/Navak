//! The session list of the sidebar, without any drawing.
//!
//! [`SessionList`] keeps the engine's session summaries (`docs/ipc.md`,
//! «Список сессий»), groups and orders them into a flat list of [`Row`]s for
//! a virtual list, and tells after each change which rows to splice and
//! which to repaint ([`ListDiff`]).
//!
//! While the pointer is over the sidebar or focus is in it, the list is
//! frozen: a row never slides away from under the pointer. Rows already shown
//! keep their group and place and only their data changes; new sessions join
//! the end of their group; removed ones disappear. Unfreezing puts everything
//! back into the real order.
//!
//! The list holds the archive too and shows one [`View`] of it: the active
//! sessions or the archived ones. A session archived while shown leaves the
//! view, and a selection on it moves to the row next to it rather than
//! vanishing; search sees only the view's sessions.
//!
//! A search shows its results through [`SessionList::set_filter`]: a flat
//! list without headings, in the order of the results. Clearing the filter
//! brings the groups back; the selection and the frozen order were kept.

mod diff;
mod nav;
mod order;
pub mod search;
mod store;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use navak_core::model::{ProjectId, SessionId, SessionSummary};
use navak_ipc::{Event, SummaryPage};

pub use diff::{ListDiff, Splice, diff};
pub use nav::{neighbour, next_matching, next_session, next_stop, previous_session, previous_stop};
pub use order::{
    GroupKey, Grouping, Marks, PROJECT_QUIET_ROWS, StateGroup, group_of, state_group, top_group,
    urgency,
};
pub use store::SessionKey;

use order::Group;
use store::Store;

/// Which sessions the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum View {
    /// Sessions that are not archived.
    #[default]
    Active,
    /// Archived sessions only.
    Archived,
}

impl View {
    /// Whether `summary` belongs to this view.
    pub fn includes(self, summary: &SessionSummary) -> bool {
        summary.archived == (self == Self::Archived)
    }
}

/// One row of the flat list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// A group's header.
    Header {
        /// Which group; the name comes from the strings.
        group: GroupKey,
        /// Sessions in the group, shown or not.
        count: usize,
        /// Whether the group shows only this header.
        collapsed: bool,
        /// A project's sessions that wait, failed or run (the overview's
        /// projects only).
        marks: Marks,
    },
    /// A session; its data is [`SessionList::summary`].
    Session(SessionKey),
    /// A session inside an overview's project, drawn on one line; the same
    /// session may be listed on top too.
    Member(SessionKey),
    /// An opened project's quiet sessions that are not listed yet.
    More {
        /// The project.
        project: ProjectId,
        /// How many sessions it hides.
        hidden: usize,
    },
}

/// The identity of a row across changes: what the diff matches rows by, and
/// a stable element id for the virtual list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowId {
    /// The header of a group.
    Header(GroupKey),
    /// A session row.
    Session(SessionKey),
    /// A session row inside a project.
    Member(SessionKey),
    /// The "N more" row of a project.
    More(ProjectId),
}

impl Row {
    /// The row's identity.
    pub fn id(&self) -> RowId {
        match *self {
            Self::Header { group, .. } => RowId::Header(group),
            Self::Session(key) => RowId::Session(key),
            Self::Member(key) => RowId::Member(key),
            Self::More { project, .. } => RowId::More(project),
        }
    }

    /// Whether the row is a session (not a header or a "more" row).
    pub fn is_session(&self) -> bool {
        matches!(self, Self::Session(_) | Self::Member(_))
    }

    /// The session of a session row.
    pub fn session(&self) -> Option<SessionKey> {
        match *self {
            Self::Session(key) | Self::Member(key) => Some(key),
            _ => None,
        }
    }

    /// Whether the keyboard cursor stops on the row: sessions, the
    /// headers of the overview's projects (to fold and open them) and the
    /// "more" rows.
    pub fn is_stop(&self) -> bool {
        match self {
            Self::Session(_) | Self::Member(_) | Self::More { .. } => true,
            Self::Header { group, .. } => {
                matches!(group, GroupKey::Project(_) | GroupKey::Hidden)
            }
        }
    }
}

/// What applying an event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventOutcome {
    /// The list changed (or took a harmless repeat); call
    /// [`SessionList::update`].
    Applied,
    /// The event is already part of the pages read, or is not about the list.
    Ignored,
    /// Pages are being read; the event waits for the last one.
    Deferred,
    /// The list has to be read again: start at the first page of
    /// `sessions.summaries`.
    ReloadNeeded,
}

/// Where the list is in following the engine.
enum Sync {
    /// Reading pages. `base` is the revision of the first page; `seen`
    /// (indexed by key) marks rows the pages brought, so rows of an old list
    /// that the new one lacks can go when the last page arrives.
    Loading {
        base: Option<u64>,
        seen: Vec<bool>,
        pending: Vec<Event>,
    },
    /// Following events. `base` is the first page's revision; `revision` the
    /// newest one applied.
    Following { base: u64, revision: u64 },
}

/// The session list model: summaries, grouping, order, freezing, selection.
pub struct SessionList {
    store: Store,
    sync: Sync,
    grouping: Grouping,
    collapsed: HashSet<GroupKey>,
    frozen: bool,
    /// Groups with all members as last built, and the grouping they follow.
    layout: Vec<Group>,
    layout_grouping: Grouping,
    layout_view: View,
    view: View,
    /// Sessions in the current view and in the archive, as of the last update.
    shown_count: usize,
    archived_count: usize,
    rows: Vec<Row>,
    /// Indexed by key: the row of a session in `rows`, or `u32::MAX`.
    row_of: Vec<u32>,
    /// Indexed by key: the row of a session inside its project (the
    /// overview), or `u32::MAX`.
    member_row_of: Vec<u32>,
    /// The overview's projects that are opened; the rest are folded.
    expanded: HashSet<ProjectId>,
    /// The overview's projects folded in the archive. The archive is
    /// opened by default: it is a short list kept to be found again, and a
    /// folded project there would leave no session row to land on.
    archive_folded: HashSet<ProjectId>,
    /// The overview's projects that list every quiet session.
    show_all: HashSet<ProjectId>,
    /// The selection stands on the session's row inside its project rather
    /// than on top.
    selected_member: bool,
    selected: Option<SessionId>,
    /// The selected session's key: still known after the session itself
    /// was removed, so the next update can find the row it stood on.
    selected_key: Option<SessionKey>,
    /// Search results to show instead of the groups, in this order.
    filter: Option<Vec<SessionKey>>,
    /// Projects the engine marked as noise.
    hidden: HashSet<ProjectId>,
    /// The hidden projects are listed, in one group at the bottom.
    show_hidden: bool,
    /// That group is opened.
    hidden_open: bool,
    /// The hidden projects or their switch changed since the layout was
    /// built: the next update builds the real order.
    scope_changed: bool,
}

impl Default for SessionList {
    fn default() -> Self {
        Self::new(Grouping::default())
    }
}

impl SessionList {
    /// An empty list waiting for its first page.
    pub fn new(grouping: Grouping) -> Self {
        Self {
            store: Store::default(),
            sync: Sync::Loading {
                base: None,
                seen: Vec::new(),
                pending: Vec::new(),
            },
            grouping,
            collapsed: HashSet::new(),
            frozen: false,
            layout: Vec::new(),
            layout_grouping: grouping,
            layout_view: View::Active,
            view: View::Active,
            shown_count: 0,
            archived_count: 0,
            rows: Vec::new(),
            row_of: Vec::new(),
            member_row_of: Vec::new(),
            expanded: HashSet::new(),
            archive_folded: HashSet::new(),
            show_all: HashSet::new(),
            selected_member: false,
            selected: None,
            selected_key: None,
            filter: None,
            hidden: HashSet::new(),
            show_hidden: false,
            hidden_open: false,
            scope_changed: false,
        }
    }

    /// Starts reading the list again (after `summary.reset`, or a reconnect
    /// that found another revision). Rows stay shown until the last page.
    pub fn begin_reload(&mut self) {
        self.sync = Sync::Loading {
            base: None,
            seen: Vec::new(),
            pending: Vec::new(),
        };
    }

    /// Whether pages are being read.
    pub fn is_loading(&self) -> bool {
        matches!(self.sync, Sync::Loading { .. })
    }

    /// The newest revision the list reflects; `None` before the first page.
    pub fn revision(&self) -> Option<u64> {
        match self.sync {
            Sync::Loading { base, .. } => base,
            Sync::Following { revision, .. } => Some(revision),
        }
    }

    /// Applies one page of `sessions.summaries`. A page outside a reload
    /// starts one. Returns `true` on the last page, when the events that
    /// came meanwhile have been applied too.
    pub fn apply_page(&mut self, page: SummaryPage) -> bool {
        if !self.is_loading() {
            self.begin_reload();
        }
        let mut arrived = Vec::with_capacity(page.summaries.len());
        for summary in page.summaries {
            arrived.push(self.put(summary));
        }
        let capacity = self.store.capacity();
        if let Sync::Loading { base, seen, .. } = &mut self.sync {
            base.get_or_insert(page.revision);
            seen.resize(capacity, false);
            for key in arrived {
                seen[key.index()] = true;
            }
        }
        if page.next_cursor.is_some() {
            return false;
        }
        self.finish_loading();
        true
    }

    /// Applies a `summary.*` event; other events are ignored.
    pub fn apply_event(&mut self, event: Event) -> EventOutcome {
        if !event.is_summary() {
            return EventOutcome::Ignored;
        }
        match &mut self.sync {
            Sync::Loading { base, pending, .. } => {
                if let Event::SummaryReset { revision } = event {
                    if base.is_some_and(|base| revision <= base) {
                        return EventOutcome::Ignored;
                    }
                    self.begin_reload();
                    return EventOutcome::ReloadNeeded;
                }
                pending.push(event);
                EventOutcome::Deferred
            }
            Sync::Following { base, revision } => {
                let (base, newest) = (*base, *revision);
                if let Event::SummaryReset { revision } = event {
                    if revision <= newest {
                        return EventOutcome::Ignored;
                    }
                    self.begin_reload();
                    return EventOutcome::ReloadNeeded;
                }
                self.apply_change(base, event)
            }
        }
    }

    /// Changes the grouping. The frozen order belongs to the old grouping,
    /// so the next update builds the real order of the new one.
    pub fn set_grouping(&mut self, grouping: Grouping) {
        self.grouping = grouping;
    }

    /// The current grouping.
    pub fn grouping(&self) -> Grouping {
        self.grouping
    }

    /// Shows the active sessions or the archive. Like a new grouping, the
    /// next update builds the real order of the new view. Takes effect at
    /// the next update.
    pub fn set_view(&mut self, view: View) {
        self.view = view;
    }

    /// The view shown.
    pub fn view(&self) -> View {
        self.view
    }

    /// Whether `id` is a session of the current view.
    pub fn is_shown(&self, id: &SessionId) -> bool {
        self.summary_by_id(id)
            .is_some_and(|summary| self.scope().includes(summary))
    }

    fn scope(&self) -> order::Scope<'_> {
        order::Scope {
            view: self.view,
            hidden: &self.hidden,
            show_hidden: self.show_hidden,
        }
    }

    /// The group containing a session, including the hidden folders group.
    pub fn session_group(&self, summary: &SessionSummary) -> GroupKey {
        self.scope().group_of(self.grouping, summary)
    }

    /// How many sessions are archived, as of the last update.
    pub fn archived_count(&self) -> usize {
        self.archived_count
    }

    /// Freezes or unfreezes the order; set while the pointer is over the
    /// sidebar or focus is in it. Takes effect at the next update.
    pub fn set_frozen(&mut self, frozen: bool) {
        self.frozen = frozen;
    }

    /// Whether the order is frozen.
    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// Collapses or expands a group. Takes effect at the next update.
    ///
    /// The overview's projects are folded until opened; opening one is
    /// kept apart from the other groupings' folds. In the archive they are
    /// opened until folded, apart from the active view's.
    pub fn set_collapsed(&mut self, group: GroupKey, collapsed: bool) {
        if group == GroupKey::Hidden {
            self.hidden_open = !collapsed;
            return;
        }
        if let (Grouping::Overview, GroupKey::Project(project)) = (self.grouping, group) {
            if self.view == View::Archived {
                if collapsed {
                    self.archive_folded.insert(project);
                } else {
                    self.archive_folded.remove(&project);
                }
            } else if collapsed {
                self.expanded.remove(&project);
            } else {
                self.expanded.insert(project);
            }
            return;
        }
        if collapsed {
            self.collapsed.insert(group);
        } else {
            self.collapsed.remove(&group);
        }
    }

    /// Whether a group shows only its header.
    pub fn is_collapsed(&self, group: GroupKey) -> bool {
        match (self.grouping, group) {
            (_, GroupKey::Hidden) => !self.hidden_open,
            (Grouping::Overview, GroupKey::Project(project)) => match self.view {
                View::Archived => self.archive_folded.contains(&project),
                View::Active => !self.expanded.contains(&project),
            },
            _ => self.collapsed.contains(&group),
        }
    }

    /// The projects the engine marked as noise. Takes effect at the next
    /// update.
    pub fn set_hidden_projects(&mut self, hidden: HashSet<ProjectId>) {
        if self.hidden != hidden {
            self.hidden = hidden;
            self.scope_changed = true;
        }
    }

    /// Lists the hidden projects (in one folded group at the bottom) or
    /// leaves them out. Takes effect at the next update.
    pub fn set_show_hidden(&mut self, show: bool) {
        if self.show_hidden != show {
            self.show_hidden = show;
            self.scope_changed = true;
        }
    }

    /// Whether the hidden projects are listed.
    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    /// Folders for project pickers. The engine's order covers the initial
    /// load. Afterwards the latest active or archived session determines
    /// freshness, independently of the sidebar's search or grouping.
    pub fn picker_projects(&self, engine_order: &[ProjectId]) -> Vec<ProjectId> {
        let mut activity = HashMap::new();
        for (_, session) in self.store.iter() {
            let at = activity
                .entry(session.project_id)
                .or_insert(session.last_activity_at);
            *at = (*at).max(session.last_activity_at);
        }
        let mut projects: Vec<_> = engine_order
            .iter()
            .copied()
            .filter(|id| self.show_hidden || !self.hidden.contains(id))
            .collect();
        projects.sort_by_key(|id| {
            (
                self.hidden.contains(id),
                std::cmp::Reverse(activity.get(id).copied()),
            )
        });
        projects
    }

    /// The overview's opened projects.
    pub fn expanded_projects(&self) -> &HashSet<ProjectId> {
        &self.expanded
    }

    /// Opens the overview's projects `projects` and folds the rest, as kept
    /// from the last run. Takes effect at the next update.
    pub fn set_expanded_projects(&mut self, projects: impl IntoIterator<Item = ProjectId>) {
        self.expanded = projects.into_iter().collect();
    }

    /// Lists every quiet session of an opened project ("N more"), or only
    /// the first ones again. Takes effect at the next update.
    pub fn set_show_all(&mut self, project: ProjectId, all: bool) {
        if all {
            self.show_all.insert(project);
        } else {
            self.show_all.remove(&project);
        }
    }

    /// Shows `keys` (search results, best first) as a flat list instead of
    /// the groups, or the groups again with `None`. Sessions that leave the
    /// list drop out of the results. Takes effect at the next update.
    pub fn set_filter(&mut self, keys: Option<Vec<SessionKey>>) {
        self.filter = keys;
    }

    /// Whether search results are shown instead of the groups.
    pub fn is_filtered(&self) -> bool {
        self.filter.is_some()
    }

    /// Every session of the current view, in key order.
    pub fn summaries(&self) -> impl Iterator<Item = (SessionKey, &SessionSummary)> {
        let scope = self.scope();
        self.store
            .iter()
            .filter(move |(_, summary)| scope.includes(summary))
    }

    /// Rebuilds the rows after any change and says how they changed.
    pub fn update(&mut self) -> ListDiff {
        let view = self.view;
        let scope = order::Scope {
            view,
            hidden: &self.hidden,
            show_hidden: self.show_hidden,
        };
        let selected_row = self.selected_index();
        let rows = match &self.filter {
            // The layout stays as it was, so the groups come back in the
            // order they were left in (frozen or not).
            Some(keys) => keys
                .iter()
                .filter(|key| self.store.get(**key).is_some_and(|s| scope.includes(s)))
                .map(|key| Row::Session(*key))
                .collect(),
            None => {
                let same = self.layout_grouping == self.grouping
                    && self.layout_view == view
                    && !self.scope_changed;
                self.layout = if self.frozen && same {
                    order::frozen(&self.store, self.grouping, scope, &self.layout)
                } else {
                    order::canonical(&self.store, self.grouping, scope)
                };
                self.scope_changed = false;
                self.layout_grouping = self.grouping;
                self.layout_view = view;
                match self.grouping {
                    Grouping::Overview => order::flatten_overview(
                        &self.layout,
                        &order::OverviewFolds {
                            collapsed: &self.collapsed,
                            projects: match view {
                                View::Archived => {
                                    order::ProjectFolds::FoldedOnly(&self.archive_folded)
                                }
                                View::Active => order::ProjectFolds::OpenedOnly(&self.expanded),
                            },
                            show_all: &self.show_all,
                            hidden_open: self.hidden_open,
                        },
                        &self.store,
                    ),
                    _ => order::flatten(&self.layout, &self.collapsed, self.hidden_open),
                }
            }
        };
        let store = &self.store;
        // Sessions are numbered by their keys, a project's rows after them,
        // headers and "more" rows after both.
        let capacity = store.capacity();
        let mut others: HashMap<RowId, usize> = HashMap::new();
        for row in self.rows.iter().chain(&rows) {
            if matches!(row, Row::Header { .. } | Row::More { .. }) {
                let next = 2 * capacity + others.len();
                others.entry(row.id()).or_insert(next);
            }
        }
        let ids = 2 * capacity + others.len();
        let id = |row: &Row| match row {
            Row::Session(key) => key.index(),
            Row::Member(key) => capacity + key.index(),
            _ => others.get(&row.id()).copied().unwrap_or(usize::MAX),
        };
        let changes = diff::diff(&self.rows, &rows, ids, id, |old, new| match (old, new) {
            (Row::Session(key), Row::Session(_)) | (Row::Member(key), Row::Member(_)) => {
                store.is_dirty(*key)
            }
            _ => old != new,
        });
        let old_rows = std::mem::replace(&mut self.rows, rows);
        self.store.clear_dirty();
        self.row_of.clear();
        self.row_of.resize(self.store.capacity(), u32::MAX);
        self.member_row_of.clear();
        self.member_row_of.resize(self.store.capacity(), u32::MAX);
        for (index, row) in self.rows.iter().enumerate() {
            match row {
                Row::Session(key) => self.row_of[key.index()] = index as u32,
                Row::Member(key) => self.member_row_of[key.index()] = index as u32,
                _ => {}
            }
        }
        let (mut hidden, mut archived) = (0, 0);
        for (_, session) in self.store.iter() {
            if !self.show_hidden && scope.is_hidden(session) {
                hidden += 1;
            } else if session.archived {
                archived += 1;
            }
        }
        self.archived_count = archived;
        self.shown_count = match view {
            View::Active => self.store.len() - archived - hidden,
            View::Archived => archived,
        };
        self.follow_departed_selection(&old_rows, selected_row);
        changes
    }

    /// The selected session left the view (archived, removed): the
    /// selection moves to the row that was next to it, the one below or
    /// else the one above, as in a mail client after "archive". A
    /// selection that was not on screen (a folded group) is dropped.
    fn follow_departed_selection(&mut self, old_rows: &[Row], old_row: Option<usize>) {
        let Some(id) = &self.selected else {
            return;
        };
        if self.is_shown(id) {
            return;
        }
        let (row_of, member_row_of) = (&self.row_of, &self.member_row_of);
        let next = old_row.and_then(|row| {
            neighbour(old_rows, row, |key| {
                row_of.get(key.index()).is_some_and(|&at| at != u32::MAX)
                    || member_row_of
                        .get(key.index())
                        .is_some_and(|&at| at != u32::MAX)
            })
        });
        self.set_selected(
            next.and_then(|key| self.store.get(key))
                .map(|summary| summary.id.clone()),
        );
    }

    /// The rows as of the last update.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The data of a session row.
    pub fn summary(&self, key: SessionKey) -> Option<&SessionSummary> {
        self.store.get(key)
    }

    /// The key of a session, archived or not.
    pub fn key_of(&self, id: &SessionId) -> Option<SessionKey> {
        self.store.key_of(id)
    }

    /// The data of a session by its identifier.
    pub fn summary_by_id(&self, id: &SessionId) -> Option<&SessionSummary> {
        self.store.key_of(id).and_then(|key| self.store.get(key))
    }

    /// How many sessions the current view holds, shown or collapsed, as of
    /// the last update.
    pub fn len(&self) -> usize {
        self.shown_count
    }

    /// Whether the current view holds no sessions, as of the last update.
    pub fn is_empty(&self) -> bool {
        self.shown_count == 0
    }

    /// The row of a session as of the last update; `None` when the session is
    /// unknown or its group is collapsed.
    ///
    /// A session listed twice (on top and inside its project) gives its row
    /// on top.
    pub fn index_of(&self, id: &SessionId) -> Option<usize> {
        let key = self.store.key_of(id)?;
        self.top_row(key).or_else(|| self.member_row(key))
    }

    fn top_row(&self, key: SessionKey) -> Option<usize> {
        let index = *self.row_of.get(key.index())?;
        (index != u32::MAX).then_some(index as usize)
    }

    fn member_row(&self, key: SessionKey) -> Option<usize> {
        let index = *self.member_row_of.get(key.index())?;
        (index != u32::MAX).then_some(index as usize)
    }

    /// Selects a session's row inside its project (the overview), or its
    /// row on top: of a session listed twice, the one the user picked.
    pub fn select_in_project(&mut self, id: Option<SessionId>, in_project: bool) {
        self.select(id);
        self.selected_member = in_project && self.selected.is_some();
    }

    /// Whether the selection stands on a row inside a project.
    pub fn is_selected_in_project(&self) -> bool {
        self.selected_member
            && self
                .selected_key
                .is_some_and(|key| self.member_row(key).is_some())
    }

    /// Selects a session of the current view (or nothing). The selection
    /// follows the session, not a row index; when the session leaves the
    /// view it moves to a neighbour (see [`SessionList::update`]).
    pub fn select(&mut self, id: Option<SessionId>) {
        let id = id.filter(|id| self.is_shown(id));
        self.set_selected(id);
    }

    /// The selected session.
    pub fn selected(&self) -> Option<&SessionId> {
        self.selected.as_ref()
    }

    /// The row of the selected session, if it is shown.
    pub fn selected_index(&self) -> Option<usize> {
        self.selected.as_ref()?;
        let key = self.selected_key?;
        if self.selected_member {
            self.member_row(key).or_else(|| self.top_row(key))
        } else {
            self.top_row(key).or_else(|| self.member_row(key))
        }
    }

    /// Selects the next shown session; stays put at the end. Returns the new
    /// selection's row.
    pub fn select_next(&mut self) -> Option<usize> {
        let index = next_session(&self.rows, self.selected_index())?;
        self.select_row(index)
    }

    /// Selects the previous shown session; stays put at the start.
    pub fn select_previous(&mut self) -> Option<usize> {
        let index = previous_session(&self.rows, self.selected_index())?;
        self.select_row(index)
    }

    /// Selects the next session that waits for the user, the one waiting
    /// longest first and round the end, whatever the grouping; collapsed
    /// groups included, and such a group is expanded, which shows at the
    /// next update. Returns the chosen session.
    pub fn select_next_waiting(&mut self) -> Option<SessionId> {
        let store = &self.store;
        let mut order: Vec<(GroupKey, SessionKey, i64)> = self
            .layout
            .iter()
            .flat_map(|group| group.members.iter().map(move |key| (group.key, *key)))
            .filter_map(|(group, key)| {
                let since = store.get(key)?.attention.as_ref()?.since;
                Some((group, key, since))
            })
            .collect();
        // A session listed twice counts once, in the first group it is in
        // (the overview's groups on top come first).
        let mut seen = HashSet::new();
        order.retain(|(_, key, _)| seen.insert(*key));
        order.sort_by(|a, b| {
            let id = |key: SessionKey| store.get(key).map(|summary| &summary.id);
            a.2.cmp(&b.2).then_with(|| id(a.1).cmp(&id(b.1)))
        });
        let from = self.selected.as_ref().and_then(|id| {
            let key = self.store.key_of(id)?;
            order.iter().position(|(_, member, _)| *member == key)
        });
        let found = next_matching(&order, from, |_| true)?;
        let (group, key, _) = order[found];
        let id = self.store.get(key)?.id.clone();
        self.set_collapsed(group, false);
        self.set_selected(Some(id.clone()));
        Some(id)
    }

    /// Selects the session of the session row `index`, on that very row.
    pub fn select_row(&mut self, index: usize) -> Option<usize> {
        let row = *self.rows.get(index)?;
        let key = row.session()?;
        let id = self.store.get(key)?.id.clone();
        self.set_selected(Some(id));
        self.selected_member = matches!(row, Row::Member(_));
        Some(index)
    }

    fn set_selected(&mut self, id: Option<SessionId>) {
        let key = id.as_ref().and_then(|id| self.store.key_of(id));
        if key != self.selected_key {
            self.selected_member = false;
        }
        self.selected_key = key;
        self.selected = id;
    }

    /// Stores a summary, archived or not, and returns its key.
    fn put(&mut self, summary: SessionSummary) -> SessionKey {
        self.store.upsert(summary).key()
    }

    /// Forgets a session. A selection on it is resolved by the next update.
    fn remove(&mut self, id: &SessionId) {
        self.store.remove(id);
    }

    /// A change event while following; `base` is the first page's revision.
    fn apply_change(&mut self, base: u64, event: Event) -> EventOutcome {
        let revision = match event {
            Event::SummaryChanged { revision, summary } if revision > base => {
                self.put(*summary);
                revision
            }
            Event::SummaryRemoved {
                revision,
                session_id,
            } if revision > base => {
                self.remove(&session_id);
                revision
            }
            _ => return EventOutcome::Ignored,
        };
        if let Sync::Following {
            revision: newest, ..
        } = &mut self.sync
        {
            *newest = (*newest).max(revision);
        }
        EventOutcome::Applied
    }

    /// After the last page: drop rows the pages did not bring, then apply
    /// the events that waited.
    fn finish_loading(&mut self) {
        let Sync::Loading {
            base,
            seen,
            pending,
        } = std::mem::replace(
            &mut self.sync,
            Sync::Following {
                base: 0,
                revision: 0,
            },
        )
        else {
            return;
        };
        let base = base.unwrap_or(0);
        let stale: Vec<SessionId> = self
            .store
            .iter()
            .filter(|(key, _)| !seen.get(key.index()).copied().unwrap_or(false))
            .map(|(_, summary)| summary.id.clone())
            .collect();
        for id in stale {
            self.remove(&id);
        }
        self.sync = Sync::Following {
            base,
            revision: base,
        };
        for event in pending {
            self.apply_change(base, event);
        }
    }
}

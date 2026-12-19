//! Which group a session belongs to, and the order of groups and rows.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use navak_core::model::{ProjectId, SessionState, SessionSummary};

use super::store::{SessionKey, Store};
use super::{Row, View};

/// Which sessions the groups are built from: the view, and the projects
/// the engine marked as noise (hidden unless the user asked to see them, and
/// then gathered in one group at the bottom).
#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    pub(crate) view: View,
    pub(crate) hidden: &'a HashSet<ProjectId>,
    pub(crate) show_hidden: bool,
}

impl Scope<'_> {
    /// Whether `summary` is listed at all.
    pub(crate) fn includes(&self, summary: &SessionSummary) -> bool {
        self.view.includes(summary) && (self.show_hidden || !self.is_hidden(summary))
    }

    /// Whether `summary` belongs to a hidden project.
    pub(super) fn is_hidden(&self, summary: &SessionSummary) -> bool {
        self.hidden.contains(&summary.project_id)
    }

    /// The group containing this session, including hidden folders in any view.
    pub(super) fn group_of(&self, grouping: Grouping, summary: &SessionSummary) -> GroupKey {
        if self.is_hidden(summary) {
            GroupKey::Hidden
        } else {
            group_of(grouping, summary)
        }
    }
}

/// How the list is split into groups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Grouping {
    /// What needs the user and what runs on top, then every project with
    /// all its sessions: a session of the top groups is listed twice.
    #[default]
    Overview,
    /// By what the session needs: waiting, working, failed, resting.
    State,
    /// One group per project.
    Project,
}

/// A group of the state grouping, in the order the list shows them.
///
/// The text of each name lives in the strings, not here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StateGroup {
    /// A turn finished (or something else) and the user has not looked yet.
    Waiting,
    /// A process is starting or a turn is running.
    Working,
    /// The last start or turn failed.
    Failed,
    /// Asleep or idle: nothing to do.
    Resting,
}

/// Which group a header heads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GroupKey {
    /// A group of the state grouping.
    State(StateGroup),
    /// A project's group.
    Project(ProjectId),
    /// The heading over every project of the overview.
    Projects,
    /// The projects the engine marked as noise (temporary, deleted or
    /// scratch folders), in one group at the bottom; listed only when the
    /// user asked to see hidden folders, folded until opened.
    Hidden,
}

/// Sessions of a project that need the user or run, for the sign of a
/// folded project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Marks {
    /// Sessions waiting for the user.
    pub waiting: u32,
    /// Sessions whose last start or turn failed.
    pub failed: u32,
    /// Sessions starting or running a turn.
    pub working: u32,
}

/// Quiet sessions an opened project lists before an "N more" row.
pub const PROJECT_QUIET_ROWS: usize = 5;

/// The state group a session belongs to right now.
///
/// Attention wins over every state: a failed turn the user has not seen is
/// first of all something waiting for them.
pub fn state_group(summary: &SessionSummary) -> StateGroup {
    if summary.attention.is_some() {
        return StateGroup::Waiting;
    }
    match summary.state {
        SessionState::Waking | SessionState::Active => StateGroup::Working,
        SessionState::Failed => StateGroup::Failed,
        SessionState::Asleep | SessionState::Idle => StateGroup::Resting,
    }
}

/// The group a session belongs to under `grouping`; in the overview, its
/// project (it may be listed on top as well, see [`top_group`]).
pub fn group_of(grouping: Grouping, summary: &SessionSummary) -> GroupKey {
    match grouping {
        Grouping::State => GroupKey::State(state_group(summary)),
        Grouping::Project | Grouping::Overview => GroupKey::Project(summary.project_id),
    }
}

/// The overview's group on top a session is listed in as well: "needs
/// attention" (waiting or failed, under the waiting key) or "working".
/// Quiet sessions are listed in their project only.
pub fn top_group(summary: &SessionSummary) -> Option<GroupKey> {
    match state_group(summary) {
        StateGroup::Waiting | StateGroup::Failed => Some(GroupKey::State(StateGroup::Waiting)),
        StateGroup::Working => Some(GroupKey::State(StateGroup::Working)),
        StateGroup::Resting => None,
    }
}

/// How soon a session wants a look: 0 needs the user, 1 runs, 2 is quiet.
pub fn urgency(summary: &SessionSummary) -> u8 {
    match state_group(summary) {
        StateGroup::Waiting | StateGroup::Failed => 0,
        StateGroup::Working => 1,
        StateGroup::Resting => 2,
    }
}

/// The order of two sessions inside an overview's project: those that need
/// the user, then the running ones, then the quiet ones; pinned first in
/// each, then the most recent activity, then the identifier.
pub(crate) fn compare_in_project(
    _group: GroupKey,
    a: &SessionSummary,
    b: &SessionSummary,
) -> Ordering {
    urgency(a)
        .cmp(&urgency(b))
        .then(b.pinned.cmp(&a.pinned))
        .then(b.last_activity_at.cmp(&a.last_activity_at))
        .then_with(|| a.id.cmp(&b.id))
}

/// How the groups of one tier are ordered.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GroupOrder {
    /// By the key: the fixed order of the state groups.
    ByKey,
    /// By the freshest activity of the members: projects.
    ByFreshest,
}

type Compare = fn(GroupKey, &SessionSummary, &SessionSummary) -> Ordering;
type KeyOf = fn(&SessionSummary, &Scope<'_>) -> Option<GroupKey>;

/// One tier of groups: which group a session is in (if any), how members
/// and groups are ordered.
struct Tier {
    key_of: KeyOf,
    compare: Compare,
    order: GroupOrder,
}

const STATE_TIER: Tier = Tier {
    key_of: |s, scope| Some(scope.group_of(Grouping::State, s)),
    compare: compare_in_group,
    order: GroupOrder::ByKey,
};

const PROJECT_TIER: Tier = Tier {
    key_of: |s, scope| Some(scope.group_of(Grouping::Project, s)),
    compare: compare_in_group,
    order: GroupOrder::ByFreshest,
};

const TOP_TIER: Tier = Tier {
    key_of: |s, scope| {
        if scope.is_hidden(s) {
            None
        } else {
            top_group(s)
        }
    },
    compare: compare_on_top,
    order: GroupOrder::ByKey,
};

/// The order on top of the overview: in "needs attention", the sessions
/// that wait for an answer come before the failed ones, so the question
/// the user can settle in a second is first; otherwise as in any group.
fn compare_on_top(group: GroupKey, a: &SessionSummary, b: &SessionSummary) -> Ordering {
    let failed = |s: &SessionSummary| {
        s.state == SessionState::Failed
            || s.attention
                .as_ref()
                .is_some_and(|a| matches!(a.reason, navak_core::model::AttentionReason::Failed))
    };
    let by_kind = if group == GroupKey::State(StateGroup::Waiting) {
        failed(a).cmp(&failed(b))
    } else {
        Ordering::Equal
    };
    by_kind.then_with(|| compare_in_group(group, a, b))
}

const OVERVIEW_PROJECT_TIER: Tier = Tier {
    key_of: |s, scope| Some(scope.group_of(Grouping::Overview, s)),
    compare: compare_in_project,
    order: GroupOrder::ByFreshest,
};

/// The order of two sessions of the same group.
///
/// Pinned first. Waiting: the one waiting longest first, because it has been
/// idle longest and the user sees the oldest debt at the top. Everything
/// else: the most recent activity first. Ties go to the identifier, so the
/// order never depends on the order of arrival.
pub(crate) fn compare_in_group(
    group: GroupKey,
    a: &SessionSummary,
    b: &SessionSummary,
) -> Ordering {
    let pinned = b.pinned.cmp(&a.pinned);
    let by_time = if group == GroupKey::State(StateGroup::Waiting) {
        let since = |s: &SessionSummary| s.attention.as_ref().map_or(i64::MAX, |a| a.since);
        since(a).cmp(&since(b))
    } else {
        b.last_activity_at.cmp(&a.last_activity_at)
    };
    pinned.then(by_time).then_with(|| a.id.cmp(&b.id))
}

/// One group with every member, collapsed or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Group {
    pub(crate) key: GroupKey,
    pub(crate) members: Vec<SessionKey>,
}

/// Groups and members of `view` as they would be with nothing frozen.
pub(crate) fn canonical(store: &Store, grouping: Grouping, scope: Scope<'_>) -> Vec<Group> {
    match grouping {
        Grouping::State => canonical_tier(store, scope, &STATE_TIER),
        Grouping::Project => canonical_tier(store, scope, &PROJECT_TIER),
        Grouping::Overview => {
            let mut groups = canonical_tier(store, scope, &TOP_TIER);
            groups.extend(canonical_tier(store, scope, &OVERVIEW_PROJECT_TIER));
            groups
        }
    }
}

fn canonical_tier(store: &Store, scope: Scope<'_>, tier: &Tier) -> Vec<Group> {
    let mut buckets: HashMap<GroupKey, Vec<(SessionKey, &SessionSummary)>> = HashMap::new();
    for (key, summary) in store.iter().filter(|(_, s)| scope.includes(s)) {
        if let Some(group) = (tier.key_of)(summary, &scope) {
            buckets.entry(group).or_default().push((key, summary));
        }
    }
    let mut groups: Vec<(GroupKey, Vec<(SessionKey, &SessionSummary)>)> =
        buckets.into_iter().collect();
    for (group, members) in &mut groups {
        let group = *group;
        members.sort_unstable_by(|a, b| (tier.compare)(group, a.1, b.1));
    }
    sort_groups(tier.order, &mut groups);
    groups
        .into_iter()
        .map(|(key, members)| Group {
            key,
            members: members.into_iter().map(|(key, _)| key).collect(),
        })
        .collect()
}

/// Groups and members with the previous layout held in place.
///
/// Rows already shown keep their group and their order; their data may have
/// changed. Rows that are gone are dropped. Rows that are new go to the end
/// of the group they belong to now; a group that is new goes to its own place
/// in the state grouping (its order is fixed, and "waiting" must stay on top)
/// and to the end in the project grouping.
pub(crate) fn frozen(
    store: &Store,
    grouping: Grouping,
    scope: Scope<'_>,
    previous: &[Group],
) -> Vec<Group> {
    match grouping {
        Grouping::State => frozen_tier(store, scope, previous, &STATE_TIER),
        Grouping::Project => frozen_tier(store, scope, previous, &PROJECT_TIER),
        Grouping::Overview => {
            // The two tiers are held apart: a session may be in both.
            let (top, projects): (Vec<Group>, Vec<Group>) = previous
                .iter()
                .cloned()
                .partition(|group| matches!(group.key, GroupKey::State(_)));
            let mut layout = frozen_tier(store, scope, &top, &TOP_TIER);
            layout.extend(frozen_tier(store, scope, &projects, &OVERVIEW_PROJECT_TIER));
            layout
        }
    }
}

fn frozen_tier(store: &Store, scope: Scope<'_>, previous: &[Group], tier: &Tier) -> Vec<Group> {
    let shown = |key: SessionKey| store.get(key).is_some_and(|s| scope.includes(s));
    let mut known = vec![false; store.capacity()];
    let mut layout: Vec<Group> = previous
        .iter()
        .map(|group| {
            let members: Vec<SessionKey> = group
                .members
                .iter()
                .copied()
                .filter(|key| shown(*key))
                .collect();
            for key in &members {
                known[key.index()] = true;
            }
            Group {
                key: group.key,
                members,
            }
        })
        .collect();

    let mut arrivals: HashMap<GroupKey, Vec<(SessionKey, &SessionSummary)>> = HashMap::new();
    for (key, summary) in store.iter().filter(|(_, s)| scope.includes(s)) {
        if !known[key.index()]
            && let Some(group) = (tier.key_of)(summary, &scope)
        {
            arrivals.entry(group).or_default().push((key, summary));
        }
    }
    let mut new_groups = Vec::new();
    for (group_key, mut members) in arrivals {
        members.sort_unstable_by(|a, b| (tier.compare)(group_key, a.1, b.1));
        match layout.iter_mut().find(|group| group.key == group_key) {
            Some(group) => group
                .members
                .extend(members.into_iter().map(|(key, _)| key)),
            None => new_groups.push((group_key, members)),
        }
    }
    sort_groups(tier.order, &mut new_groups);
    for (key, members) in new_groups {
        let group = Group {
            key,
            members: members.into_iter().map(|(key, _)| key).collect(),
        };
        let at = match tier.order {
            GroupOrder::ByKey => layout.partition_point(|existing| existing.key < key),
            GroupOrder::ByFreshest => layout.len(),
        };
        layout.insert(at, group);
    }
    layout.retain(|group| !group.members.is_empty());
    // The hidden folders stay at the bottom, whatever arrived after them.
    if let Some(at) = layout.iter().position(|g| g.key == GroupKey::Hidden) {
        let hidden = layout.remove(at);
        layout.push(hidden);
    }
    layout
}

/// State groups in their fixed order; projects by their freshest activity,
/// then by identifier.
fn sort_groups<T>(order: GroupOrder, groups: &mut [(GroupKey, Vec<(T, &SessionSummary)>)]) {
    match order {
        GroupOrder::ByKey => groups.sort_unstable_by_key(|(key, _)| *key),
        GroupOrder::ByFreshest => {
            let freshest = |members: &[(T, &SessionSummary)]| {
                members
                    .iter()
                    .map(|(_, s)| s.last_activity_at)
                    .max()
                    .unwrap_or(i64::MIN)
            };
            // The hidden folders go last whatever their activity.
            let last = |key: &GroupKey| *key == GroupKey::Hidden;
            groups.sort_by(|(ka, a), (kb, b)| {
                last(ka)
                    .cmp(&last(kb))
                    .then(freshest(b).cmp(&freshest(a)))
                    .then(ka.cmp(kb))
            });
        }
    }
}

/// The rows to paint: each group's header and, unless collapsed, its
/// members. The hidden folders are folded unless `hidden_open`.
pub(crate) fn flatten(
    layout: &[Group],
    collapsed: &HashSet<GroupKey>,
    hidden_open: bool,
) -> Vec<super::Row> {
    let total = layout.iter().map(|group| group.members.len() + 1).sum();
    let mut rows = Vec::with_capacity(total);
    for group in layout {
        let is_collapsed = if group.key == GroupKey::Hidden {
            !hidden_open
        } else {
            collapsed.contains(&group.key)
        };
        rows.push(Row::Header {
            group: group.key,
            count: group.members.len(),
            collapsed: is_collapsed,
            marks: Marks::default(),
        });
        if !is_collapsed {
            rows.extend(group.members.iter().copied().map(Row::Session));
        }
    }
    rows
}

/// Which of the overview's projects are folded.
pub(crate) enum ProjectFolds<'a> {
    /// Folded by default; these are opened (the active view).
    OpenedOnly(&'a HashSet<ProjectId>),
    /// Opened by default; these are folded (the archive).
    FoldedOnly(&'a HashSet<ProjectId>),
}

impl ProjectFolds<'_> {
    fn is_folded(&self, project: ProjectId) -> bool {
        match self {
            Self::OpenedOnly(opened) => !opened.contains(&project),
            Self::FoldedOnly(folded) => folded.contains(&project),
        }
    }
}

/// What the overview folds and opens: sections folded on top, projects
/// folded or opened, projects that list every quiet session.
pub(crate) struct OverviewFolds<'a> {
    pub(crate) collapsed: &'a HashSet<GroupKey>,
    pub(crate) projects: ProjectFolds<'a>,
    pub(crate) show_all: &'a HashSet<ProjectId>,
    /// The hidden folders' group is opened.
    pub(crate) hidden_open: bool,
}

/// The overview's rows: the groups on top with full rows, then the
/// "Projects" heading and each project's heading; an opened project lists
/// its sessions on one line each, the quiet ones past
/// [`PROJECT_QUIET_ROWS`] behind an "N more" row. Empty groups are left out.
pub(crate) fn flatten_overview(
    layout: &[Group],
    folds: &OverviewFolds<'_>,
    store: &Store,
) -> Vec<Row> {
    let mut rows = Vec::new();
    let (top, mut projects): (Vec<&Group>, Vec<&Group>) = layout
        .iter()
        .partition(|group| matches!(group.key, GroupKey::State(_)));
    for group in top {
        let is_collapsed = folds.collapsed.contains(&group.key);
        rows.push(Row::Header {
            group: group.key,
            count: group.members.len(),
            collapsed: is_collapsed,
            marks: Marks::default(),
        });
        if !is_collapsed {
            rows.extend(group.members.iter().copied().map(Row::Session));
        }
    }
    let section_collapsed = folds.collapsed.contains(&GroupKey::Projects);
    // The heading counts the user's projects, not the hidden folders.
    let noise = projects
        .iter()
        .position(|group| group.key == GroupKey::Hidden)
        .map(|at| projects.remove(at));
    if !projects.is_empty() {
        rows.push(Row::Header {
            group: GroupKey::Projects,
            count: projects.len(),
            collapsed: section_collapsed,
            marks: Marks::default(),
        });
    }
    if section_collapsed {
        projects.clear();
    }
    for group in projects {
        let GroupKey::Project(project) = group.key else {
            continue;
        };
        let mut marks = Marks::default();
        for summary in group.members.iter().filter_map(|key| store.get(*key)) {
            match state_group(summary) {
                StateGroup::Waiting => marks.waiting += 1,
                StateGroup::Failed => marks.failed += 1,
                StateGroup::Working => marks.working += 1,
                StateGroup::Resting => {}
            }
        }
        let folded = folds.projects.is_folded(project);
        rows.push(Row::Header {
            group: group.key,
            count: group.members.len(),
            collapsed: folded,
            marks,
        });
        if folded {
            continue;
        }
        let all = folds.show_all.contains(&project);
        let mut quiet = 0;
        let mut hidden = 0;
        for key in &group.members {
            let is_quiet = store.get(*key).is_none_or(|s| urgency(s) == 2);
            if !is_quiet || all || quiet < PROJECT_QUIET_ROWS {
                rows.push(Row::Member(*key));
                quiet += usize::from(is_quiet);
            } else {
                hidden += 1;
            }
        }
        if hidden > 0 {
            rows.push(Row::More { project, hidden });
        }
    }
    if let Some(group) = noise {
        rows.push(Row::Header {
            group: GroupKey::Hidden,
            count: group.members.len(),
            collapsed: !folds.hidden_open,
            marks: Marks::default(),
        });
        if folds.hidden_open {
            // Each row here needs its own project name to identify its folder.
            rows.extend(group.members.iter().copied().map(Row::Session));
        }
    }
    rows
}

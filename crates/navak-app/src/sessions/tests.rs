use std::time::{Duration, Instant};

use navak_core::model::{
    AgentKind, Attention, AttentionReason, ProjectId, SessionId, SessionState, SessionSummary,
};
use navak_ipc::{Event, SummaryPage};

use super::*;

fn summary(id: &str, project: i64, state: SessionState, activity: i64) -> SessionSummary {
    SessionSummary {
        provider: None,
        id: SessionId(id.to_owned()),
        agent: AgentKind::Claude,
        project_id: ProjectId(project),
        title: format!("title {id}"),
        state,
        attention: None,
        pinned: false,
        archived: false,
        created_at: 0,
        last_activity_at: activity,
        preview: None,
    }
}

fn waiting(mut s: SessionSummary, since: i64) -> SessionSummary {
    s.attention = Some(Attention {
        reason: AttentionReason::TurnFinished,
        since,
    });
    s
}

fn pinned(mut s: SessionSummary) -> SessionSummary {
    s.pinned = true;
    s
}

fn page(revision: u64, summaries: Vec<SessionSummary>) -> SummaryPage {
    SummaryPage {
        summaries,
        next_cursor: None,
        total: 0,
        revision,
    }
}

fn changed(revision: u64, s: SessionSummary) -> Event {
    Event::SummaryChanged {
        revision,
        summary: Box::new(s),
    }
}

fn removed(revision: u64, id: &str) -> Event {
    Event::SummaryRemoved {
        revision,
        session_id: SessionId(id.to_owned()),
    }
}

fn loaded(grouping: Grouping, summaries: Vec<SessionSummary>) -> SessionList {
    let mut list = SessionList::new(grouping);
    list.apply_page(page(10, summaries));
    list.update();
    list
}

fn id(text: &str) -> SessionId {
    SessionId(text.to_owned())
}

/// The rows as text: `#group(count)` for a header, the id for a session.
fn render(list: &SessionList) -> Vec<String> {
    list.rows()
        .iter()
        .map(|row| match row {
            Row::Header {
                group,
                count,
                collapsed,
                ..
            } => {
                let name = match group {
                    GroupKey::State(StateGroup::Waiting) => "waiting".to_owned(),
                    GroupKey::State(StateGroup::Working) => "working".to_owned(),
                    GroupKey::State(StateGroup::Failed) => "failed".to_owned(),
                    GroupKey::State(StateGroup::Resting) => "resting".to_owned(),
                    GroupKey::Project(project) => format!("p{}", project.0),
                    GroupKey::Projects => "projects".to_owned(),
                    GroupKey::Hidden => "hidden".to_owned(),
                };
                let fold = if *collapsed { "+" } else { "" };
                format!("#{name}({count}){fold}")
            }
            Row::Session(key) => list
                .summary(*key)
                .map_or_else(|| "?".to_owned(), |s| s.id.0.clone()),
            Row::Member(key) => list
                .summary(*key)
                .map_or_else(|| "?".to_owned(), |s| format!("  {}", s.id.0)),
            Row::More { hidden, .. } => format!("  +{hidden}"),
        })
        .collect()
}

fn mixed() -> Vec<SessionSummary> {
    vec![
        summary("idle-old", 1, SessionState::Idle, 100),
        summary("active", 2, SessionState::Active, 300),
        waiting(summary("wait-new", 1, SessionState::Idle, 500), 450),
        summary("failed", 2, SessionState::Failed, 200),
        waiting(summary("wait-old", 2, SessionState::Idle, 400), 350),
        summary("asleep-new", 3, SessionState::Asleep, 600),
        summary("waking", 3, SessionState::Waking, 50),
    ]
}

#[test]
fn the_state_grouping_should_order_groups_waiting_working_failed_resting() {
    let list = loaded(Grouping::State, mixed());
    assert_eq!(
        render(&list),
        [
            "#waiting(2)",
            "wait-old",
            "wait-new",
            "#working(2)",
            "active",
            "waking",
            "#failed(1)",
            "failed",
            "#resting(2)",
            "asleep-new",
            "idle-old",
        ]
    );
}

#[test]
fn a_failed_session_with_an_unseen_turn_should_wait_rather_than_fail() {
    let list = loaded(
        Grouping::State,
        vec![waiting(summary("a", 1, SessionState::Failed, 1), 1)],
    );
    assert_eq!(render(&list), ["#waiting(1)", "a"]);
}

#[test]
fn rows_of_equal_time_should_be_ordered_by_id() {
    let list = loaded(
        Grouping::State,
        vec![
            summary("c", 1, SessionState::Idle, 5),
            summary("a", 1, SessionState::Idle, 5),
            summary("b", 1, SessionState::Idle, 5),
        ],
    );
    assert_eq!(render(&list), ["#resting(3)", "a", "b", "c"]);
}

#[test]
fn a_pinned_session_should_lead_its_own_group_and_not_push_the_waiting_group_down() {
    let list = loaded(
        Grouping::State,
        vec![
            pinned(summary("pinned-old", 1, SessionState::Idle, 1)),
            summary("fresh", 1, SessionState::Idle, 9),
            waiting(summary("waits", 1, SessionState::Idle, 2), 2),
        ],
    );
    assert_eq!(
        render(&list),
        ["#waiting(1)", "waits", "#resting(2)", "pinned-old", "fresh"]
    );
}

#[test]
fn the_project_grouping_should_order_projects_by_their_freshest_activity() {
    let list = loaded(Grouping::Project, mixed());
    assert_eq!(
        render(&list),
        [
            "#p3(2)",
            "asleep-new",
            "waking",
            "#p1(2)",
            "wait-new",
            "idle-old",
            "#p2(3)",
            "wait-old",
            "active",
            "failed",
        ]
    );
}

#[test]
fn empty_groups_should_not_be_shown() {
    let list = loaded(
        Grouping::State,
        vec![summary("a", 1, SessionState::Active, 1)],
    );
    assert_eq!(render(&list), ["#working(1)", "a"]);
    let empty = loaded(Grouping::State, Vec::new());
    assert!(empty.rows().is_empty());
}

#[test]
fn a_collapsed_group_should_show_only_its_header_with_the_full_count() {
    let mut list = loaded(Grouping::State, mixed());
    list.set_collapsed(GroupKey::State(StateGroup::Working), true);
    list.update();
    assert_eq!(
        render(&list),
        [
            "#waiting(2)",
            "wait-old",
            "wait-new",
            "#working(2)+",
            "#failed(1)",
            "failed",
            "#resting(2)",
            "asleep-new",
            "idle-old",
        ]
    );
    assert_eq!(list.index_of(&id("active")), None);
}

fn archived(mut s: SessionSummary) -> SessionSummary {
    s.archived = true;
    s
}

#[test]
fn an_archived_summary_should_leave_the_active_view_and_join_the_archive() {
    let mut list = loaded(Grouping::State, mixed());
    assert_eq!(
        list.apply_event(changed(
            11,
            archived(summary("active", 2, SessionState::Asleep, 300))
        )),
        EventOutcome::Applied
    );
    list.update();
    assert!(!render(&list).contains(&"active".to_owned()));
    assert!(!list.is_shown(&id("active")));
    assert_eq!((list.len(), list.archived_count()), (6, 1));
    assert!(
        list.summaries().all(|(_, s)| s.id.0 != "active"),
        "search sees the view only"
    );

    list.set_view(View::Archived);
    list.update();
    assert_eq!(render(&list), ["#resting(1)", "active"]);
    assert_eq!(list.len(), 1);
    list.select(Some(id("wait-old")));
    assert_eq!(
        list.selected(),
        None,
        "only the view's sessions are selected"
    );
}

#[test]
fn archiving_the_selected_session_should_select_the_row_below() {
    let mut list = loaded(Grouping::State, mixed());
    list.select(Some(id("active")));
    list.apply_event(changed(
        11,
        archived(summary("active", 2, SessionState::Idle, 300)),
    ));
    list.update();
    assert_eq!(list.selected(), Some(&id("waking")));
    assert_eq!(list.selected_index(), list.index_of(&id("waking")));
}

#[test]
fn archiving_the_last_row_should_select_the_row_above_even_across_a_heading() {
    let mut list = loaded(Grouping::State, mixed());
    list.select(Some(id("idle-old")));
    list.apply_event(changed(
        11,
        archived(summary("idle-old", 1, SessionState::Idle, 100)),
    ));
    list.update();
    assert_eq!(list.selected(), Some(&id("asleep-new")));

    // The only row of its group: the next row is in the next group.
    list.select(Some(id("failed")));
    list.apply_event(changed(
        12,
        archived(summary("failed", 2, SessionState::Failed, 200)),
    ));
    list.update();
    assert_eq!(list.selected(), Some(&id("asleep-new")));
}

#[test]
fn a_frozen_list_should_drop_an_archived_row_and_keep_the_rest_in_place() {
    let mut list = loaded(Grouping::State, mixed());
    list.set_frozen(true);
    list.select(Some(id("wait-old")));
    // Marked read: by the real order it would leave "waiting".
    list.apply_event(changed(11, summary("wait-old", 2, SessionState::Idle, 400)));
    list.update();
    list.apply_event(changed(
        12,
        archived(summary("wait-old", 2, SessionState::Idle, 400)),
    ));
    list.update();
    assert_eq!(
        render(&list)[..3],
        ["#waiting(1)", "wait-new", "#working(2)"],
        "the rest keeps its frozen place"
    );
    assert_eq!(list.selected(), Some(&id("wait-new")));
}

#[test]
fn a_selection_in_a_folded_group_should_be_dropped_when_it_leaves() {
    let mut list = loaded(Grouping::State, mixed());
    list.select(Some(id("idle-old")));
    list.set_collapsed(GroupKey::State(StateGroup::Resting), true);
    list.update();
    list.apply_event(removed(11, "idle-old"));
    list.update();
    assert_eq!(list.selected(), None);
}

#[test]
fn switching_views_should_build_the_real_order_even_when_frozen() {
    let mut summaries = mixed();
    summaries.push(archived(summary("old-a", 1, SessionState::Asleep, 10)));
    summaries.push(archived(summary("old-b", 1, SessionState::Asleep, 20)));
    let mut list = loaded(Grouping::Project, summaries);
    list.set_frozen(true);
    list.set_view(View::Archived);
    list.update();
    assert_eq!(render(&list), ["#p1(2)", "old-b", "old-a"]);
    list.set_view(View::Active);
    list.update();
    assert_eq!(list.len(), 7);
    assert_eq!(list.archived_count(), 2);
}

#[test]
fn an_event_not_newer_than_the_first_page_should_be_ignored() {
    let mut list = loaded(Grouping::State, mixed());
    let stale = summary("active", 2, SessionState::Failed, 300);
    assert_eq!(
        list.apply_event(changed(10, stale.clone())),
        EventOutcome::Ignored
    );
    assert_eq!(
        list.apply_event(removed(9, "active")),
        EventOutcome::Ignored
    );
    assert_eq!(
        list.summary_by_id(&id("active")).map(|s| s.state),
        Some(SessionState::Active)
    );
    assert_eq!(list.apply_event(changed(11, stale)), EventOutcome::Applied);
    assert_eq!(
        list.summary_by_id(&id("active")).map(|s| s.state),
        Some(SessionState::Failed)
    );
    assert_eq!(list.revision(), Some(11));
}

#[test]
fn events_during_paging_should_wait_and_apply_only_when_newer_than_the_first_page() {
    let mut list = SessionList::new(Grouping::State);
    assert_eq!(
        list.apply_event(changed(4, summary("early", 1, SessionState::Idle, 1))),
        EventOutcome::Deferred
    );
    let mut first = page(5, vec![summary("a", 1, SessionState::Idle, 1)]);
    first.next_cursor = Some("next".to_owned());
    assert!(!list.apply_page(first));
    assert_eq!(
        list.apply_event(changed(6, summary("b", 1, SessionState::Active, 2))),
        EventOutcome::Deferred
    );
    assert!(list.is_loading());
    // The later page is newer than the first one and already holds "b".
    assert!(list.apply_page(page(6, vec![summary("b", 1, SessionState::Active, 2)])));
    assert!(!list.is_loading());
    list.update();
    assert_eq!(render(&list), ["#working(1)", "b", "#resting(1)", "a"]);
    assert_eq!(list.revision(), Some(6));
}

#[test]
fn a_newer_reset_should_ask_for_a_reload_and_an_older_one_should_not() {
    let mut list = loaded(Grouping::State, mixed());
    assert_eq!(
        list.apply_event(Event::SummaryReset { revision: 10 }),
        EventOutcome::Ignored
    );
    assert_eq!(
        list.apply_event(Event::SummaryReset { revision: 12 }),
        EventOutcome::ReloadNeeded
    );
    assert!(list.is_loading());
}

#[test]
fn a_reload_should_drop_rows_the_new_pages_lack_and_keep_the_rest_in_place() {
    let mut list = loaded(Grouping::State, mixed());
    list.select(Some(id("idle-old")));
    list.begin_reload();
    let mut summaries = mixed();
    summaries.retain(|s| s.id.0 != "idle-old");
    assert!(list.apply_page(page(20, summaries)));
    let changes = list.update();
    assert_eq!(changes.splices.len(), 1);
    assert_eq!(list.selected(), Some(&id("asleep-new")), "the row above");
    assert!(!render(&list).contains(&"idle-old".to_owned()));
}

#[test]
fn a_frozen_list_should_keep_a_row_in_place_when_its_state_changes() {
    let mut list = loaded(Grouping::State, mixed());
    let before = render(&list);
    list.set_frozen(true);
    list.apply_event(changed(11, summary("active", 2, SessionState::Idle, 900)));
    let changes = list.update();
    assert_eq!(render(&list), before);
    assert!(changes.splices.is_empty());
    assert_eq!(changes.updated, [list.index_of(&id("active")).unwrap_or(0)]);
    assert_eq!(
        list.summary_by_id(&id("active")).map(|s| s.state),
        Some(SessionState::Idle)
    );
}

#[test]
fn an_unfrozen_list_should_move_the_row_to_its_real_place() {
    let mut list = loaded(Grouping::State, mixed());
    list.set_frozen(true);
    list.apply_event(changed(11, summary("active", 2, SessionState::Idle, 900)));
    list.update();
    list.set_frozen(false);
    list.update();
    assert_eq!(
        render(&list),
        [
            "#waiting(2)",
            "wait-old",
            "wait-new",
            "#working(1)",
            "waking",
            "#failed(1)",
            "failed",
            "#resting(3)",
            "active",
            "asleep-new",
            "idle-old",
        ]
    );
}

#[test]
fn a_frozen_list_should_add_a_new_session_to_the_end_of_its_group() {
    let mut list = loaded(Grouping::State, mixed());
    list.set_frozen(true);
    list.apply_event(changed(11, summary("newest", 1, SessionState::Idle, 999)));
    list.update();
    let rows = render(&list);
    assert_eq!(rows.last().map(String::as_str), Some("newest"));
    assert!(rows.contains(&"#resting(3)".to_owned()));
}

#[test]
fn a_frozen_list_should_show_a_new_waiting_group_on_top() {
    let mut list = loaded(
        Grouping::State,
        vec![summary("a", 1, SessionState::Idle, 1)],
    );
    list.set_frozen(true);
    list.apply_event(changed(
        11,
        waiting(summary("b", 1, SessionState::Idle, 2), 2),
    ));
    list.update();
    assert_eq!(render(&list), ["#waiting(1)", "b", "#resting(1)", "a"]);
}

#[test]
fn a_frozen_list_should_drop_a_removed_session_and_its_empty_group() {
    let mut list = loaded(Grouping::State, mixed());
    list.set_frozen(true);
    list.apply_event(removed(11, "failed"));
    list.update();
    let rows = render(&list);
    assert!(!rows.contains(&"failed".to_owned()));
    assert!(!rows.contains(&"#failed(1)".to_owned()));
}

#[test]
fn a_frozen_list_should_still_follow_a_change_of_grouping() {
    let mut list = loaded(Grouping::State, mixed());
    list.set_frozen(true);
    list.set_grouping(Grouping::Project);
    list.update();
    assert_eq!(render(&list).first().map(String::as_str), Some("#p3(2)"));
}

#[test]
fn the_selection_should_follow_its_session_when_the_row_moves() {
    let mut list = loaded(Grouping::State, mixed());
    list.select(Some(id("idle-old")));
    assert_eq!(list.selected_index(), Some(10));
    list.apply_event(changed(
        11,
        summary("idle-old", 1, SessionState::Active, 999),
    ));
    list.update();
    assert_eq!(list.selected(), Some(&id("idle-old")));
    assert_eq!(list.selected_index(), Some(4));
}

#[test]
fn the_selection_should_move_to_the_next_row_when_its_session_is_removed() {
    let mut list = loaded(Grouping::State, mixed());
    list.select(Some(id("failed")));
    list.apply_event(removed(11, "failed"));
    list.update();
    assert_eq!(list.selected(), Some(&id("asleep-new")));
    assert_eq!(list.selected_index(), list.index_of(&id("asleep-new")));
}

#[test]
fn next_and_previous_should_skip_headers_and_collapsed_groups() {
    let mut list = loaded(Grouping::State, mixed());
    list.set_collapsed(GroupKey::State(StateGroup::Working), true);
    list.update();
    assert_eq!(list.select_next(), Some(1));
    list.select(Some(id("wait-new")));
    assert_eq!(list.select_next(), Some(5));
    assert_eq!(list.selected(), Some(&id("failed")));
    assert_eq!(list.select_previous(), Some(2));
    assert_eq!(list.selected(), Some(&id("wait-new")));
    list.select(Some(id("idle-old")));
    assert_eq!(list.select_next(), None);
    assert_eq!(list.selected(), Some(&id("idle-old")));
    list.select(Some(id("wait-old")));
    assert_eq!(list.select_previous(), None);
    assert_eq!(previous_session(list.rows(), None), Some(8));
}

#[test]
fn next_waiting_should_go_round_and_open_a_collapsed_group() {
    let mut list = loaded(Grouping::Project, mixed());
    list.set_collapsed(GroupKey::Project(ProjectId(2)), true);
    list.update();
    // The one waiting longest first, though its project comes second.
    assert_eq!(list.select_next_waiting(), Some(id("wait-old")));
    assert!(!list.is_collapsed(GroupKey::Project(ProjectId(2))));
    list.update();
    assert_eq!(list.selected_index(), list.index_of(&id("wait-old")));
    assert!(list.selected_index().is_some());
    assert_eq!(list.select_next_waiting(), Some(id("wait-new")));
    assert_eq!(list.select_next_waiting(), Some(id("wait-old")));
}

#[test]
fn next_waiting_should_start_at_the_longest_waiting_whatever_the_grouping() {
    let mut list = loaded(
        Grouping::Project,
        vec![
            waiting(summary("asked-late", 1, SessionState::Active, 900), 800),
            waiting(summary("asked-early", 3, SessionState::Active, 100), 50),
            waiting(summary("asked-mid", 2, SessionState::Active, 500), 400),
        ],
    );
    assert_eq!(list.select_next_waiting(), Some(id("asked-early")));
    assert_eq!(list.select_next_waiting(), Some(id("asked-mid")));
    assert_eq!(list.select_next_waiting(), Some(id("asked-late")));
    assert_eq!(list.select_next_waiting(), Some(id("asked-early")));
}

#[test]
fn next_waiting_should_find_a_lone_waiting_session_again() {
    let mut list = loaded(
        Grouping::State,
        vec![
            waiting(summary("w", 1, SessionState::Idle, 1), 1),
            summary("a", 1, SessionState::Idle, 2),
        ],
    );
    assert_eq!(list.select_next_waiting(), Some(id("w")));
    assert_eq!(list.select_next_waiting(), Some(id("w")));
}

#[test]
fn index_of_should_find_the_row_of_a_session() {
    let list = loaded(Grouping::State, mixed());
    for (index, row) in list.rows().iter().enumerate() {
        if let Row::Session(key) = row {
            let session = list.summary(*key).map(|s| s.id.clone());
            assert_eq!(session.and_then(|s| list.index_of(&s)), Some(index));
        }
    }
    assert_eq!(list.index_of(&id("nobody")), None);
}

#[test]
fn a_data_change_should_repaint_one_row_and_splice_nothing() {
    let mut list = loaded(Grouping::State, mixed());
    let mut renamed = summary("idle-old", 1, SessionState::Idle, 100);
    renamed.title = "renamed".to_owned();
    list.apply_event(changed(11, renamed));
    let changes = list.update();
    assert!(changes.splices.is_empty());
    assert_eq!(changes.updated, [10]);
}

#[test]
fn a_repeated_summary_should_change_nothing() {
    let mut list = loaded(Grouping::State, mixed());
    list.apply_event(changed(11, summary("idle-old", 1, SessionState::Idle, 100)));
    assert!(list.update().is_empty());
}

#[test]
fn one_moved_row_in_a_long_list_should_be_two_small_splices() {
    let mut list = loaded(
        Grouping::State,
        generated(5_000, &mut fastrand::Rng::with_seed(1)),
    );
    let last = list
        .rows()
        .iter()
        .rev()
        .find_map(|row| list.summary(row.session()?).cloned());
    let Some(mut last) = last else {
        panic!("no session rows");
    };
    last.last_activity_at = i64::MAX / 2;
    list.apply_event(changed(11, last));
    let before = list.rows().to_vec();
    let changes = list.update();
    let replaced: usize = changes
        .splices
        .iter()
        .map(|s| s.old.len() + s.new.len())
        .sum();
    assert!(replaced <= 4, "{changes:?}");
    let mut patched = before;
    changes.apply(&mut patched, list.rows());
    assert_eq!(patched, list.rows());
}

#[test]
fn the_diff_should_rebuild_the_new_list_from_the_old_on_random_lists() {
    for seed in 0..300 {
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut old_unique: Vec<u32> = (0..rng.usize(0..40)).map(|_| rng.u32(0..60)).collect();
        old_unique.sort_unstable();
        old_unique.dedup();
        rng.shuffle(&mut old_unique);
        let mut new: Vec<u32> = old_unique
            .iter()
            .copied()
            .filter(|_| rng.u8(0..10) > 1)
            .collect();
        for _ in 0..rng.usize(0..5) {
            let value = rng.u32(60..90);
            if !new.contains(&value) {
                let at = rng.usize(0..=new.len());
                new.insert(at, value);
            }
        }
        for _ in 0..rng.usize(0..4) {
            if new.len() > 1 {
                let from = rng.usize(0..new.len());
                let value = new.remove(from);
                let to = rng.usize(0..=new.len());
                new.insert(to, value);
            }
        }
        let changes = diff(&old_unique, &new, 90, |v| *v as usize, |a, b| a != b);
        let mut patched = old_unique.clone();
        changes.apply(&mut patched, &new);
        assert_eq!(patched, new, "seed {seed}: {changes:?}");
    }
}

/// Random summaries over a few projects and every state.
fn generated(count: usize, rng: &mut fastrand::Rng) -> Vec<SessionSummary> {
    (0..count)
        .map(|n| random_summary(&format!("s{n:05}"), rng))
        .collect()
}

fn random_summary(id: &str, rng: &mut fastrand::Rng) -> SessionSummary {
    let states = [
        SessionState::Asleep,
        SessionState::Waking,
        SessionState::Active,
        SessionState::Idle,
        SessionState::Failed,
    ];
    let state = states[rng.usize(0..states.len())];
    let mut s = summary(id, rng.i64(0..20), state, rng.i64(0..1_000_000));
    if rng.u8(0..10) == 0 {
        s = waiting(s, rng.i64(0..1_000_000));
    }
    s.pinned = rng.u8(0..30) == 0;
    s
}

#[test]
fn applying_the_diff_should_give_the_new_rows_on_random_event_sequences() {
    for seed in 0..40 {
        let mut rng = fastrand::Rng::with_seed(seed);
        let grouping = match rng.u8(0..3) {
            0 => Grouping::State,
            1 => Grouping::Project,
            _ => Grouping::Overview,
        };
        let mut list = loaded(grouping, generated(rng.usize(0..120), &mut rng));
        let mut revision = 10;
        let mut next_id = 10_000;
        let mut built_with = grouping;
        for step in 0..200 {
            revision += 1;
            let ids: Vec<SessionId> = list
                .rows()
                .iter()
                .filter_map(|row| list.summary(row.session()?).map(|s| s.id.clone()))
                .collect();
            match rng.u8(0..10) {
                0 => {
                    next_id += 1;
                    let s = random_summary(&format!("n{next_id}"), &mut rng);
                    list.apply_event(changed(revision, s));
                }
                1 if !ids.is_empty() => {
                    let gone = &ids[rng.usize(0..ids.len())];
                    list.apply_event(removed(revision, &gone.0));
                }
                2 => list.set_frozen(!list.is_frozen()),
                3 => {
                    let headers: Vec<GroupKey> = list
                        .rows()
                        .iter()
                        .filter_map(|row| match row {
                            Row::Header { group, .. } => Some(*group),
                            _ => None,
                        })
                        .collect();
                    if !headers.is_empty() {
                        let group = headers[rng.usize(0..headers.len())];
                        list.set_collapsed(group, !list.is_collapsed(group));
                    }
                }
                4 if rng.u8(0..5) == 0 => list.set_grouping(match list.grouping() {
                    Grouping::State => Grouping::Project,
                    Grouping::Project => Grouping::Overview,
                    Grouping::Overview => Grouping::State,
                }),
                5 => {
                    let more = list.rows().iter().find_map(|row| match row {
                        Row::More { project, .. } => Some(*project),
                        _ => None,
                    });
                    if let Some(project) = more {
                        list.set_show_all(project, true);
                    }
                }
                _ if !ids.is_empty() => {
                    let target = &ids[rng.usize(0..ids.len())];
                    list.apply_event(changed(revision, random_summary(&target.0, &mut rng)));
                }
                _ => {}
            }
            let before = list.rows().to_vec();
            let frozen_before = list.is_frozen();
            let changes = list.update();
            let mut patched = before.clone();
            changes.apply(&mut patched, list.rows());
            assert_eq!(patched, list.rows(), "seed {seed} step {step}");
            assert!(changes.updated.windows(2).all(|w| w[0] < w[1]));
            if frozen_before && list.grouping() == built_with {
                assert_frozen_order_kept(&before, list.rows());
            }
            built_with = list.grouping();
        }
    }
}

/// Rows present before and after keep their relative order.
fn assert_frozen_order_kept(before: &[Row], after: &[Row]) {
    let kept: Vec<RowId> = after
        .iter()
        .map(Row::id)
        .filter(|id| before.iter().any(|row| row.id() == *id))
        .collect();
    let previous: Vec<RowId> = before
        .iter()
        .map(Row::id)
        .filter(|id| kept.contains(id))
        .collect();
    assert_eq!(kept, previous);
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

/// Timing on 5 000 sessions. Run it in release:
/// `cargo test --release -p navak-app sessions::tests::timing -- --ignored --nocapture`.
#[test]
#[ignore = "timing, run by hand in release"]
fn timing_on_five_thousand_sessions() {
    let mut rng = fastrand::Rng::with_seed(7);
    let summaries = generated(5_000, &mut rng);
    let mut list = loaded(Grouping::State, summaries.clone());

    let mut rebuild = Vec::new();
    for _ in 0..31 {
        let mut fresh = SessionList::new(Grouping::State);
        fresh.apply_page(page(10, summaries.clone()));
        let started = Instant::now();
        fresh.update();
        rebuild.push(started.elapsed());
    }

    let mut one_event = Vec::new();
    let mut one_move = Vec::new();
    for n in 0..201 {
        let target = &summaries[rng.usize(0..summaries.len())];
        let mut data_only = target.clone();
        data_only.title = format!("renamed {n}");
        let started = Instant::now();
        list.apply_event(changed(11 + n, data_only));
        list.update();
        one_event.push(started.elapsed());

        let mut moved = target.clone();
        moved.state = SessionState::Active;
        moved.last_activity_at = 2_000_000 + n as i64;
        let started = Instant::now();
        list.apply_event(changed(11 + n, moved));
        list.update();
        one_move.push(started.elapsed());
    }

    let mut project = loaded(Grouping::Project, summaries);
    let mut project_move = Vec::new();
    for n in 0..201 {
        let mut moved = random_summary(&format!("s{:05}", rng.usize(0..5_000)), &mut rng);
        moved.last_activity_at = 3_000_000 + n;
        let started = Instant::now();
        project.apply_event(changed(500 + n as u64, moved));
        project.update();
        project_move.push(started.elapsed());
    }

    println!(
        "5000 sessions, medians: full rebuild {:?}, one data change {:?}, one move (state) {:?}, one move (project) {:?}",
        median(rebuild),
        median(one_event),
        median(one_move),
        median(project_move),
    );
}

fn key(list: &SessionList, text: &str) -> SessionKey {
    list.summaries()
        .find(|(_, s)| s.id.0 == text)
        .map(|(key, _)| key)
        .expect("a session of the list")
}

#[test]
fn a_filter_should_show_its_sessions_flat_in_its_order() {
    let mut list = loaded(Grouping::State, mixed());
    let keys = vec![key(&list, "failed"), key(&list, "wait-new")];
    list.set_filter(Some(keys));
    list.update();
    assert!(list.is_filtered());
    assert_eq!(render(&list), ["failed", "wait-new"]);
    // Moving through the results needs no headers to skip.
    assert_eq!(list.select_next(), Some(0));
    assert_eq!(list.select_next(), Some(1));
    assert_eq!(list.select_next(), None);
}

#[test]
fn clearing_the_filter_should_bring_back_the_groups_and_the_selection() {
    let mut list = loaded(Grouping::State, mixed());
    list.select(Some(id("idle-old")));
    let grouped = render(&list);
    list.set_frozen(true);
    list.set_filter(Some(vec![key(&list, "active")]));
    list.update();
    assert_eq!(list.selected_index(), None, "not among the results");
    list.set_filter(None);
    list.update();
    assert_eq!(render(&list), grouped);
    assert_eq!(list.selected(), Some(&id("idle-old")));
    assert_eq!(list.selected_index(), Some(10));
}

#[test]
fn a_session_that_leaves_the_list_should_leave_the_results() {
    let mut list = loaded(Grouping::State, mixed());
    let keys = vec![key(&list, "failed"), key(&list, "active")];
    list.set_filter(Some(keys));
    list.update();
    list.apply_event(removed(11, "failed"));
    let mut archived = summary("active", 2, SessionState::Active, 300);
    archived.archived = true;
    list.apply_event(changed(12, archived));
    list.update();
    assert!(render(&list).is_empty());
}

// --- The overview -------------------------------------------------------------

fn marks_of(list: &SessionList, project: i64) -> Option<Marks> {
    list.rows().iter().find_map(|row| match row {
        Row::Header {
            group: GroupKey::Project(p),
            marks,
            ..
        } if p.0 == project => Some(*marks),
        _ => None,
    })
}

#[test]
fn the_overview_should_list_what_needs_the_user_then_what_runs_then_folded_projects() {
    let list = loaded(Grouping::Overview, mixed());
    assert_eq!(
        render(&list),
        [
            "#waiting(3)",
            "wait-old",
            "wait-new",
            "failed",
            "#working(2)",
            "active",
            "waking",
            "#projects(3)",
            "#p3(2)+",
            "#p1(2)+",
            "#p2(3)+",
        ]
    );
}

#[test]
fn hidden_projects_should_be_left_out_until_shown_then_folded_at_the_bottom() {
    let summaries = vec![
        summary("real-old", 1, SessionState::Asleep, 100),
        summary("noise-new", 9, SessionState::Active, 900),
        summary("real-new", 2, SessionState::Asleep, 500),
    ];
    let mut list = loaded(Grouping::Overview, summaries);
    list.set_hidden_projects([ProjectId(9)].into_iter().collect());
    list.update();
    let off = render(&list);
    let project_ids = [ProjectId(1), ProjectId(9), ProjectId(2)];
    assert_eq!(
        list.picker_projects(&project_ids),
        [ProjectId(2), ProjectId(1)]
    );
    assert_eq!(list.summaries().count(), 2);
    assert!(!list.is_shown(&id("noise-new")));

    list.set_show_hidden(true);
    list.update();
    let on = render(&list);
    assert_eq!(
        list.picker_projects(&project_ids),
        [ProjectId(2), ProjectId(1), ProjectId(9)]
    );
    list.set_collapsed(GroupKey::Hidden, false);
    list.update();
    let opened = render(&list);

    assert_eq!(off, ["#projects(2)", "#p2(1)+", "#p1(1)+"]);
    assert_eq!(
        on,
        ["#projects(2)", "#p2(1)+", "#p1(1)+", "#hidden(1)+"],
        "newest noise still goes last, and the heading counts real projects"
    );
    assert_eq!(opened.last().map(String::as_str), Some("noise-new"));
    let noise = key(&list, "noise-new");
    list.set_filter(Some(vec![noise]));
    list.set_show_hidden(false);
    list.update();
    assert!(list.rows().is_empty());
    assert_eq!(list.len(), 2);
}

#[test]
fn a_folded_project_should_count_who_waits_failed_and_works() {
    let list = loaded(Grouping::Overview, mixed());
    assert_eq!(
        marks_of(&list, 2),
        Some(Marks {
            waiting: 1,
            failed: 1,
            working: 1
        })
    );
    assert_eq!(
        marks_of(&list, 3),
        Some(Marks {
            waiting: 0,
            failed: 0,
            working: 1
        })
    );
}

#[test]
fn an_opened_project_should_list_every_session_with_the_urgent_ones_first() {
    let mut list = loaded(Grouping::Overview, mixed());
    list.set_collapsed(GroupKey::Project(ProjectId(2)), false);
    list.set_collapsed(GroupKey::Project(ProjectId(1)), false);
    list.update();
    let rows = render(&list);
    let p1 = rows.iter().position(|row| row == "#p1(2)").unwrap_or(0);
    assert_eq!(rows[p1 + 1..p1 + 3], ["  wait-new", "  idle-old"]);
    let p2 = rows.iter().position(|row| row == "#p2(3)").unwrap_or(0);
    assert_eq!(
        rows[p2 + 1..],
        ["  wait-old", "  failed", "  active"],
        "waiting and failed, then running"
    );
    // A session on top is in its project as well.
    assert!(rows.contains(&"wait-old".to_owned()));
}

#[test]
fn the_overview_should_leave_out_empty_groups() {
    let list = loaded(
        Grouping::Overview,
        vec![summary("quiet", 1, SessionState::Idle, 10)],
    );
    assert_eq!(render(&list), ["#projects(1)", "#p1(1)+"]);
    let empty = loaded(Grouping::Overview, Vec::new());
    assert!(render(&empty).is_empty());
}

#[test]
fn many_quiet_sessions_should_hide_behind_a_more_row_until_asked() {
    let mut summaries: Vec<SessionSummary> = (0..8)
        .map(|n| summary(&format!("q{n}"), 1, SessionState::Idle, 100 - n))
        .collect();
    summaries.push(summary("run", 1, SessionState::Active, 1));
    let mut list = loaded(Grouping::Overview, summaries);
    list.set_collapsed(GroupKey::Project(ProjectId(1)), false);
    list.update();
    let rows = render(&list);
    let at = rows.iter().position(|row| row == "#p1(9)").unwrap_or(0);
    assert_eq!(
        rows[at + 1..],
        ["  run", "  q0", "  q1", "  q2", "  q3", "  q4", "  +3"],
        "the running one is never hidden"
    );
    list.set_show_all(ProjectId(1), true);
    list.update();
    assert_eq!(render(&list).last().map(String::as_str), Some("  q7"));
}

#[test]
fn the_selection_should_stay_on_the_row_it_was_picked_on() {
    let mut list = loaded(Grouping::Overview, mixed());
    list.set_collapsed(GroupKey::Project(ProjectId(2)), false);
    list.update();
    let rows = render(&list);
    let member = rows.iter().position(|row| row == "  wait-old");
    let top = rows.iter().position(|row| row == "wait-old");
    assert!(member.is_some() && top.is_some());
    list.select_row(member.unwrap_or(0));
    assert_eq!(list.selected_index(), member);
    assert!(list.is_selected_in_project());
    list.select_in_project(Some(id("wait-old")), false);
    assert_eq!(list.selected_index(), top);
    assert_eq!(list.index_of(&id("wait-old")), top, "the row on top first");
}

#[test]
fn the_cursor_should_stop_on_sessions_projects_and_more_rows_through_every_group() {
    let mut list = loaded(Grouping::Overview, mixed());
    list.set_collapsed(GroupKey::Project(ProjectId(3)), false);
    list.update();
    let rows = list.rows().to_vec();
    let text = render(&list);
    let mut stops = Vec::new();
    let mut at = None;
    while let Some(next) = next_stop(&rows, at) {
        stops.push(text[next].clone());
        at = Some(next);
    }
    assert_eq!(
        stops,
        [
            "wait-old",
            "wait-new",
            "failed",
            "active",
            "waking",
            "#p3(2)",
            "  waking",
            "  asleep-new",
            "#p1(2)+",
            "#p2(3)+",
        ]
    );
    assert_eq!(previous_stop(&rows, Some(5)), Some(3));
    assert_eq!(previous_stop(&rows, None), Some(rows.len() - 1));
}

#[test]
fn the_overview_of_the_archive_should_list_its_sessions_as_rows_the_keyboard_reaches() {
    let mut summaries = mixed();
    summaries.push(pinned(archived(summary("old", 1, SessionState::Idle, 10))));
    let mut list = loaded(Grouping::Overview, summaries);
    list.set_view(View::Archived);
    list.update();
    assert_eq!(render(&list), ["#projects(1)", "#p1(1)", "  old"]);
    let first = next_session(list.rows(), None);
    assert_eq!(first, Some(2), "Home lands on the archived session");
    list.select_row(first.unwrap_or(0));
    assert_eq!(list.selected(), Some(&id("old")));

    // A project folded in the archive leaves the active view's folds alone.
    list.set_collapsed(GroupKey::Project(ProjectId(1)), true);
    list.update();
    assert_eq!(render(&list), ["#projects(1)", "#p1(1)+"]);
    assert!(list.expanded_projects().is_empty());
    list.set_view(View::Active);
    list.update();
    assert!(list.is_collapsed(GroupKey::Project(ProjectId(1))));
}

#[test]
fn opened_projects_should_be_kept_apart_from_the_folds_of_other_groupings() {
    let mut list = loaded(Grouping::Overview, mixed());
    list.set_expanded_projects([ProjectId(1)]);
    list.update();
    assert!(!list.is_collapsed(GroupKey::Project(ProjectId(1))));
    assert!(list.is_collapsed(GroupKey::Project(ProjectId(2))));
    list.set_grouping(Grouping::Project);
    list.update();
    assert!(
        !list.is_collapsed(GroupKey::Project(ProjectId(2))),
        "the project grouping shows every group open"
    );
    assert_eq!(
        list.expanded_projects().iter().copied().collect::<Vec<_>>(),
        [ProjectId(1)]
    );
}

#[test]
fn a_frozen_overview_should_add_a_new_waiting_session_on_top_and_keep_its_project_row() {
    let mut list = loaded(Grouping::Overview, mixed());
    list.set_frozen(true);
    list.apply_event(changed(
        11,
        waiting(summary("idle-old", 1, SessionState::Idle, 700), 690),
    ));
    list.update();
    let rows = render(&list);
    assert_eq!(
        rows[..5],
        ["#waiting(4)", "wait-old", "wait-new", "failed", "idle-old"]
    );
    assert_eq!(marks_of(&list, 1).map(|m| m.waiting), Some(2));
}

#[test]
fn the_overview_should_put_questions_before_failures_on_top() {
    let mut failed_turn = summary("failed-turn", 1, SessionState::Idle, 10);
    failed_turn.attention = Some(Attention {
        reason: AttentionReason::Failed,
        since: 5,
    });
    let list = loaded(
        Grouping::Overview,
        vec![
            failed_turn,
            waiting(summary("question", 1, SessionState::Idle, 90), 80),
        ],
    );
    assert_eq!(
        render(&list)[..3],
        ["#waiting(2)", "question", "failed-turn"]
    );
}

#[test]
fn next_waiting_in_the_overview_should_visit_each_session_once() {
    let mut list = loaded(Grouping::Overview, mixed());
    let mut seen = Vec::new();
    for _ in 0..3 {
        if let Some(id) = list.select_next_waiting() {
            seen.push(id.0);
        }
        list.update();
    }
    assert_eq!(seen, ["wait-old", "wait-new", "wait-old"]);
}

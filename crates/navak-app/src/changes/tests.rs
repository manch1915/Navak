use std::time::{Duration, Instant};

use navak_core::model::{HunkMark, SessionId};
use navak_core::review::LineSide;
use navak_ipc::{
    ApplyAction, DiffTarget, GitBranch, GitBranchState, GitBranches, GitChange, GitContent,
    GitDiff, GitFileDiff, GitFileStatus, GitHunk, GitStatus, GitStatusEntry, PendingWork,
    RemovalOutcome, WorktreeInfo, WorktreeList, WorktreeRemoval, WorktreeState,
};

use super::worktrees::{Press, Removal, Worktrees};
use super::*;
use crate::engine::{GitRefusal, PanelOp, PanelReply, PanelRequest};

fn session() -> SessionId {
    SessionId("s1".to_owned())
}

fn hunk(id: &str, old_start: u32, new_start: u32, lines: &[&str]) -> GitHunk {
    GitHunk {
        id: id.to_owned(),
        old_start,
        old_lines: 0,
        new_start,
        new_lines: 0,
        section: String::new(),
        lines: lines.iter().map(|line| (*line).to_owned()).collect(),
        crlf: false,
        no_newline: Vec::new(),
        mark: None,
    }
}

fn file(path: &str, hunks: Vec<GitHunk>) -> GitFileDiff {
    GitFileDiff {
        path: path.to_owned(),
        old_path: None,
        status: GitFileStatus::Modified,
        similarity: None,
        content: GitContent::Text,
        hunks,
        truncated: false,
        revision: format!("rev-{path}"),
    }
}

fn diff(files: Vec<GitFileDiff>) -> GitDiff {
    GitDiff {
        target: DiffTarget::Unstaged,
        base: None,
        files,
        truncated: false,
    }
}

fn sample() -> GitDiff {
    diff(vec![
        file(
            "src/main.rs",
            vec![
                hunk("aaaa", 10, 10, &[" keep", "-old", "+new", "+more", " tail"]),
                hunk("bbbb", 40, 41, &["-gone"]),
            ],
        ),
        file("Cargo.toml", vec![hunk("cccc", 1, 1, &["+[x]"])]),
    ])
}

/// The diff request among `asks`, answered with `diff`.
fn answer_diff(model: &mut Changes, asks: &[PanelRequest], with: GitDiff) {
    let ask = asks
        .iter()
        .find(|ask| matches!(ask.op, PanelOp::GitDiff(_)))
        .expect("a diff is asked for");
    model.on_answer(ask.request, Ok(PanelReply::GitDiff(Box::new(with))));
}

fn shown() -> Changes {
    let mut model = Changes::new();
    let asks = model.show(Some(session()), Tab::Diff);
    answer_diff(&mut model, &asks, sample());
    model
}

fn apply_of(ask: &PanelRequest) -> &GitApply {
    match &ask.op {
        PanelOp::GitApply(apply) => apply,
        other => panic!("not an apply: {other:?}"),
    }
}

#[test]
fn rows_number_both_sides_from_the_hunk_starts() {
    let model = shown();
    let rows = model.rows();
    let kinds: Vec<RowKind> = rows.iter().map(|row| row.kind).collect();
    assert_eq!(
        kinds,
        [
            RowKind::Hunk,
            RowKind::Context,
            RowKind::Removed,
            RowKind::Added,
            RowKind::Added,
            RowKind::Context,
            RowKind::Hunk,
            RowKind::Removed,
        ]
    );
    let numbers: Vec<(Option<u32>, Option<u32>)> =
        rows.iter().map(|row| (row.old, row.new)).collect();
    assert_eq!(numbers[1], (Some(10), Some(10)));
    assert_eq!(numbers[2], (Some(11), None));
    assert_eq!(numbers[3], (None, Some(11)));
    assert_eq!(numbers[4], (None, Some(12)));
    assert_eq!(numbers[5], (Some(12), Some(13)));
    assert_eq!(numbers[7], (Some(40), None));
}

#[test]
fn accepting_stages_the_hunk_under_the_cursor_with_the_shown_revision() {
    let mut model = shown();
    model.move_to(7);
    let ask = model.accept(Scope::Hunk).expect("an apply goes");
    let apply = apply_of(&ask);
    assert_eq!(apply.action, ApplyAction::Stage);
    assert_eq!(apply.hunk, Some(1));
    assert_eq!(apply.path, "src/main.rs");
    assert_eq!(apply.revision, "rev-src/main.rs");
    assert!(!apply.confirmed);
    // One change at a time.
    assert_eq!(model.accept(Scope::File), None);
    assert_eq!(model.notice(), Some(&Notice::Busy));
}

#[test]
fn the_index_view_accepts_as_unstage_and_does_not_reject() {
    let mut model = shown();
    let asks = model.toggle_target();
    answer_diff(&mut model, &asks, sample());
    model.move_to(1);
    let ask = model.accept(Scope::File).expect("an apply goes");
    assert_eq!(apply_of(&ask).action, ApplyAction::Unstage);
    assert_eq!(apply_of(&ask).hunk, None);
    assert_eq!(apply_of(&ask).target, DiffTarget::Staged);
    let mut model = shown();
    model.toggle_target();
    assert_eq!(model.reject(Scope::Hunk, false, Instant::now()), None);
    assert_eq!(model.notice(), Some(&Notice::RejectUnstagedOnly));
}

#[test]
fn a_reject_goes_only_on_a_second_fresh_press_and_says_confirmed() {
    let mut model = shown();
    model.move_to(2);
    let now = Instant::now();
    assert_eq!(model.reject(Scope::Hunk, false, now), None);
    assert_eq!(model.armed(), Some(Scope::Hunk));
    assert_eq!(model.notice(), Some(&Notice::ConfirmReject(Scope::Hunk)));
    // The arming key held down repeats: never a confirmation.
    for step in 1..20 {
        let later = now + Duration::from_millis(30 * step);
        assert_eq!(model.reject(Scope::Hunk, true, later), None);
    }
    let ask = model
        .reject(Scope::Hunk, false, now + Duration::from_secs(1))
        .expect("the second press rejects");
    let apply = apply_of(&ask);
    assert_eq!(apply.action, ApplyAction::Discard);
    assert!(apply.confirmed);
    assert_eq!(apply.hunk, Some(0));
    assert_eq!(model.armed(), None);
}

#[test]
fn a_late_second_press_arms_again_instead_of_rejecting() {
    let mut model = shown();
    model.move_to(2);
    let now = Instant::now();
    model.reject(Scope::Hunk, false, now);
    assert_eq!(
        model.reject(
            Scope::Hunk,
            false,
            now + ARM_TIMEOUT + Duration::from_millis(1)
        ),
        None
    );
    assert_eq!(model.armed(), Some(Scope::Hunk));
}

#[test]
fn focus_leaving_a_move_or_another_hunk_disarms_the_reject() {
    let now = Instant::now();
    let mut model = shown();
    model.move_to(2);
    model.reject(Scope::Hunk, false, now);
    model.focus_left();
    assert_eq!(model.armed(), None);
    assert_eq!(model.reject(Scope::Hunk, false, now), None);

    let mut model = shown();
    model.move_to(2);
    model.reject(Scope::Hunk, false, now);
    model.step(true);
    assert_eq!(model.armed(), None);

    // Armed on the first hunk, the press on the second arms that one.
    let mut model = shown();
    model.move_to(2);
    model.reject(Scope::Hunk, false, now);
    model.cursor = 7;
    assert_eq!(model.reject(Scope::Hunk, false, now), None);
    // A file reject does not take the hunk's arming either.
    assert_eq!(model.reject(Scope::File, false, now), None);
    assert_eq!(model.armed(), Some(Scope::File));
}

#[test]
fn a_changed_file_applies_nothing_and_reads_the_diff_again() {
    let mut model = shown();
    model.move_to(2);
    let ask = model.accept(Scope::Hunk).expect("an apply goes");
    let asks = model.on_answer(
        ask.request,
        Ok(PanelReply::GitRefused {
            refusal: GitRefusal::Changed,
            detail: String::new(),
        }),
    );
    assert_eq!(model.notice(), Some(&Notice::Changed));
    assert!(asks.iter().any(|ask| matches!(ask.op, PanelOp::GitDiff(_))));
    assert!(
        !asks
            .iter()
            .any(|ask| matches!(ask.op, PanelOp::GitApply(_)))
    );
}

#[test]
fn a_renamed_file_goes_whole_only() {
    let mut model = Changes::new();
    let asks = model.show(Some(session()), Tab::Diff);
    let mut renamed = file("new.rs", vec![hunk("dddd", 1, 1, &["-a", "+b"])]);
    renamed.status = GitFileStatus::Renamed;
    renamed.old_path = Some("old.rs".to_owned());
    answer_diff(&mut model, &asks, diff(vec![renamed]));
    model.move_to(1);
    assert_eq!(model.accept(Scope::Hunk), None);
    assert_eq!(model.notice(), Some(&Notice::WholeFileOnly));
    let ask = model.accept(Scope::File).expect("the file goes");
    assert_eq!(apply_of(&ask).hunk, None);
}

#[test]
fn comments_gather_under_their_lines_and_go_as_one_message() {
    let mut model = shown();
    model.move_to(3);
    assert!(model.start_comment());
    assert_eq!(model.rows()[4].kind, RowKind::Composing);
    assert!(model.add_comment("  rename this  "));
    model.move_to(2);
    assert!(model.start_comment());
    assert!(model.add_comment("why removed?"));
    // An empty one is dropped.
    model.move_to(1);
    assert!(model.start_comment());
    assert!(!model.add_comment("   "));
    let comments = model.comments();
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0].line, 11);
    assert_eq!(comments[0].side, LineSide::New);
    assert_eq!(comments[0].quote, "new");
    assert_eq!(comments[0].text, "rename this");
    assert_eq!(comments[1].side, LineSide::Old);
    assert_eq!(comments[1].line, 11);
    assert!(
        model
            .rows()
            .iter()
            .filter(|row| matches!(row.kind, RowKind::Comment(_)))
            .count()
            == 2
    );
    let ask = model.send_comments().expect("the comments go");
    match &ask.op {
        PanelOp::SendComments { comments, .. } => assert_eq!(comments.len(), 2),
        other => panic!("{other:?}"),
    }
    // Not twice while on the way.
    assert_eq!(model.send_comments(), None);
    model.on_answer(ask.request, Ok(PanelReply::CommentsQueued));
    assert!(model.comments().is_empty());
    assert_eq!(model.notice(), Some(&Notice::Sent(2)));
}

#[test]
fn a_lost_answer_keeps_the_comments_and_says_so() {
    let mut model = shown();
    model.move_to(1);
    model.start_comment();
    model.add_comment("x");
    let ask = model.send_comments().expect("the comments go");
    model.on_answer(ask.request, Err(ActionError::Unknown));
    assert_eq!(model.comments().len(), 1);
    assert_eq!(model.notice(), Some(&Notice::SendUnknown));
}

#[test]
fn comments_stay_with_their_session() {
    let mut model = shown();
    model.move_to(1);
    model.start_comment();
    model.add_comment("x");
    model.follow(Some(SessionId("s2".to_owned())));
    assert!(model.comments().is_empty());
    model.follow(Some(session()));
    assert_eq!(model.comments().len(), 1);
}

#[test]
fn an_answer_for_the_session_left_is_dropped() {
    let mut model = Changes::new();
    let asks = model.show(Some(session()), Tab::Diff);
    model.follow(Some(SessionId("s2".to_owned())));
    answer_diff(&mut model, &asks, sample());
    assert!(model.diff().is_none());
}

#[test]
fn the_cursor_stays_on_its_file_when_the_diff_is_read_again() {
    let mut model = shown();
    model.select_file(1);
    assert_eq!(model.file().map(|f| f.path.as_str()), Some("Cargo.toml"));
    let asks = model.reload();
    let mut again = sample();
    again.files.reverse();
    answer_diff(&mut model, &asks, again);
    assert_eq!(model.file().map(|f| f.path.as_str()), Some("Cargo.toml"));
    assert_eq!(model.file_index(), 0);
}

#[test]
fn marks_come_from_the_engine() {
    let mut model = Changes::new();
    let asks = model.show(Some(session()), Tab::Diff);
    let mut marked = sample();
    marked.files[0].hunks[0].mark = Some(HunkMark::Accepted);
    answer_diff(&mut model, &asks, marked);
    assert_eq!(model.mark_of(0), Some(HunkMark::Accepted));
    assert_eq!(model.mark_of(1), None);
}

fn status(entries: &[(GitChange, GitChange)]) -> GitStatus {
    GitStatus {
        root: "C:\\w".to_owned(),
        branch: GitBranchState {
            head: Some("main".to_owned()),
            ..GitBranchState::default()
        },
        entries: entries
            .iter()
            .enumerate()
            .map(|(at, (index, worktree))| GitStatusEntry {
                path: format!("f{at}"),
                orig_path: None,
                index: *index,
                worktree: *worktree,
            })
            .collect(),
        truncated: false,
    }
}

fn git_tab(entries: &[(GitChange, GitChange)]) -> Changes {
    let mut model = Changes::new();
    let asks = model.show(Some(session()), Tab::Git);
    for ask in asks {
        let reply = match ask.op {
            PanelOp::GitStatus(_) => PanelReply::GitStatus(Box::new(status(entries))),
            PanelOp::GitBranches(_) => PanelReply::GitBranches(Box::new(GitBranches {
                branches: vec![
                    GitBranch {
                        name: "main".to_owned(),
                        oid: "1".to_owned(),
                        current: true,
                        upstream: None,
                    },
                    GitBranch {
                        name: "feature".to_owned(),
                        oid: "2".to_owned(),
                        current: false,
                        upstream: None,
                    },
                ],
                truncated: false,
            })),
            _ => continue,
        };
        model.on_answer(ask.request, Ok(reply));
    }
    model
}

#[test]
fn a_commit_needs_a_message_and_something_staged() {
    let mut model = git_tab(&[(GitChange::Unmodified, GitChange::Modified)]);
    assert_eq!(model.commit("  "), None);
    assert_eq!(model.notice(), Some(&Notice::EmptyMessage));
    assert_eq!(model.commit("feat: x"), None);
    assert_eq!(model.notice(), Some(&Notice::NothingStaged));
    let mut model = git_tab(&[(GitChange::Modified, GitChange::Unmodified)]);
    let ask = model.commit("feat: x").expect("the commit goes");
    let asks = model.on_answer(
        ask.request,
        Ok(PanelReply::GitCommitted("0123456789abcdef".to_owned())),
    );
    assert_eq!(
        model.notice(),
        Some(&Notice::Committed("01234567".to_owned()))
    );
    assert!(asks.iter().any(|a| matches!(a.op, PanelOp::GitStatus(_))));
}

#[test]
fn a_switch_refused_over_unsaved_changes_says_so() {
    let mut model = git_tab(&[(GitChange::Unmodified, GitChange::Modified)]);
    assert!(model.dirty());
    assert_eq!(model.branch_cursor(), 0, "the current branch first");
    // The current branch is no switch.
    assert_eq!(model.switch_branch(), None);
    model.step_branch(true);
    let ask = model.switch_branch().expect("the switch goes");
    model.on_answer(
        ask.request,
        Ok(PanelReply::GitRefused {
            refusal: GitRefusal::GitFailed,
            detail: "would be overwritten".to_owned(),
        }),
    );
    assert_eq!(
        model.notice(),
        Some(&Notice::SwitchDirty("would be overwritten".to_owned()))
    );
    // During the agent's turn the engine answers `conflict`.
    let ask = model.switch_branch().expect("the switch goes");
    model.on_answer(ask.request, Err(ActionError::Busy));
    assert_eq!(model.notice(), Some(&Notice::AgentWorking));
}

#[test]
fn a_clean_working_tree_is_not_dirty() {
    let model = git_tab(&[(GitChange::Untracked, GitChange::Untracked)]);
    assert!(!model.dirty());
}

fn worktrees_with(session: &SessionId) -> Worktrees {
    let mut model = Worktrees::new();
    let ask = model.refresh().expect("the list is read");
    assert_eq!(model.refresh(), None, "one read at a time");
    model.on_answer(
        ask.request,
        Ok(PanelReply::Worktrees(Box::new(WorktreeList {
            worktrees: vec![WorktreeInfo {
                path: "C:\\data\\worktrees\\ab12\\repo".to_owned(),
                repo: "C:\\repo".to_owned(),
                branch: "navak/0123abcd-task".to_owned(),
                base: "f".repeat(40),
                created_at: 0,
                state: WorktreeState::Active,
                links: Vec::new(),
                copied: Vec::new(),
                sessions: vec![session.clone()],
            }],
        }))),
    );
    model
}

fn report(model: &mut Worktrees, pending: PendingWork) {
    let ask = model
        .start_removal(&session())
        .expect("the report is asked");
    match &ask.op {
        PanelOp::RemoveWorktree(remove) => assert!(remove.dry_run && !remove.force),
        other => panic!("{other:?}"),
    }
    model.on_answer(
        ask.request,
        Ok(PanelReply::WorktreeRemoval(Box::new(WorktreeRemoval {
            outcome: RemovalOutcome::Checked,
            pending: Some(pending),
            branch_kept: false,
            reason: None,
            stopped_sessions: Vec::new(),
        }))),
    );
}

#[test]
fn the_worktree_list_names_the_sessions_and_their_branch() {
    let model = worktrees_with(&session());
    assert_eq!(model.branch_of(&session()), Some("navak/0123abcd-task"));
    assert_eq!(model.sessions(), vec![session()]);
    assert_eq!(model.branch_of(&SessionId("other".to_owned())), None);
}

#[test]
fn a_clean_worktree_goes_with_one_press_and_without_force() {
    let mut model = worktrees_with(&session());
    report(&mut model, PendingWork::default());
    let Press::Send(ask) = model.press_remove(false, Instant::now()) else {
        panic!("a clean worktree goes at once");
    };
    match &ask.op {
        PanelOp::RemoveWorktree(remove) => assert!(!remove.dry_run && !remove.force),
        other => panic!("{other:?}"),
    }
    let next = model.on_answer(
        ask.request,
        Ok(PanelReply::WorktreeRemoval(Box::new(WorktreeRemoval {
            outcome: RemovalOutcome::Removed,
            pending: None,
            branch_kept: true,
            reason: None,
            stopped_sessions: vec![session()],
        }))),
    );
    assert!(matches!(
        model.removal(),
        Some(Removal::Done {
            outcome: RemovalOutcome::Removed,
            branch_kept: true,
            ..
        })
    ));
    assert!(next.is_some(), "the list is read again");
}

#[test]
fn force_takes_a_second_fresh_press_and_a_held_key_never_confirms() {
    let mut model = worktrees_with(&session());
    let pending = PendingWork {
        changed: vec!["src/a.rs".to_owned()],
        changed_total: 1,
        ..PendingWork::default()
    };
    report(&mut model, pending);
    assert!(model.removal().is_some_and(Removal::unclean));
    let now = Instant::now();
    assert_eq!(model.press_remove(false, now), Press::Armed);
    assert!(model.force_armed());
    assert_eq!(
        model.press_remove(true, now + Duration::from_millis(40)),
        Press::Nothing
    );
    model.focus_left();
    assert!(!model.force_armed());
    assert_eq!(model.press_remove(false, now), Press::Armed);
    let Press::Send(ask) = model.press_remove(false, now + Duration::from_secs(1)) else {
        panic!("the second press removes");
    };
    match &ask.op {
        PanelOp::RemoveWorktree(remove) => assert!(remove.force && !remove.dry_run),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_session_without_a_worktree_has_nothing_to_remove() {
    let mut model = worktrees_with(&SessionId("other".to_owned()));
    assert_eq!(model.start_removal(&session()), None);
}

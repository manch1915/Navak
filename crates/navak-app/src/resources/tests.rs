use navak_core::model::JobAccounting;

use super::*;
use crate::engine::MCP_PANEL_REQUESTS;
use crate::side_panel::cards::CARDS_REQUESTS;

const MB: u64 = 1024 * 1024;

fn process(pid: u32, parent: u32, memory_mb: u64, cpu_ms: u64) -> ProcessInfo {
    ProcessInfo {
        pid,
        parent_pid: parent,
        name: format!("p{pid}.exe"),
        working_set_bytes: memory_mb * MB * 2,
        private_bytes: memory_mb * MB,
        private_working_set_bytes: Some(memory_mb * MB),
        cpu_time_ms: Some(cpu_ms),
        created_at: Some(u64::from(pid) * 7),
    }
}

fn session(n: u32, memory_mb: u64, cpu_ms: u64) -> SessionResources {
    let root = 1_000 + n * 10;
    SessionResources {
        session_id: SessionId(format!("s{n:03}")),
        processes: vec![
            process(root, 1, memory_mb, cpu_ms),
            process(root + 1, root, 1, 0),
            process(root + 2, root + 1, 1, 0),
        ],
        job: Some(JobAccounting {
            cpu_time_ms: cpu_ms + 5,
            active_processes: 3,
            total_processes: 4,
        }),
    }
}

fn snapshot(sessions: Vec<SessionResources>, taken_at: i64) -> PanelReply {
    PanelReply::Resources(Box::new(ResourceSnapshot {
        engine: process(4, 1, 14, 100),
        sessions,
        mcp: vec![navak_ipc::McpServerResources {
            server: match ServerName::new("github") {
                Ok(name) => name,
                Err(error) => panic!("{error}"),
            },
            processes: vec![process(77, 4, 30, 10)],
        }],
        total: None,
        taken_at: Some(taken_at),
        took_us: Some(7_400),
        system_processes: Some(410),
    }))
}

/// A shown panel holding the answer to its first ask.
fn loaded(sessions: Vec<SessionResources>) -> ResourcesPanel {
    let mut panel = ResourcesPanel::new();
    let Some(ask) = panel.show(0) else {
        panic!("opening asks for a snapshot");
    };
    panel.on_answer(ask.request, Ok(snapshot(sessions, 0)), 10);
    panel
}

fn id(n: u32) -> SessionId {
    SessionId(format!("s{n:03}"))
}

#[test]
fn nothing_is_asked_while_closed_and_never_sooner_than_the_poll() {
    let mut panel = ResourcesPanel::new();
    assert_eq!(panel.tick(0), None);
    assert_eq!(panel.tick(100_000), None);
    assert_eq!(panel.polls(), 0);
    let Some(first) = panel.show(1_000) else {
        panic!("opening asks");
    };
    // Under way: no second ask, however long it takes.
    assert_eq!(panel.tick(9_000), None);
    panel.on_answer(
        first.request,
        Ok(snapshot(vec![session(1, 50, 0)], 1_000)),
        9_000,
    );
    assert!(panel.tick(9_000).is_some(), "due since 3 000");
    let polls = panel.polls();
    for now in (9_001..10_999).step_by(100) {
        assert_eq!(panel.tick(now), None);
    }
    assert_eq!(panel.polls(), polls);
    panel.hide();
    assert_eq!(panel.tick(60_000), None);
    assert!(panel.entries().is_empty(), "closed, the snapshot is let go");
}

#[test]
fn a_hundred_sessions_are_sorted_with_their_totals_and_the_tree() {
    let sessions: Vec<SessionResources> = (0..100)
        .map(|n| session(n, u64::from(n % 37) + 1, 0))
        .collect();
    let mut panel = loaded(sessions);
    // 100 sessions, one server, the engine.
    assert_eq!(panel.entries().len(), 102);
    let memories: Vec<u64> = panel.entries().iter().map(Entry::memory).collect();
    assert!(memories.windows(2).all(|pair| pair[0] >= pair[1]));
    // Three processes each, plus the server and the engine.
    assert_eq!(panel.total().processes, 302);
    assert_eq!(panel.lines().len(), 102, "closed groups show one line");
    panel.select(&Group::Session(id(5)));
    panel.toggle_expanded(None);
    assert_eq!(panel.lines().len(), 105);
    let entry = panel
        .entries()
        .iter()
        .find(|entry| entry.group == Group::Session(id(5)))
        .map(|entry| {
            entry
                .processes
                .iter()
                .map(|(_, depth)| *depth)
                .collect::<Vec<_>>()
        });
    assert_eq!(entry, Some(vec![0, 1, 2]));
    panel.set_sort(SortKey::Processes);
    assert_eq!(panel.entries()[0].totals.processes, 3);
    // The opened group keeps its processes under it after the sort.
    let at = panel.selected_line();
    let Some(at) = at else {
        panic!("the selection follows its group");
    };
    assert!(matches!(
        panel.lines()[at + 1],
        Line::Process { process: 0, .. }
    ));
}

#[test]
fn the_second_snapshot_gives_processor_shares_and_memory_changes() {
    let mut panel = loaded(vec![session(1, 50, 1_000), session(2, 80, 0)]);
    assert!(
        panel
            .entries()
            .iter()
            .all(|entry| entry.cpu_permille.is_none())
    );
    let Some(ask) = panel.tick(2_010) else {
        panic!("due");
    };
    // Session 1 used 1 s of processor in 2 s: half a core.
    panel.on_answer(
        ask.request,
        Ok(snapshot(
            vec![session(1, 60, 2_000), session(2, 80, 0)],
            2_000,
        )),
        2_020,
    );
    panel.set_sort(SortKey::Cpu);
    let first = &panel.entries()[0];
    assert_eq!(first.group, Group::Session(id(1)));
    assert_eq!(first.cpu_permille, Some(500));
    assert_eq!(first.memory_delta, Some(10 * MB as i64));
}

#[test]
fn a_process_line_shows_its_share_of_a_core_not_its_lifetime_seconds() {
    // The root has used 898 432 s of processor in its life: the line must
    // not read that out as its load.
    let busy = |cpu_ms: u64| SessionResources {
        session_id: id(1),
        processes: vec![process(1_010, 1, 50, cpu_ms), process(1_011, 1_010, 1, 0)],
        job: None,
    };
    let mut panel = loaded(vec![busy(898_432_000)]);
    let first = &panel.entries()[0];
    assert_eq!(
        first.process_permille,
        vec![None, None],
        "nothing to compare yet"
    );
    assert_eq!(view::cpu_text(first.process_permille[0]), "–");
    let Some(ask) = panel.tick(2_010) else {
        panic!("due");
    };
    // 250 ms more in 2 s: an eighth of a core.
    panel.on_answer(
        ask.request,
        Ok(snapshot(vec![busy(898_432_250)], 2_000)),
        2_020,
    );
    let Some(entry) = panel
        .entries()
        .iter()
        .find(|entry| entry.group == Group::Session(id(1)))
    else {
        panic!("the session is listed");
    };
    assert_eq!(entry.process_permille, vec![Some(125), Some(0)]);
    assert_eq!(view::cpu_text(entry.process_permille[0]), "12.5%");
    // A pid used again by a new process is not compared with the old one.
    let Some(ask) = panel.tick(4_020) else {
        panic!("due");
    };
    let mut reborn = busy(898_432_500);
    reborn.processes[1].created_at = Some(999_999);
    reborn.processes[1].cpu_time_ms = Some(5_000);
    panel.on_answer(ask.request, Ok(snapshot(vec![reborn], 4_000)), 4_030);
    let Some(entry) = panel
        .entries()
        .iter()
        .find(|entry| entry.group == Group::Session(id(1)))
    else {
        panic!("the session is listed");
    };
    assert_eq!(entry.process_permille, vec![Some(125), None]);
}

#[test]
fn a_snapshot_that_stops_coming_is_called_stale() {
    let mut panel = ResourcesPanel::new();
    assert_eq!(panel.freshness(0), Freshness::Loading);
    let Some(ask) = panel.show(0) else {
        panic!("opening asks");
    };
    panel.on_answer(ask.request, Ok(snapshot(Vec::new(), 0)), 100);
    assert_eq!(panel.freshness(100 + STALE_MS), Freshness::Fresh);
    assert_eq!(
        panel.freshness(100 + STALE_MS + 1_000),
        Freshness::Stale {
            age_secs: Some(7),
            error: None
        }
    );
    let Some(ask) = panel.tick(3_000) else {
        panic!("due");
    };
    panel.on_answer(ask.request, Err(ActionError::Unavailable), 3_100);
    assert!(matches!(
        panel.freshness(3_100),
        Freshness::Stale {
            error: Some(ActionError::Unavailable),
            ..
        }
    ));
}

#[test]
fn killing_takes_a_confirmation_and_goes_once() {
    let mut panel = loaded(vec![session(1, 50, 0)]);
    assert!(panel.ask_kill(&id(1)));
    assert_eq!(panel.confirming(), Some(&id(1)));
    panel.cancel_kill();
    assert_eq!(panel.confirm_kill(), None, "cancelled: nothing goes out");
    assert!(panel.ask_kill(&id(1)));
    let Some(kill) = panel.confirm_kill() else {
        panic!("confirmed: the kill goes out");
    };
    assert_eq!(kill.op, PanelOp::Kill(id(1)));
    assert_eq!(panel.running(&id(1)), Some(SessionAct::Kill));
    assert!(!panel.ask_kill(&id(1)), "not twice while under way");
    assert_eq!(panel.sleep(&id(1)), None);
    panel.on_answer(kill.request, Ok(PanelReply::Killed(KillOutcome::Killed)), 5);
    assert_eq!(panel.running(&id(1)), None);
    assert_eq!(
        panel.outcome(&id(1)),
        Some(ActOutcome::Killed(KillOutcome::Killed))
    );
}

#[test]
fn sleep_goes_at_once_and_a_session_without_processes_cannot_be_acted_on() {
    let mut panel = loaded(vec![session(1, 50, 0)]);
    assert!(!panel.ask_kill(&id(9)));
    let Some(sleep) = panel.sleep(&id(1)) else {
        panic!("sleep goes out");
    };
    assert_eq!(sleep.op, PanelOp::Sleep(id(1)));
    panel.on_answer(sleep.request, Err(ActionError::Busy), 1);
    assert_eq!(
        panel.outcome(&id(1)),
        Some(ActOutcome::Failed(SessionAct::Sleep, ActionError::Busy))
    );
    assert_eq!(
        panel.last_action(),
        Some((
            &id(1),
            Some(ActOutcome::Failed(SessionAct::Sleep, ActionError::Busy))
        ))
    );
}

#[test]
fn a_confirmation_for_a_session_that_went_away_is_dropped() {
    let mut panel = loaded(vec![session(1, 50, 0)]);
    assert!(panel.ask_kill(&id(1)));
    let Some(ask) = panel.tick(2_000) else {
        panic!("due");
    };
    panel.on_answer(ask.request, Ok(snapshot(Vec::new(), 2_000)), 2_001);
    assert_eq!(panel.confirming(), None);
    assert_eq!(panel.confirm_kill(), None);
}

#[test]
fn the_engine_is_judged_against_its_budget_and_requests_are_the_panels() {
    let panel = loaded(Vec::new());
    assert_eq!(panel.engine_over_budget(), Some(false));
    assert!(ResourcesPanel::owns(RequestId(RESOURCE_PANEL_REQUESTS + 1)));
    assert!(!ResourcesPanel::owns(RequestId(MCP_PANEL_REQUESTS + 1)));
    // The cards' reads have their own range above the panel's.
    assert!(!ResourcesPanel::owns(RequestId(CARDS_REQUESTS + 1)));
}

fn without(n: u32) -> Vec<SessionResources> {
    [1, 2]
        .into_iter()
        .filter(|m| *m != n)
        .map(|m| session(m, 50, 0))
        .collect()
}

#[test]
fn a_button_drawn_for_a_session_that_left_never_acts_on_the_next_one() {
    let mut panel = loaded(vec![session(1, 90, 0), session(2, 50, 0)]);
    panel.select(&Group::Session(id(1)));
    // The card of s001 is on screen; a snapshot removes it before the next paint.
    let ask = panel.tick(POLL_MS).expect("a snapshot is due");
    panel.on_answer(ask.request, Ok(snapshot(without(1), POLL_MS)), POLL_MS);
    assert_ne!(panel.selected(), Some(&Group::Session(id(1))));
    assert_eq!(
        panel.press_sleep(&id(1)).map(|ask| ask.op),
        None,
        "the sleep drawn for s001 reached another session"
    );
    assert!(
        !panel.press_kill(&id(1)),
        "the kill drawn for s001 asked to confirm another session"
    );
    assert_eq!(panel.confirming(), None);
}

#[test]
fn a_button_drawn_for_a_present_session_acts_on_it_whatever_is_highlighted() {
    let mut panel = loaded(vec![session(1, 90, 0), session(2, 50, 0)]);
    panel.select(&Group::Session(id(2)));
    assert!(panel.press_kill(&id(1)));
    assert_eq!(panel.confirming(), Some(&id(1)));
}

#[test]
fn the_kill_confirmation_goes_when_the_highlight_moves_to_another_group() {
    let mut panel = loaded(vec![session(1, 90, 0), session(2, 50, 0)]);
    panel.select(&Group::Session(id(1)));
    assert!(panel.ask_kill(&id(1)));
    panel.select(&Group::Session(id(2)));
    assert_eq!(
        panel.confirming(),
        None,
        "the confirmation outlived the highlight it was asked from"
    );
    assert_eq!(panel.confirm_kill(), None);
}

#[test]
fn session_titles_and_process_names_reach_labels_inert_and_bounded() {
    let s = &crate::i18n::Language::English.strings().panels;
    let title = format!("план\u{202E}gpj.exe\u{0}{}", "z".repeat(10_000));
    let heading = view::kill_title(s, &id(1), Some(&title));
    assert!(
        !heading.contains('\u{202E}') && !heading.contains('\u{0}'),
        "a control reached the confirmation: {heading:?}"
    );
    assert!(heading.contains("план"), "{heading}");
    assert!(heading.len() <= 1_000, "{} bytes", heading.len());
    assert_eq!(
        view::kill_title(s, &id(1), Some("Задача 日本")),
        s.kill_title.replace("{title}", "Задача 日本"),
        "ordinary text stays as it is"
    );
    let mut info = process(4242, 1, 1, 0);
    info.name = format!("node\u{202E}\u{2066}{}", "n".repeat(5_000));
    let line = view::process_line(&info);
    assert!(
        !line.contains('\u{202E}') && !line.contains('\u{2066}'),
        "{line:?}"
    );
    assert!(
        line.ends_with(" · 4242"),
        "the id is not the line's end: {line:?}"
    );
    assert!(line.len() <= 1_000, "{} bytes", line.len());
}

#[test]
fn outcomes_of_sessions_that_left_are_not_kept() {
    let mut panel = loaded(Vec::new());
    let mut now = 0;
    for n in 0..50 {
        now += POLL_MS;
        let ask = panel.tick(now).expect("a snapshot is due");
        panel.on_answer(ask.request, Ok(snapshot(vec![session(n, 10, 0)], now)), now);
        let sleep = panel.sleep(&id(n)).expect("the sleep");
        panel.on_answer(sleep.request, Ok(PanelReply::Done), now);
    }
    now += POLL_MS;
    let ask = panel.tick(now).expect("a snapshot is due");
    panel.on_answer(ask.request, Ok(snapshot(Vec::new(), now)), now);
    panel.hide();
    assert!(
        panel.outcomes.len() <= 1,
        "{} outcomes of sessions that are gone",
        panel.outcomes.len()
    );
    // The last one still says what came of it.
    assert_eq!(
        panel.last_action().and_then(|(_, outcome)| outcome),
        Some(ActOutcome::Slept)
    );
}

#[test]
fn the_engine_bar_fills_to_its_budget_and_says_when_it_is_over() {
    use super::view::engine_fill;
    assert_eq!(engine_fill(0, 40 * MB), (0., false));
    assert_eq!(engine_fill(20 * MB, 40 * MB), (0.5, false));
    assert_eq!(engine_fill(40 * MB, 40 * MB), (1., false));
    assert_eq!(engine_fill(60 * MB, 40 * MB), (1., true));
    assert_eq!(engine_fill(1, 0), (1., true));
}

#[test]
fn a_process_of_a_session_ends_after_a_confirmation_and_updates_follow_the_subscription() {
    let mut panel = loaded(vec![session(1, 50, 0)]);
    let subscribe = panel.subscribe().expect("a shown panel subscribes");
    assert_eq!(subscribe.op, PanelOp::ResourcesSubscribe(SUBSCRIBE_MS));
    panel.on_answer(subscribe.request, Ok(PanelReply::Done), 20);
    assert_eq!(panel.feed(), Feed::On);
    assert_eq!(panel.tick(60_000), None, "followed, nothing is polled");

    // Open the session's group and walk onto its second process.
    panel.select(&Group::Session(id(1)));
    panel.toggle_expanded(Some(true));
    panel.step(true);
    panel.step(true);
    assert_eq!(panel.selected_process().map(|p| p.pid), Some(1_011));
    assert!(panel.ask_kill_process());
    assert_eq!(
        panel.confirming_process().map(|t| (t.pid, t.name.as_str())),
        Some((1_011, "p1011.exe"))
    );
    let kill = panel
        .confirm_kill()
        .expect("confirmed, the process is ended");
    assert_eq!(
        kill.op,
        PanelOp::KillProcess {
            session: id(1),
            pid: 1_011,
            created_at: Some(1_011 * 7),
        }
    );
    panel.on_answer(
        kill.request,
        Ok(PanelReply::TailRefused {
            refusal: TailRefusal::Conflict,
            message: "pid reused".to_owned(),
        }),
        30,
    );
    assert_eq!(
        panel.process_outcome().map(|(_, o)| o.clone()),
        Some(ProcessOutcome::Conflict("pid reused".to_owned()))
    );
    let fresh = panel.refresh(30).expect("a snapshot right after");
    assert_eq!(fresh.op, PanelOp::Resources);

    // An update without the process drops its highlight.
    let PanelReply::Resources(mut snapshot) = snapshot(vec![session(1, 50, 0)], 40) else {
        panic!("a snapshot");
    };
    snapshot.sessions[0].processes.truncate(1);
    panel.on_update(*snapshot, 40);
    assert_eq!(panel.selected_process(), None);
    assert!(!panel.ask_kill_process(), "no process highlighted");

    // Closing lets the subscription go.
    let leave = panel.unsubscribe().expect("unsubscribed");
    assert_eq!(leave.op, PanelOp::ResourcesUnsubscribe);
    panel.hide();
}

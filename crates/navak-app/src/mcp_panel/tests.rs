use navak_core::mcp::{CallKind, CallOutcome, Policy, QueuedCall};
use navak_ipc::McpConfigView;

use super::*;

fn name(text: &str) -> ServerName {
    match ServerName::new(text) {
        Ok(name) => name,
        Err(error) => panic!("{error}"),
    }
}

fn server(text: &str, state: ServerState) -> ServerStatus {
    ServerStatus {
        name: name(text),
        state,
        policy: Policy::Parallel,
        pid: None,
        tool_count: Some(3),
        in_flight: 0,
        queued: 0,
        restarts: 0,
        last_error: None,
        last_used_at: None,
        catalog_cached: false,
        lease_holder: None,
        queue: Vec::new(),
        next_attempt_at: None,
        calls: Some(10),
        errors: Some(1),
        last_error_at: None,
        memory: None,
    }
}

fn status(servers: Vec<ServerStatus>) -> PanelReply {
    PanelReply::McpStatus(Box::new(McpStatus {
        address: None,
        servers,
        config_error: None,
        ..Default::default()
    }))
}

fn op_of(asks: &[PanelRequest]) -> Vec<&'static str> {
    asks.iter().map(|ask| ask.op.method()).collect()
}

/// A panel whose list holds `servers`, shown at time 0.
fn shown(servers: Vec<ServerStatus>) -> McpPanel {
    let mut panel = McpPanel::new();
    let asks = panel.show(0);
    assert_eq!(
        op_of(&asks),
        ["mcp.status", "mcp.profiles", "mcp.config", "mcp.sessions"]
    );
    panel.on_answer(asks[0].request, Ok(status(servers)), 0);
    panel.on_answer(
        asks[1].request,
        Ok(PanelReply::McpProfiles(Box::default())),
        0,
    );
    panel.on_answer(
        asks[2].request,
        Ok(PanelReply::McpConfig(Box::new(McpConfigView {
            fingerprint: "f1".to_owned(),
            ..McpConfigView::default()
        }))),
        0,
    );
    panel.on_answer(asks[3].request, Ok(PanelReply::McpSessions(Vec::new())), 0);
    assert!(panel.profiles().is_some());
    panel
}

#[test]
fn a_connection_reads_the_list_for_the_status_bar_even_with_the_panel_closed() {
    let mut panel = McpPanel::new();
    let asks = panel.on_connected();
    assert_eq!(op_of(&asks), ["mcp.status"]);
    assert_eq!(panel.summary(), None);
    panel.on_answer(
        asks[0].request,
        Ok(status(vec![
            server("a", ServerState::Running),
            server("b", ServerState::Stopped),
            server("c", ServerState::Backoff),
        ])),
        0,
    );
    assert_eq!(panel.summary(), Some((2, 3)));
    // Closed: no timer reads anything.
    assert_eq!(panel.tick(60_000), None);
}

#[test]
fn state_events_move_a_server_and_the_summary_with_it() {
    let mut panel = shown(vec![
        server("a", ServerState::Running),
        server("b", ServerState::Running),
    ]);
    assert_eq!(panel.summary(), Some((2, 2)));
    let fail = Event::McpServerState {
        server: name("b"),
        state: ServerState::Failed,
    };
    assert!(McpPanel::wants(&fail));
    assert_eq!(panel.on_event(&fail), None);
    assert_eq!(panel.summary(), Some((1, 2)));
    let back = Event::McpServerState {
        server: name("b"),
        state: ServerState::Running,
    };
    panel.on_event(&back);
    assert_eq!(panel.summary(), Some((2, 2)));
}

#[test]
fn a_back_off_event_reads_the_list_for_the_next_attempt_and_counts_down() {
    let mut panel = shown(vec![server("a", ServerState::Running)]);
    let ask = panel.on_event(&Event::McpServerState {
        server: name("a"),
        state: ServerState::Backoff,
    });
    let Some(ask) = ask else {
        panic!("the list is read for the next attempt");
    };
    let mut backing = server("a", ServerState::Backoff);
    backing.next_attempt_at = Some(10_500);
    panel.on_answer(ask.request, Ok(status(vec![backing])), 1_000);
    let row = &panel.servers()[0];
    assert_eq!(McpPanel::countdown(row, 1_000), Some(10));
    assert_eq!(McpPanel::countdown(row, 10_400), Some(1));
    assert_eq!(McpPanel::countdown(row, 11_000), Some(0));
    // Once the attempt is due the list is read before the refresh is.
    assert_eq!(panel.tick(4_000), None);
    assert!(panel.tick(10_600).is_some());
}

#[test]
fn queue_and_catalog_events_update_the_row() {
    let mut panel = shown(vec![server("browser", ServerState::Running)]);
    panel.on_event(&Event::McpServerQueue {
        server: name("browser"),
        holder: Some("session-1".to_owned()),
        queue: vec![
            QueuedCall {
                client: "s2".to_owned(),
                since: 5,
            },
            QueuedCall {
                client: "s3".to_owned(),
                since: 6,
            },
        ],
    });
    panel.on_event(&Event::McpServerCatalog {
        server: name("browser"),
        tool_count: 42,
    });
    let row = &panel.servers()[0];
    assert_eq!(row.status.queued, 2);
    assert_eq!(row.status.lease_holder.as_deref(), Some("session-1"));
    assert_eq!(row.status.tool_count, Some(42));
}

#[test]
fn an_event_of_an_unknown_server_reads_the_list_again() {
    let mut panel = shown(vec![server("a", ServerState::Running)]);
    let ask = panel.on_event(&Event::McpServerState {
        server: name("new"),
        state: ServerState::Starting,
    });
    assert_eq!(ask.map(|ask| ask.op), Some(PanelOp::McpStatus));
}

#[test]
fn a_restart_runs_once_and_reads_the_list_after_its_answer() {
    let mut panel = shown(vec![server("a", ServerState::Failed)]);
    let Some(restart) = panel.act(&name("a"), ServerAction::Restart, 100) else {
        panic!("a restart goes out");
    };
    assert_eq!(restart.op, PanelOp::McpRestart(name("a")));
    // A second press while it runs sends nothing.
    assert_eq!(panel.act(&name("a"), ServerAction::Restart, 200), None);
    assert_eq!(
        panel.can(&name("a"), ServerAction::Stop),
        Err(Blocked::Busy)
    );
    // Events meanwhile keep the row live; the action stays under way.
    panel.on_event(&Event::McpServerState {
        server: name("a"),
        state: ServerState::Starting,
    });
    assert!(panel.servers()[0].running.is_some());
    let asks = panel.on_answer(restart.request, Ok(PanelReply::Done), 90_000);
    assert_eq!(op_of(&asks), ["mcp.status"]);
    let row = &panel.servers()[0];
    assert_eq!(row.running, None);
    assert_eq!(row.outcome, Some(Outcome::Done(ServerAction::Restart)));
    // The new list keeps the outcome.
    panel.on_answer(
        asks[0].request,
        Ok(status(vec![server("a", ServerState::Running)])),
        90_001,
    );
    assert_eq!(
        panel.servers()[0].outcome,
        Some(Outcome::Done(ServerAction::Restart))
    );
}

#[test]
fn a_restart_cut_by_the_link_says_so_and_the_state_is_read_on_the_next_connection() {
    let mut panel = shown(vec![server("a", ServerState::Running)]);
    let Some(restart) = panel.act(&name("a"), ServerAction::Restart, 0) else {
        panic!("a restart goes out");
    };
    let reread = panel.on_answer(restart.request, Err(ActionError::Unknown), 10);
    assert_eq!(
        panel.servers()[0].outcome,
        Some(Outcome::Failed(ServerAction::Restart, ActionError::Unknown))
    );
    // The bridge answers the cut read the same way before it reconnects;
    // the list it had stays shown.
    assert_eq!(op_of(&reread), ["mcp.status"]);
    panel.on_answer(reread[0].request, Err(ActionError::Unknown), 11);
    assert_eq!(panel.list_state(), ListState::Ready);
    let asks = panel.on_connected();
    assert!(op_of(&asks).contains(&"mcp.status"));
}

#[test]
fn release_needs_an_exclusive_server_held_by_someone() {
    let mut exclusive = server("tg", ServerState::Running);
    exclusive.policy = Policy::Exclusive;
    let mut panel = shown(vec![exclusive, server("docs", ServerState::Stopped)]);
    assert_eq!(
        panel.can(&name("tg"), ServerAction::Release),
        Err(Blocked::NotHeld)
    );
    assert_eq!(
        panel.can(&name("docs"), ServerAction::Release),
        Err(Blocked::NotExclusive)
    );
    assert_eq!(
        panel.can(&name("docs"), ServerAction::Stop),
        Err(Blocked::AlreadyStopped)
    );
    panel.on_event(&Event::McpServerQueue {
        server: name("tg"),
        holder: Some("s1".to_owned()),
        queue: Vec::new(),
    });
    let Some(release) = panel.act(&name("tg"), ServerAction::Release, 0) else {
        panic!("a release goes out");
    };
    assert_eq!(
        release.op,
        PanelOp::McpRelease {
            server: name("tg"),
            client: "s1".to_owned()
        }
    );
    panel.on_answer(release.request, Ok(PanelReply::Released(false)), 1);
    assert_eq!(
        panel.row(&name("tg")).and_then(|r| r.outcome),
        Some(Outcome::NotHeld)
    );
}

#[test]
fn the_journal_opens_on_the_highlighted_server_and_a_late_one_is_dropped() {
    let mut panel = shown(vec![
        server("a", ServerState::Running),
        server("b", ServerState::Running),
    ]);
    assert_eq!(panel.selected(), Some(&name("a")));
    panel.step(true);
    assert_eq!(panel.selected(), Some(&name("b")));
    panel.step(true);
    assert_eq!(panel.selected(), Some(&name("b")), "stays at the end");
    let Some(read_b) = panel.toggle_expanded() else {
        panic!("the journal is read");
    };
    panel.step(false);
    let Some(read_a) = panel.toggle_expanded() else {
        panic!("the other journal is read");
    };
    // `b`'s answer comes after `a` was opened: it is not shown.
    let call = CallRecord {
        at: 1,
        server: name("b"),
        kind: CallKind::Tool,
        name: Some("search".to_owned()),
        client: None,
        queue_ms: 0,
        duration_ms: 5,
        outcome: CallOutcome::Ok,
        error: None,
    };
    panel.on_answer(
        read_b.request,
        Ok(PanelReply::McpCalls {
            server: name("b"),
            calls: vec![call.clone()],
        }),
        2,
    );
    assert!(panel.journal().calls.is_empty());
    let mut call_a = call;
    call_a.server = name("a");
    panel.on_answer(
        read_a.request,
        Ok(PanelReply::McpCalls {
            server: name("a"),
            calls: vec![call_a],
        }),
        3,
    );
    assert_eq!(panel.journal().calls.len(), 1);
    assert_eq!(panel.toggle_expanded(), None, "a second press closes it");
    assert_eq!(panel.expanded(), None);
}

#[test]
fn the_open_panel_refreshes_its_counters_and_never_doubles_a_read() {
    let mut panel = shown(vec![server("a", ServerState::Running)]);
    assert_eq!(panel.tick(REFRESH_MS - 1), None);
    let Some(refresh) = panel.tick(REFRESH_MS) else {
        panic!("the counters are read again");
    };
    // Meanwhile another reason to read: kept for after the one under way.
    assert_eq!(
        op_of(&panel.on_connected()),
        ["mcp.profiles", "mcp.config", "mcp.sessions"],
        "the profiles and the editor's reads only"
    );
    let asks = panel.on_answer(
        refresh.request,
        Ok(status(vec![server("a", ServerState::Running)])),
        REFRESH_MS + 1,
    );
    assert_eq!(op_of(&asks), ["mcp.status"]);
    panel.hide();
    assert_eq!(panel.tick(REFRESH_MS * 10), None);
}

#[test]
fn a_failed_first_read_shows_as_such_and_the_requests_are_the_panels() {
    let mut panel = McpPanel::new();
    let asks = panel.on_connected();
    assert!(asks.iter().all(|ask| McpPanel::owns(ask.request)));
    assert!(!crate::resources::ResourcesPanel::owns(asks[0].request));
    panel.on_answer(asks[0].request, Err(ActionError::Rejected), 0);
    assert_eq!(panel.list_state(), ListState::Failed(ActionError::Rejected));
    assert_eq!(panel.summary(), None);
}

#[test]
fn a_button_drawn_for_a_server_that_left_never_acts_on_the_next_one() {
    let mut panel = shown(vec![
        server("a", ServerState::Running),
        server("b", ServerState::Running),
    ]);
    panel.select(&name("a"));
    // The card of "a" is on screen; a read removes it before the next paint.
    let read = panel.tick(REFRESH_MS).expect("a read is due");
    panel.on_answer(
        read.request,
        Ok(status(vec![server("b", ServerState::Running)])),
        REFRESH_MS,
    );
    assert_eq!(panel.selected(), Some(&name("b")));
    for action in [ServerAction::Stop, ServerAction::Restart] {
        let pressed = panel.press(&name("a"), action, REFRESH_MS);
        assert_eq!(
            pressed.map(|ask| ask.op),
            None,
            "the button drawn for a reached another server"
        );
    }
}

fn busy(text: &str) -> ServerStatus {
    let mut status = server(text, ServerState::Running);
    status.in_flight = 2;
    status
}

#[test]
fn stopping_or_restarting_a_server_with_calls_under_way_waits_for_a_confirmation() {
    for action in [ServerAction::Stop, ServerAction::Restart] {
        let mut panel = shown(vec![busy("a")]);
        assert_eq!(
            panel.act(&name("a"), action, 0).map(|ask| ask.op),
            None,
            "{action:?} went out over the calls under way"
        );
        assert_eq!(panel.confirming(), Some((&name("a"), action)));
        let confirmed = panel.confirm_act(0).expect("the confirmed action");
        assert_eq!(
            confirmed.op,
            match action {
                ServerAction::Stop => PanelOp::McpStop(name("a")),
                _ => PanelOp::McpRestart(name("a")),
            }
        );
        assert_eq!(panel.confirming(), None);
    }
}

#[test]
fn an_idle_server_stops_at_once_and_a_cancelled_or_vanished_confirmation_sends_nothing() {
    let mut panel = shown(vec![server("idle", ServerState::Running), busy("a")]);
    assert!(panel.act(&name("idle"), ServerAction::Stop, 0).is_some());
    assert_eq!(panel.act(&name("a"), ServerAction::Stop, 0), None);
    panel.cancel_act();
    assert_eq!(panel.confirm_act(0), None);
    assert_eq!(panel.act(&name("a"), ServerAction::Restart, 0), None);
    let read = panel.tick(REFRESH_MS).expect("a read is due");
    panel.on_answer(read.request, Ok(status(Vec::new())), REFRESH_MS);
    assert_eq!(panel.confirming(), None, "the server left");
    assert_eq!(panel.confirm_act(REFRESH_MS), None);
}

#[test]
fn a_journal_answer_after_the_panel_closed_is_not_kept() {
    let mut panel = shown(vec![server("a", ServerState::Running)]);
    panel.select(&name("a"));
    let ask = panel.toggle_expanded().expect("the journal is read");
    panel.hide();
    let call = CallRecord {
        at: 1,
        server: name("a"),
        kind: CallKind::Tool,
        name: Some("search".to_owned()),
        client: None,
        queue_ms: 0,
        duration_ms: 5,
        outcome: CallOutcome::Ok,
        error: None,
    };
    panel.on_answer(
        ask.request,
        Ok(PanelReply::McpCalls {
            server: name("a"),
            calls: vec![call],
        }),
        0,
    );
    assert!(
        panel.journal().calls.is_empty(),
        "the closed panel holds the journal again"
    );
}

#[test]
fn engine_diagnostics_and_tool_names_reach_labels_inert_and_bounded() {
    let s = &crate::i18n::Language::English.strings().panels;
    let hostile = format!("spawn C:\\bin\u{202E}exe.txt\u{7} {}", "x".repeat(10_000));
    for line in [
        view::last_error_line(s, &hostile),
        view::config_error_line(s, &hostile),
    ] {
        assert!(
            !line.contains('\u{202E}') && !line.contains('\u{7}'),
            "a control reached the label: {line:?}"
        );
        assert!(line.len() <= 1_000, "{} bytes", line.len());
    }
    let ordinary = view::last_error_line(s, "ошибка 日本");
    assert!(ordinary.contains("ошибка 日本"), "{ordinary}");
    let call = CallRecord {
        at: 1,
        server: name("a"),
        kind: CallKind::Tool,
        name: Some(format!("search\u{2066}{}", "y".repeat(5_000))),
        client: None,
        queue_ms: 0,
        duration_ms: 5,
        outcome: CallOutcome::Ok,
        error: None,
    };
    let what = view::call_name(&call);
    assert!(!what.contains('\u{2066}'), "{what:?}");
    assert!(what.starts_with("search") && what.len() <= 1_000);
}

#[test]
fn every_server_state_has_its_own_mark_and_a_failure_turns_the_count_red() {
    use super::view::{StateMark, state_mark, summary_level};
    use crate::panel_frame::Tone;
    let states = [
        ServerState::Stopped,
        ServerState::Starting,
        ServerState::Running,
        ServerState::Backoff,
        ServerState::Failed,
    ];
    let marks: Vec<StateMark> = states.iter().map(|state| state_mark(*state)).collect();
    for (at, mark) in marks.iter().enumerate() {
        assert!(!marks[at + 1..].contains(mark), "{mark:?} is drawn twice");
    }
    let row = |text: &str, state: ServerState| ServerRow {
        status: server(text, state),
        running: None,
        outcome: None,
    };
    assert_eq!(
        summary_level(&[
            row("a", ServerState::Running),
            row("b", ServerState::Running)
        ]),
        None
    );
    assert_eq!(
        summary_level(&[
            row("a", ServerState::Running),
            row("b", ServerState::Backoff)
        ]),
        Some(Tone::Attention)
    );
    assert_eq!(
        summary_level(&[
            row("a", ServerState::Backoff),
            row("b", ServerState::Failed)
        ]),
        Some(Tone::Failure)
    );
}

fn sent_save(ask: &PanelRequest) -> &navak_ipc::McpServerSave {
    match &ask.op {
        PanelOp::McpServerSave { save, .. } => save,
        other => panic!("not a save: {other:?}"),
    }
}

#[test]
fn a_new_server_from_the_form_goes_with_its_secrets_and_the_file_it_was_made_against() {
    use edit::{DraftProblem, Form, ServerDraft};
    let mut panel = shown(Vec::new());
    let mut draft = panel.open_new_server();
    draft.name = "docs".to_owned();
    draft.command = "npx".to_owned();
    draft.args = "-y docs-server".to_owned();
    draft.env = "A=1, B = two".to_owned();
    draft.secret_names[0] = "TOKEN".to_owned();
    draft.secret_values[0] = "value-typed".to_owned();
    draft.secret_names[1] = "KEPT".to_owned();

    let bad = ServerDraft {
        env: "no-equals".to_owned(),
        ..draft.clone()
    };
    assert_eq!(panel.save_server(&bad), None);
    assert!(matches!(
        panel.form(),
        Some(Form::Server {
            problem: Some(DraftProblem::Env),
            ..
        })
    ));
    assert!(!format!("{draft:?}").contains("value-typed"));

    let Some(ask) = panel.save_server(&draft) else {
        panic!("the server is sent");
    };
    assert_eq!(ask.op.method(), "mcp.server.add");
    let save = sent_save(&ask);
    assert_eq!(save.base.as_deref(), Some("f1"));
    assert_eq!(save.secrets.len(), 1);
    assert_eq!(save.secrets[0].value.expose(), "value-typed");
    match &save.spec.transport {
        navak_core::mcp::Transport::Stdio {
            args,
            env,
            secret_env,
            ..
        } => {
            assert_eq!(args, &["-y", "docs-server"]);
            assert_eq!(env.get("B").map(String::as_str), Some("two"));
            assert_eq!(secret_env, &["TOKEN", "KEPT"]);
        }
        other => panic!("{other:?}"),
    }
    // A second save while one is under way is not sent.
    assert_eq!(panel.save_server(&draft), None);
}

#[test]
fn a_question_about_the_old_programs_secrets_is_answered_by_repeating_with_keep_secrets() {
    use edit::{Keep, McpRefusal};
    let mut panel = shown(Vec::new());
    let mut draft = panel.open_new_server();
    draft.name = "docs".to_owned();
    draft.command = "npx".to_owned();
    let Some(first) = panel.save_server(&draft) else {
        panic!("sent");
    };
    let asks = panel.on_answer(
        first.request,
        Ok(PanelReply::McpEditRefused {
            refusal: McpRefusal::ConfirmationRequired,
            message: "secret(s) TOKEN are stored for MCP server docs".to_owned(),
        }),
        1,
    );
    assert!(asks.is_empty());
    assert_eq!(
        panel.refused().and_then(edit::Refused::keeps),
        Some(Keep::Secrets)
    );
    let Some(again) = panel.keep(Keep::Secrets) else {
        panic!("repeated");
    };
    let save = sent_save(&again);
    assert!(save.keep_secrets && !save.keep_rules);
    assert!(panel.rewrite_note());
    let asks = panel.on_answer(again.request, Ok(PanelReply::McpApplied(Box::default())), 2);
    assert_eq!(panel.form(), None, "the form closes once saved");
    assert!(!panel.rewrite_note(), "the note is said once");
    assert!(op_of(&asks).contains(&"mcp.config"));
}

#[test]
fn held_servers_are_confirmed_against_the_file_shown_and_a_hand_edit_is_read_again() {
    use edit::McpRefusal;
    let mut panel = shown(Vec::new());
    let changed = panel.on_any_event(&Event::McpConfigChanged(Box::default()));
    assert_eq!(
        op_of(&changed),
        ["mcp.config", "mcp.sessions", "mcp.status", "mcp.profiles"]
    );
    panel.on_answer(
        changed[0].request,
        Ok(PanelReply::McpConfig(Box::new(McpConfigView {
            fingerprint: "f9".to_owned(),
            held: vec![navak_ipc::McpHeldServer {
                server: name("docs"),
                rules: vec!["docs-by-name".to_owned()],
                secrets: Vec::new(),
                old_program: Some("npx docs".to_owned()),
                new_program: Some("npx other".to_owned()),
            }],
            ..McpConfigView::default()
        }))),
        1,
    );
    let Some(confirm) = panel.confirm_held() else {
        panic!("confirmed");
    };
    assert_eq!(confirm.op, PanelOp::McpReload(Some("f9".to_owned())));
    let asks = panel.on_answer(
        confirm.request,
        Ok(PanelReply::McpEditRefused {
            refusal: McpRefusal::Changed,
            message: String::new(),
        }),
        2,
    );
    assert_eq!(op_of(&asks), ["mcp.config"], "the new file is shown");
}

#[test]
fn a_session_waiting_for_a_new_process_says_so_until_it_runs() {
    use navak_core::model::SessionId;
    let mut panel = shown(Vec::new());
    let id = SessionId("s1".to_owned());
    let view = |pending| {
        Event::McpSessionView(navak_ipc::McpSessionView {
            session_id: id.clone(),
            profile: "web".to_owned(),
            servers: Vec::new(),
            restart_pending: pending,
        })
    };
    assert!(McpPanel::wants(&view(true)));
    panel.on_any_event(&view(true));
    assert_eq!(
        panel.session_apply(&id),
        Some(navak_ipc::McpApply::NextTurn)
    );
    panel.on_any_event(&view(false));
    assert_eq!(panel.session_apply(&id), None);
    let Some(ask) = panel.use_profile(&id, "all") else {
        panic!("sent");
    };
    assert_eq!(ask.op.method(), "mcp.session.profile");
}

#[test]
fn import_from_claude_code_should_list_then_import_on_confirm_and_read_again() {
    let mut panel = shown(Vec::new());
    assert!(panel.can_open_import());
    let list = panel.import_list().unwrap();
    assert!(!panel.can_open_import());
    assert_eq!(
        list.op,
        PanelOp::McpImportClaude {
            preview_token: None
        }
    );
    // A second press while the list is read asks nothing.
    assert!(panel.import_list().is_none());
    // Nothing to confirm before the list came.
    assert!(panel.import_confirm().is_none());
    let summary = navak_ipc::McpImportSummary {
        dry_run: true,
        preview_token: Some("from-the-engine".into()),
        added: vec![name("fs")],
        ..navak_ipc::McpImportSummary::default()
    };
    let asks = panel.on_answer(
        list.request,
        Ok(PanelReply::McpImported(Box::new(summary.clone()))),
        1,
    );
    assert!(asks.is_empty());
    assert!(matches!(
        panel.claude_import(),
        import::ClaudeImport::Listed(_)
    ));

    let go = panel.import_confirm().unwrap();
    assert_eq!(
        go.op,
        PanelOp::McpImportClaude {
            preview_token: summary.preview_token.clone()
        }
    );
    // Closing while it runs keeps waiting for the answer.
    panel.import_close();
    assert!(matches!(
        panel.claude_import(),
        import::ClaudeImport::Importing(..)
    ));
    let done = navak_ipc::McpImportSummary {
        dry_run: false,
        preview_token: None,
        ..summary
    };
    let asks = panel.on_answer(go.request, Ok(PanelReply::McpImported(Box::new(done))), 2);
    assert!(matches!(
        panel.claude_import(),
        import::ClaudeImport::Done(_)
    ));
    let ops = op_of(&asks);
    assert!(
        ops.contains(&"mcp.status") && ops.contains(&"mcp.profiles") && ops.contains(&"mcp.config"),
        "{ops:?}"
    );
    panel.import_close();
    assert_eq!(panel.claude_import(), &import::ClaudeImport::Idle);
    assert!(panel.can_open_import());
    panel.hide();
    assert!(!panel.can_open_import());
}

#[test]
fn an_import_with_nothing_new_or_a_refusal_should_not_import() {
    let mut panel = shown(Vec::new());
    let list = panel.import_list().unwrap();
    let empty = navak_ipc::McpImportSummary {
        dry_run: true,
        preview_token: Some("empty-preview".into()),
        ..Default::default()
    };
    panel.on_answer(
        list.request,
        Ok(PanelReply::McpImported(Box::new(empty))),
        1,
    );
    assert!(panel.import_confirm().is_none(), "nothing new to import");
    let list = panel.import_list().unwrap();
    let unbound = navak_ipc::McpImportSummary {
        dry_run: true,
        added: vec![name("fs")],
        ..Default::default()
    };
    panel.on_answer(
        list.request,
        Ok(PanelReply::McpImported(Box::new(unbound))),
        2,
    );
    assert!(
        panel.import_confirm().is_none(),
        "no unbound apply from the window"
    );
    let list = panel.import_list().unwrap();
    panel.on_answer(
        list.request,
        Ok(PanelReply::McpEditRefused {
            refusal: edit::McpRefusal::Unsupported,
            message: String::new(),
        }),
        2,
    );
    assert_eq!(
        panel.claude_import(),
        &import::ClaudeImport::Failed(import::ImportFailure::Unsupported)
    );
}

#[test]
fn import_lines_should_name_type_profiles_and_renames() {
    let line = import::server_line(
        &import::IMPORT_EN,
        &navak_ipc::McpImportedServer {
            name: name("fs-claude"),
            source_name: "fs".into(),
            origin: "~/.claude.json".into(),
            transport: "stdio".into(),
            profiles: vec!["all".into()],
            action: navak_ipc::McpImportAction::Renamed,
            secrets: vec!["FS_TOKEN".into()],
        },
    );
    assert_eq!(line, "fs · stdio → all, as fs-claude");
}

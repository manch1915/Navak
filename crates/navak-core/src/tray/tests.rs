use super::*;

fn sid(n: u32) -> SessionId {
    SessionId(format!("s{n}"))
}

fn rid(n: u32) -> RequestId {
    RequestId(format!("r{n}"))
}

fn session(n: u32, state: SessionState) -> TrayEvent {
    TrayEvent::Session {
        id: sid(n),
        state,
        title: format!("Session {n}"),
    }
}

fn ask(request: u32, session: u32) -> TrayEvent {
    TrayEvent::RequestOpened {
        id: rid(request),
        session: sid(session),
    }
}

fn ready_with(events: Vec<TrayEvent>) -> Vec<TrayEvent> {
    let mut all = vec![TrayEvent::EngineReady];
    all.extend(events);
    all
}

/// The transition table: each row is a sequence of events after the engine
/// is ready, and the state it must end in.
#[test]
fn transition_table() {
    use SessionState::*;
    let rows: Vec<(&str, Vec<TrayEvent>, TrayState)> = vec![
        ("no sessions", vec![], TrayState::Idle),
        (
            "asleep and idle sessions",
            vec![session(1, Asleep), session(2, Idle)],
            TrayState::Idle,
        ),
        (
            "one waking",
            vec![session(1, Waking)],
            TrayState::Working { sessions: 1 },
        ),
        (
            "active and waking",
            vec![session(1, Active), session(2, Waking), session(3, Idle)],
            TrayState::Working { sessions: 2 },
        ),
        (
            "turn ends",
            vec![session(1, Active), session(1, Idle)],
            TrayState::Idle,
        ),
        (
            "one failed",
            vec![session(1, Failed)],
            TrayState::Error { sessions: 1 },
        ),
        (
            "failure outranks work",
            vec![session(1, Active), session(2, Failed)],
            TrayState::Error { sessions: 1 },
        ),
        (
            "failed session recovers",
            vec![session(1, Failed), session(1, Waking)],
            TrayState::Working { sessions: 1 },
        ),
        (
            "failed session deleted",
            vec![session(1, Failed), TrayEvent::SessionRemoved(sid(1))],
            TrayState::Idle,
        ),
        (
            "engine failure",
            vec![TrayEvent::EngineFailed("store".into())],
            TrayState::Error { sessions: 0 },
        ),
        (
            "question",
            vec![session(1, Active), ask(1, 1)],
            TrayState::Waiting { sessions: 1 },
        ),
        (
            "question outranks failure",
            vec![session(1, Active), session(2, Failed), ask(1, 1)],
            TrayState::Waiting { sessions: 1 },
        ),
        (
            "two questions in one session count once",
            vec![session(1, Active), ask(1, 1), ask(2, 1)],
            TrayState::Waiting { sessions: 1 },
        ),
        (
            "questions in two sessions",
            vec![session(1, Active), session(2, Active), ask(1, 1), ask(2, 2)],
            TrayState::Waiting { sessions: 2 },
        ),
        (
            "answered",
            vec![
                session(1, Active),
                ask(1, 1),
                TrayEvent::RequestClosed(rid(1)),
            ],
            TrayState::Working { sessions: 1 },
        ),
        (
            "one of two answered",
            vec![
                session(1, Active),
                ask(1, 1),
                ask(2, 1),
                TrayEvent::RequestClosed(rid(1)),
            ],
            TrayState::Waiting { sessions: 1 },
        ),
        (
            "session deleted with its question",
            vec![
                session(1, Active),
                ask(1, 1),
                TrayEvent::SessionRemoved(sid(1)),
            ],
            TrayState::Idle,
        ),
        (
            "closing an unknown request changes nothing",
            vec![session(1, Active), TrayEvent::RequestClosed(rid(9))],
            TrayState::Working { sessions: 1 },
        ),
        (
            "question before its session row",
            vec![ask(1, 7)],
            TrayState::Waiting { sessions: 1 },
        ),
    ];
    for (name, events, want) in rows {
        assert_eq!(state_after(ready_with(events)), want, "{name}");
    }
}

#[test]
fn the_engine_starts_in_starting_and_hides_everything_else() {
    assert_eq!(TrayModel::new().state(), TrayState::Starting);
    assert_eq!(
        state_after([session(1, SessionState::Active), ask(1, 1)]),
        TrayState::Starting
    );
}

#[test]
fn a_restart_forgets_the_old_picture() {
    let mut model = TrayModel::new();
    for event in ready_with(vec![session(1, SessionState::Failed), ask(1, 1)]) {
        model.apply(event);
    }
    assert_eq!(model.state(), TrayState::Waiting { sessions: 1 });
    model.apply(TrayEvent::EngineStarting);
    assert_eq!(model.state(), TrayState::Starting);
    model.apply(TrayEvent::EngineReady);
    assert_eq!(model.state(), TrayState::Idle);
}

#[test]
fn ready_clears_an_engine_failure() {
    let mut model = TrayModel::new();
    model.apply(TrayEvent::EngineReady);
    model.apply(TrayEvent::EngineFailed("listener".into()));
    assert_eq!(model.engine_error(), Some("listener"));
    model.apply(TrayEvent::EngineReady);
    assert_eq!(model.engine_error(), None);
    assert_eq!(model.state(), TrayState::Idle);
}

#[test]
fn the_counter_is_a_digit_up_to_nine_then_nine_plus() {
    assert_eq!(Badge::for_count(0), None);
    assert_eq!(Badge::for_count(1), Some(Badge::Digit(1)));
    assert_eq!(Badge::for_count(9), Some(Badge::Digit(9)));
    assert_eq!(Badge::for_count(10), Some(Badge::NinePlus));
    assert_eq!(Badge::for_count(u32::MAX), Some(Badge::NinePlus));
    assert_eq!(Badge::Digit(9).label(), "9");
    assert_eq!(Badge::NinePlus.label(), "9+");
}

#[test]
fn nine_and_ten_waiting_sessions_pick_different_icons() {
    let waiting = |n: u32| {
        let mut events = Vec::new();
        for i in 0..n {
            events.push(session(i, SessionState::Active));
            events.push(ask(i, i));
        }
        state_after(ready_with(events))
    };
    assert_eq!(waiting(9), TrayState::Waiting { sessions: 9 });
    assert_eq!(waiting(9).icon().badge, Some(Badge::Digit(9)));
    assert_eq!(waiting(10).icon().badge, Some(Badge::NinePlus));
    assert_eq!(waiting(12).icon().badge, Some(Badge::NinePlus));
}

#[test]
fn every_state_maps_to_an_icon_in_the_set() {
    let states = [
        TrayState::Starting,
        TrayState::Idle,
        TrayState::Working { sessions: 3 },
        TrayState::Error { sessions: 0 },
        TrayState::Error { sessions: 2 },
        TrayState::Waiting { sessions: 1 },
        TrayState::Waiting { sessions: 9 },
        TrayState::Waiting { sessions: 10 },
        TrayState::Waiting { sessions: 1000 },
    ];
    let set: Vec<IconSpec> = IconSpec::all().collect();
    for state in states {
        assert!(set.contains(&state.icon()), "{state:?}");
    }
    assert_eq!(TrayState::Idle.icon().badge, None);
    assert_eq!(TrayState::Error { sessions: 4 }.icon().badge, None);
}

#[test]
fn tooltips_name_the_state_and_count() {
    let en = |state: TrayState| state.tooltip(&EN);
    assert_eq!(en(TrayState::Idle), "Navak — idle");
    assert_eq!(en(TrayState::Starting), "Navak — starting");
    assert_eq!(
        en(TrayState::Working { sessions: 1 }),
        "Navak — 1 session working"
    );
    assert_eq!(
        en(TrayState::Waiting { sessions: 12 }),
        "Navak — 12 sessions wait for you"
    );
    assert_eq!(
        en(TrayState::Error { sessions: 2 }),
        "Navak — 2 sessions failed"
    );
    assert_eq!(
        en(TrayState::Error { sessions: 0 }),
        "Navak — the engine reported an error"
    );
    assert_eq!(
        TrayState::Waiting { sessions: 3 }.tooltip(&RU),
        "Navak — ждут тебя: 3"
    );
    // Windows cuts tooltips at 127 characters.
    for strings in [&EN, &RU] {
        let longest = TrayState::Waiting { sessions: u32::MAX }.tooltip(strings);
        assert!(longest.chars().count() < 128, "{longest}");
    }
}

fn labels(items: &[MenuItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            MenuItem::Action { label, .. } => label.clone(),
            MenuItem::Separator => "--".to_owned(),
        })
        .collect()
}

#[test]
fn the_menu_without_waiting_sessions() {
    let mut model = TrayModel::new();
    model.apply(TrayEvent::EngineReady);
    let items = model.menu(
        &EN,
        MenuChecks {
            autostart: Some(true),
            icon: true,
        },
    );
    assert_eq!(
        labels(&items),
        [
            "Open Navak",
            "--",
            "New session",
            "--",
            "Start at sign-in",
            "Show icon",
            "--",
            "Quit"
        ]
    );
    assert!(items.contains(&MenuItem::Action {
        label: "Start at sign-in".into(),
        action: MenuAction::ToggleAutostart,
        checked: Some(true),
    }));
    assert!(matches!(
        items.last(),
        Some(MenuItem::Action {
            action: MenuAction::Quit,
            checked: None,
            ..
        })
    ));
}

#[test]
fn title_is_known_only_for_sessions_the_model_heard_of() {
    let mut model = TrayModel::new();
    model.apply(session(1, SessionState::Active));
    model.apply(ask(1, 2));

    assert_eq!(
        (model.title(&sid(1)), model.title(&sid(2))),
        (Some("Session 1"), None)
    );
}

#[test]
fn the_menu_leaves_autostart_out_when_it_cannot_be_changed() {
    let mut model = TrayModel::new();
    model.apply(TrayEvent::EngineReady);
    let items = model.menu(
        &EN,
        MenuChecks {
            autostart: None,
            icon: true,
        },
    );
    assert_eq!(
        labels(&items),
        [
            "Open Navak",
            "--",
            "New session",
            "--",
            "Show icon",
            "--",
            "Quit"
        ]
    );
}

#[test]
fn the_menu_lists_five_waiting_sessions_in_arrival_order_then_more() {
    let mut events = Vec::new();
    // Session ids sort differently from arrival order on purpose.
    for n in [7, 3, 9, 1, 5, 2, 8] {
        events.push(session(n, SessionState::Active));
    }
    for n in [7, 3, 9, 1, 5, 2, 8] {
        events.push(ask(n, n));
    }
    let mut model = TrayModel::new();
    for event in ready_with(events) {
        model.apply(event);
    }
    let items = model.menu(&EN, MenuChecks::default());
    let names = labels(&items);
    assert_eq!(
        names[..8],
        [
            "Open Navak",
            "--",
            "Session 7",
            "Session 3",
            "Session 9",
            "Session 1",
            "Session 5",
            "2 more waiting…"
        ]
    );
    assert!(items.contains(&MenuItem::Action {
        label: "Session 7".into(),
        action: MenuAction::OpenSession(sid(7)),
        checked: None,
    }));
}

#[test]
fn an_untitled_waiting_session_gets_a_placeholder() {
    let mut model = TrayModel::new();
    model.apply(TrayEvent::EngineReady);
    model.apply(TrayEvent::Session {
        id: sid(1),
        state: SessionState::Active,
        title: "  ".into(),
    });
    model.apply(ask(1, 1));
    assert!(
        labels(&model.menu(&RU, MenuChecks::default())).contains(&"Сессия без названия".to_owned())
    );
}

#[test]
fn a_title_change_keeps_the_menu_position() {
    let mut model = TrayModel::new();
    for event in ready_with(vec![
        session(1, SessionState::Active),
        session(2, SessionState::Active),
        ask(1, 1),
        ask(2, 2),
    ]) {
        model.apply(event);
    }
    model.apply(TrayEvent::Session {
        id: sid(1),
        state: SessionState::Active,
        title: "Renamed".into(),
    });
    let waiting = model.waiting_sessions();
    assert_eq!(waiting[0], (sid(1), "Renamed".to_owned()));
    assert_eq!(waiting[1].0, sid(2));
}

#[test]
fn sessions_back_at_rest_should_not_stay_in_the_model() {
    let mut model = TrayModel::new();
    model.apply(TrayEvent::EngineReady);
    for n in 0..500 {
        model.apply(session(n, SessionState::Waking));
        model.apply(session(n, SessionState::Active));
        model.apply(session(n, SessionState::Asleep));
    }
    // One at rest still waits for the user: it stays until it is answered.
    model.apply(session(900, SessionState::Active));
    model.apply(ask(1, 900));
    model.apply(session(900, SessionState::Idle));

    assert_eq!(model.sessions.len(), 1);
    assert_eq!(model.state(), TrayState::Waiting { sessions: 1 });
    model.apply(TrayEvent::RequestClosed(rid(1)));
    assert_eq!(model.sessions.len(), 0);
    assert_eq!(model.state(), TrayState::Idle);
}

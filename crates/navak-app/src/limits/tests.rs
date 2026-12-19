//! The limits' model and words, without a window.

use jiff::tz::{TimeZone, offset};
use navak_core::limits::{LimitSource, LimitState, LimitWindow, Rejection};
use navak_core::model::{AgentKind, Timestamp};
use navak_ipc::{AgentLimits, LimitWindowView, LimitsView};

use super::strings::{LIMITS_EN, LIMITS_RU};
use super::*;
use crate::engine::{ActionError, PanelOp, PanelReply};

/// 2026-12-05 10:00:00 UTC, 14:00 in Yerevan.
const NOW: Timestamp = 1_796_464_800_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;

fn yerevan() -> TimeZone {
    TimeZone::fixed(offset(4))
}

fn window(kind: LimitWindow, used: Option<f64>, resets_in: Option<i64>) -> LimitWindowView {
    LimitWindowView {
        window: kind,
        used,
        resets_at: resets_in.map(|ms| (NOW + ms) / 1000),
        source: LimitSource::StreamEvent,
        received_at: NOW,
        age_ms: 0,
        current: true,
        state: LimitState::Normal,
    }
}

fn account(agent: AgentKind, state: LimitState, windows: Vec<LimitWindowView>) -> AgentLimits {
    AgentLimits {
        provider: None,
        agent,
        profile: navak_ipc::LIMITS_PROFILE.to_owned(),
        state,
        queue_held: false,
        resume_at: None,
        windows,
        rejection: None,
    }
}

fn view(accounts: Vec<AgentLimits>) -> LimitsView {
    LimitsView {
        now: NOW,
        warn_percent: 80,
        pause_percent: 95,
        pause_queue: true,
        accounts,
    }
}

/// A board that read `accounts` at [`NOW`].
fn board_with(accounts: Vec<AgentLimits>) -> LimitsBoard {
    let mut board = LimitsBoard::new();
    let ask = board.on_connected(NOW).expect("a read on connecting");
    assert_eq!(ask.op, PanelOp::LimitsGet);
    let next = board.on_answer(
        ask.request,
        Ok(PanelReply::Limits(Box::new(Read(view(accounts))))),
        NOW,
    );
    assert!(next.is_none());
    board
}

#[test]
fn the_gauge_shows_the_tightest_current_window() {
    let board = board_with(vec![account(
        AgentKind::Claude,
        LimitState::Normal,
        vec![
            window(LimitWindow::FiveHour, Some(0.31), Some(2 * HOUR)),
            window(LimitWindow::Week, Some(0.64), Some(72 * HOUR)),
            // Fuller, but its window has already reset: it counts for nothing.
            LimitWindowView {
                current: false,
                ..window(LimitWindow::Other("opus".into()), Some(0.99), Some(-HOUR))
            },
        ],
    )]);
    let gauges = board.gauges(NOW);
    assert_eq!(gauges.len(), 1);
    assert_eq!(gauges[0].percent, Some(64));
    assert_eq!(gauges[0].tone, Tone::Normal);
}

#[test]
fn a_window_that_reset_since_the_answer_stops_counting() {
    let board = board_with(vec![account(
        AgentKind::Codex,
        LimitState::Normal,
        vec![
            window(LimitWindow::FiveHour, Some(0.9), Some(10 * MIN)),
            window(LimitWindow::Week, Some(0.2), Some(72 * HOUR)),
        ],
    )]);
    assert_eq!(board.gauges(NOW)[0].percent, Some(90));
    let later = NOW + 11 * MIN;
    assert_eq!(board.gauges(later)[0].percent, Some(20));
    let rows = board.rows(later);
    let five = &rows[0].windows[0];
    assert!(!five.current);
    assert_eq!(
        words::reset(&LIMITS_RU, five, later, &yerevan()),
        "окно уже сброшено, ждём свежих данных"
    );
}

#[test]
fn the_engine_state_sets_the_tone_and_a_held_queue_is_paused() {
    let mut warn = account(
        AgentKind::Claude,
        LimitState::Warning,
        vec![LimitWindowView {
            state: LimitState::Warning,
            ..window(LimitWindow::FiveHour, Some(0.85), Some(HOUR))
        }],
    );
    let board = board_with(vec![warn.clone()]);
    assert_eq!(board.gauges(NOW)[0].tone, Tone::Warning);
    assert_eq!(board.rows(NOW)[0].windows[0].tone, Tone::Warning);

    warn.state = LimitState::Paused;
    warn.queue_held = true;
    warn.resume_at = Some(NOW + 90 * MIN);
    let board = board_with(vec![warn]);
    let gauge = &board.gauges(NOW)[0];
    assert_eq!(gauge.tone, Tone::Paused);
    assert_eq!(
        words::gauge(&LIMITS_RU, gauge, NOW, &yerevan()),
        "Claude: пауза до 15:30"
    );
    assert_eq!(
        words::gauge(&LIMITS_EN, gauge, NOW, &yerevan()),
        "Claude paused until 15:30"
    );
}

#[test]
fn a_pause_the_engine_does_not_hold_says_so() {
    let row = board_with(vec![account(AgentKind::Codex, LimitState::Paused, vec![])]).rows(NOW);
    assert_eq!(row[0].tone, Tone::Paused);
    assert!(!row[0].queue_held);
    assert_eq!(
        words::state(&LIMITS_RU, &row[0]),
        "Лимит почти исчерпан; очередь не придерживается"
    );
    assert_eq!(words::resume(&LIMITS_RU, &row[0], NOW, &yerevan()), None);
}

#[test]
fn the_hold_of_a_queue_names_the_agent_and_the_local_time() {
    let mut held = account(AgentKind::Claude, LimitState::Paused, vec![]);
    held.queue_held = true;
    held.resume_at = Some(NOW + 2 * HOUR + 5 * MIN);
    let board = board_with(vec![held]);
    let hold = board.hold_for(AgentKind::Claude).expect("held");
    assert_eq!(board.hold_for(AgentKind::Codex), None);
    assert_eq!(
        words::hold(&LIMITS_RU, hold, NOW, &yerevan()),
        "Придержано до 16:05 — лимит подписки Claude"
    );
    // Past its end and only fresh data can end it: no time is promised.
    assert_eq!(
        words::hold(&LIMITS_EN, hold, NOW + 3 * HOUR, &yerevan()),
        "Held until fresh data shows room — Claude subscription limit"
    );
    let rows = board.rows(NOW);
    assert_eq!(
        words::resume(&LIMITS_RU, &rows[0], NOW, &yerevan()).as_deref(),
        Some("Очередь продолжится в 16:05, через 2 ч 5 мин")
    );
}

#[test]
fn local_time_names_another_day_and_spans_round_up() {
    let tz = yerevan();
    assert_eq!(words::clock(NOW, NOW, &tz), "14:00");
    assert_eq!(words::clock(NOW + 11 * HOUR, NOW, &tz), "06.12 01:00");
    assert_eq!(words::span(&LIMITS_RU, 30_000), "меньше минуты");
    assert_eq!(words::span(&LIMITS_RU, 61_000), "2 мин");
    assert_eq!(words::span(&LIMITS_RU, 80 * MIN), "1 ч 20 мин");
    assert_eq!(words::span(&LIMITS_EN, 50 * HOUR), "2 d 2 h");
}

#[test]
fn ages_grow_from_the_moment_the_value_arrived_and_go_stale() {
    let mut aged = window(LimitWindow::FiveHour, Some(0.1), Some(4 * HOUR));
    aged.age_ms = 5 * MIN;
    let board = board_with(vec![account(
        AgentKind::Claude,
        LimitState::Normal,
        vec![aged],
    )]);
    let row = &board.rows(NOW + 7 * MIN)[0];
    assert_eq!(row.age, Some(12 * MIN));
    assert_eq!(
        words::age(&LIMITS_RU, 12 * MIN + 30_000),
        "обновлено 12 мин назад"
    );
    assert_eq!(words::age(&LIMITS_EN, 20_000), "updated just now");
    assert!(!row.stale);
    let late = NOW + STALE_AFTER;
    assert!(board.rows(late)[0].stale);
    assert!(board.gauges(late)[0].stale);
}

#[test]
fn values_of_a_newer_engine_are_drawn_without_breaking() {
    let board = board_with(vec![account(
        AgentKind::Codex,
        LimitState::Normal,
        vec![
            window(LimitWindow::Other("seven_day_opus".into()), Some(1.7), None),
            window(
                LimitWindow::Other("60_minutes".into()),
                Some(f64::NAN),
                None,
            ),
        ],
    )]);
    let rows = board.rows(NOW);
    // Windows of unknown names come by name: `60_minutes` before `seven_day_opus`.
    let mut windows = rows[0].windows.clone();
    windows.reverse();
    assert_eq!(
        windows[0].used,
        Some(1.0),
        "more than a window is a whole one"
    );
    assert_eq!(windows[1].used, None, "not a number is no share");
    assert_eq!(
        words::window_name(&LIMITS_EN, &windows[0].window),
        "seven day opus"
    );
    assert_eq!(words::used(&LIMITS_RU, &windows[0]), "занято 100%");
    assert_eq!(words::used(&LIMITS_RU, &windows[1]), "Доля не сообщена");
    assert_eq!(
        words::reset(&LIMITS_RU, &windows[0], NOW, &yerevan()),
        "время сброса не сообщено"
    );
    assert_eq!(board.gauges(NOW)[0].percent, Some(100));
}

#[test]
fn an_older_engine_is_asked_once_per_connection() {
    let mut board = LimitsBoard::new();
    let ask = board.on_connected(NOW).expect("a read");
    assert!(
        board
            .on_answer(ask.request, Ok(PanelReply::LimitsUnsupported), NOW)
            .is_none()
    );
    assert_eq!(board.shown(), Shown::Unsupported);
    assert!(board.maybe_refresh(NOW + HOUR).is_none());
    assert!(board.open(NOW + HOUR).is_empty());
    assert!(board.gauges(NOW).is_empty());
    // A new connection may be another engine.
    assert!(board.on_connected(NOW + HOUR).is_some());
}

#[test]
fn a_failed_read_keeps_what_was_read_and_says_why() {
    let mut board = board_with(vec![account(AgentKind::Claude, LimitState::Normal, vec![])]);
    let ask = board.read(NOW).expect("a read");
    board.on_answer(ask.request, Err(ActionError::Unavailable), NOW);
    assert_eq!(board.shown(), Shown::Accounts);
    assert_eq!(
        board.problem(),
        Some(Problem::Failed(ActionError::Unavailable))
    );

    let mut empty = LimitsBoard::new();
    assert_eq!(empty.shown(), Shown::Loading);
    let ask = empty.on_connected(NOW).expect("a read");
    empty.on_answer(ask.request, Err(ActionError::Failed), NOW);
    assert_eq!(empty.shown(), Shown::Failed(ActionError::Failed));
}

#[test]
fn reads_are_not_doubled_and_changes_elsewhere_are_throttled() {
    let mut board = LimitsBoard::new();
    let first = board.on_connected(NOW).expect("a read");
    assert!(board.read(NOW).is_none(), "one read at a time");
    let again = board
        .on_answer(
            first.request,
            Ok(PanelReply::Limits(Box::new(Read(view(vec![]))))),
            NOW,
        )
        .expect("the read asked for meanwhile goes now");
    // A stale answer is not taken.
    assert!(
        board
            .on_answer(first.request, Err(ActionError::Failed), NOW)
            .is_none()
    );
    board.on_answer(
        again.request,
        Ok(PanelReply::Limits(Box::new(Read(view(vec![]))))),
        NOW,
    );
    assert_eq!(board.shown(), Shown::Empty);
    assert_eq!(
        board.silent_agents(),
        vec![AgentKind::Claude, AgentKind::Codex]
    );
    assert!(board.maybe_refresh(NOW + REREAD_EVERY - 1).is_none());
    assert!(board.maybe_refresh(NOW + REREAD_EVERY).is_some());
}

#[test]
fn with_the_engines_events_nothing_is_read_between_connections_but_opening() {
    let mut board = LimitsBoard::new();
    board.set_engine_events(true);
    let first = board.on_connected(NOW).expect("a read on connecting");
    board.on_answer(
        first.request,
        Ok(PanelReply::Limits(Box::new(Read(view(vec![]))))),
        NOW,
    );
    // A turn ended, a queue was held: `limits.changed` brings what changed.
    assert!(board.maybe_refresh(NOW + REREAD_EVERY).is_none());
    assert!(board.maybe_refresh(NOW + 10 * REREAD_EVERY).is_none());
    board.on_changed(
        account(AgentKind::Codex, LimitState::Paused, vec![]),
        NOW + REREAD_EVERY,
    );
    assert_eq!(board.rows(NOW + REREAD_EVERY).len(), 1);
    // The details still read fresh values when they open.
    let asks = board.open(NOW + REREAD_EVERY);
    let opened = asks
        .iter()
        .find(|ask| ask.op == PanelOp::LimitsGet)
        .expect("opening reads");
    board.on_answer(
        opened.request,
        Ok(PanelReply::Limits(Box::new(Read(view(vec![]))))),
        NOW + REREAD_EVERY,
    );

    // An older engine again: back to reading at most once a minute.
    board.set_engine_events(false);
    assert!(board.maybe_refresh(NOW + 3 * REREAD_EVERY).is_some());
}

#[test]
fn a_change_replaces_its_account_only() {
    let mut board = board_with(vec![
        account(AgentKind::Claude, LimitState::Normal, vec![]),
        account(AgentKind::Codex, LimitState::Normal, vec![]),
    ]);
    let mut held = account(AgentKind::Codex, LimitState::Paused, vec![]);
    held.queue_held = true;
    held.rejection = Some(Rejection {
        window: None,
        resets_at: None,
        source: LimitSource::MethodReply,
        received_at: NOW,
    });
    board.on_changed(held, NOW);
    let rows = board.rows(NOW);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].agent, AgentKind::Claude);
    assert_eq!(rows[0].tone, Tone::Normal);
    assert!(rows[1].refused && rows[1].queue_held);
    assert!(board.any_paused());
    assert_eq!(
        board.hold_for(AgentKind::Codex),
        Some(LimitHold {
            agent: AgentKind::Codex,
            resume_at: None
        })
    );
}

#[test]
fn every_state_has_words_in_both_languages() {
    for s in [&LIMITS_EN, &LIMITS_RU] {
        for text in [
            s.unsupported,
            s.empty,
            s.loading,
            s.failed,
            s.claude_note,
            s.stale,
            s.hold_unknown,
        ] {
            assert!(!text.is_empty());
        }
        assert!(s.failed.contains("{reason}"));
    }
    let strings = crate::i18n::Language::Russian.strings();
    assert!(words::failed(strings, ActionError::Unavailable).starts_with("Не удалось"));
}

#[test]
fn the_requests_stay_in_their_own_range() {
    let mut board = LimitsBoard::new();
    let ask = board.on_connected(NOW).expect("a read");
    assert!(LimitsBoard::owns(ask.request));
    assert!(!crate::history_search::HistorySearch::owns(ask.request));
    assert!(!LimitsBoard::owns(crate::engine::RequestId(
        crate::history_search::SEARCH_REQUESTS + 1
    )));
}

#[test]
fn opening_the_limits_joins_provider_names_to_their_own_reports() {
    let mut board = LimitsBoard::new();
    assert!(board.read_catalog().is_none());
    let asks = board.open(NOW);
    let [read, catalog] = asks.as_slice() else {
        panic!("expected limits and providers")
    };
    assert_eq!(
        (read.op.method(), catalog.op.method()),
        ("limits.get", "providers.list")
    );
    assert!(asks.iter().all(|ask| LimitsBoard::owns(ask.request)));
    let providers = serde_json::from_value(serde_json::json!({
        "default": "claude", "providers": [
            {"id":"claude","kind":"builtin","runtime":"claude","name":"Claude Code","state":{"status":"connected"}},
            {"id":"codex","kind":"builtin","runtime":"codex","name":"Codex","state":{"status":"not_installed"}},
            {"id":"p-office","kind":"custom","runtime":"claude","name":"Office","state":{"status":"connected"}},
            {"id":"p-home","kind":"custom","runtime":"claude","name":"Home","limits":"none","state":{"status":"signed_out"}}
        ]
    })).unwrap();
    board.on_answer(
        catalog.request,
        Ok(PanelReply::Providers(Box::new(providers))),
        NOW,
    );
    board.on_answer(
        read.request,
        Ok(PanelReply::Limits(Box::new(Read(view(vec![]))))),
        NOW,
    );
    assert_eq!(board.shown(), Shown::Accounts);
    assert!(
        board
            .provider_rows(&LIMITS_EN, NOW)
            .iter()
            .all(|p| p.limits.is_none())
    );

    let subscription = account(
        AgentKind::Claude,
        LimitState::Normal,
        vec![
            window(LimitWindow::FiveHour, Some(0.3), None),
            window(LimitWindow::Week, Some(0.7), None),
        ],
    );
    board.on_changed(subscription, NOW);
    let mut office = account(
        AgentKind::Claude,
        LimitState::Paused,
        vec![window(LimitWindow::FiveHour, Some(0.96), None)],
    );
    office.provider = Some(navak_ipc::LimitsProvider {
        provider: navak_core::provider::ProviderId::parse("p-office").unwrap(),
        data: navak_core::provider::LimitsData::Reported,
    });
    office.queue_held = true;
    board.on_changed(office, NOW);
    let rows = board.provider_rows(&LIMITS_RU, NOW);
    assert_eq!(
        rows.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["Claude Code", "Office", "Home"]
    );
    let subscription = rows[0].limits.as_ref().unwrap();
    assert_eq!(
        subscription
            .windows
            .iter()
            .map(|w| w.used)
            .collect::<Vec<_>>(),
        [Some(0.3), Some(0.7)]
    );
    assert!(!subscription.queue_held);
    let office = rows[1].limits.as_ref().unwrap();
    assert!(office.queue_held);
    assert_eq!(office.windows[0].used, Some(0.96));
    assert!(rows[2].limits.is_none());
    assert!(board.hold_for(AgentKind::Claude).is_none());
    assert_eq!(board.gauges(NOW).len(), 1);
    assert_eq!(board.gauges(NOW)[0].percent, Some(70));
    let custom = navak_core::provider::ProviderId::parse("p-office").unwrap();
    let missing = navak_core::provider::ProviderId::parse("p-home").unwrap();
    let own = board
        .session_row(AgentKind::Claude, Some(&custom), NOW)
        .unwrap();
    assert_eq!(own.windows[0].used, Some(0.96));
    assert!(
        board
            .session_row(AgentKind::Claude, Some(&missing), NOW)
            .is_none()
    );
    assert!(board.session_row(AgentKind::Codex, None, NOW).is_none());
    assert!(
        board
            .session_row(AgentKind::Codex, Some(&custom), NOW)
            .is_none()
    );
    board.close();
    assert!(board.read_catalog().is_none());
}

#[test]
fn an_engine_without_provider_catalog_keeps_its_subscription_profiles_separate() {
    let mut board = LimitsBoard::new();
    let asks = board.open(NOW);
    let [read, catalog] = asks.as_slice() else {
        panic!("expected limits and providers")
    };
    let default = account(
        AgentKind::Claude,
        LimitState::Normal,
        vec![window(LimitWindow::Week, Some(0.1), None)],
    );
    let mut work = default.clone();
    work.profile = "work".to_owned();
    board.on_answer(
        read.request,
        Ok(PanelReply::Limits(Box::new(Read(view(vec![
            default,
            work.clone(),
        ]))))),
        NOW,
    );
    board.on_answer(
        catalog.request,
        Ok(PanelReply::ProvidersRefused(
            crate::providers::ProviderRefusal::Unsupported,
        )),
        NOW,
    );
    work.windows[0].used = Some(0.88);
    work.state = LimitState::Paused;
    work.queue_held = true;
    board.on_changed(work, NOW);
    let rows = board.provider_rows(&LIMITS_EN, NOW);
    assert_eq!(
        (
            rows[0].name.as_str(),
            rows[0].limits.as_ref().unwrap().windows[0].used
        ),
        ("Claude", Some(0.1))
    );
    assert_eq!(
        (
            rows[1].name.as_str(),
            rows[1].limits.as_ref().unwrap().windows[0].used
        ),
        ("Claude · work", Some(0.88))
    );
    assert!(!board.catalog_failed);
    assert!(board.hold_for(AgentKind::Claude).is_none());
    assert_eq!(
        words::gauge(&LIMITS_EN, &board.gauges(NOW)[1], NOW, &yerevan()),
        "Claude · work paused"
    );
}

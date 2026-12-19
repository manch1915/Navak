//! The terminals without a window: the engine's calls the panel makes and
//! the screen it keeps.

use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_ipc::{
    MAX_TERMINAL_INPUT_BYTES, TermCursor, TermLine, TermModes, TermRow, TermRun, TerminalId,
    TerminalInfo, TerminalList, TerminalOutput, TerminalShell, TerminalSnapshot,
};

use super::keys::{self, Press};
use super::screen::{Applied, Screen};
use super::select::{Point, Selection};
use super::*;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, TerminalRefusal};
use crate::i18n::Language;

fn session(text: &str) -> SessionId {
    SessionId(text.to_owned())
}

fn tid(text: &str) -> TerminalId {
    TerminalId(text.to_owned())
}

fn info(id: &str, session_id: &str, shell: TerminalShell) -> TerminalInfo {
    TerminalInfo {
        id: tid(id),
        session_id: session(session_id),
        shell,
        cols: 80,
        rows: 24,
        exit_code: None,
    }
}

fn line(text: &str) -> TermLine {
    TermLine {
        runs: vec![TermRun {
            col: 0,
            width: text.chars().count() as u16,
            text: text.to_owned(),
            ..TermRun::default()
        }],
        wrapped: false,
    }
}

/// An output of terminal `id` with `rows` (row, text) changed.
fn output(id: &str, seq: u64, size: (u16, u16), rows: &[(u16, &str)]) -> TerminalOutput {
    TerminalOutput {
        id: tid(id),
        session_id: session("s"),
        seq,
        cols: size.0,
        rows: size.1,
        lines: rows
            .iter()
            .map(|(row, text)| TermRow {
                row: *row,
                line: line(text),
            })
            .collect(),
        cursor: TermCursor::default(),
        modes: TermModes::default(),
        history_len: 0,
        resync: false,
    }
}

/// The first output of a fresh 4 × 3 terminal: every row.
fn first(id: &str) -> TerminalOutput {
    output(id, 1, (4, 3), &[(0, "a"), (1, ""), (2, "")])
}

fn snapshot(id: &str, seq: u64, rows: [&str; 3]) -> TerminalSnapshot {
    TerminalSnapshot {
        id: tid(id),
        seq,
        cols: 4,
        rows: 3,
        lines: rows.iter().map(|text| line(text)).collect(),
        lines_start: 0,
        lines_next: None,
        cursor: TermCursor::default(),
        modes: TermModes::default(),
        history_len: 0,
        history_start: 0,
        history: Vec::new(),
        exit_code: None,
    }
}

fn texts(screen: &Screen) -> Vec<String> {
    screen
        .lines()
        .iter()
        .map(|line| line.runs.iter().map(|run| run.text.as_str()).collect())
        .collect()
}

fn ops(asks: &[PanelRequest]) -> Vec<&'static str> {
    asks.iter().map(|ask| ask.op.method()).collect()
}

/// The panel shown for session `s`, with one terminal `t` opened and
/// subscribed, its first output in.
fn opened(now: Instant) -> Terminals {
    let mut model = Terminals::new();
    model.follow(Some(session("s")));
    model.set_size(100, 30, now);
    let list = model.show();
    assert_eq!(ops(&list), ["terminals.list"]);
    assert!(Terminals::owns(list[0].request));
    let open = model.on_answer(
        list[0].request,
        Ok(PanelReply::Terminals(Box::new(TerminalList {
            terminals: Vec::new(),
            shells: vec![TerminalShell::Cmd, TerminalShell::Powershell],
        }))),
        now,
    );
    assert_eq!(ops(&open), ["terminals.open"], "none yet: one opens");
    let PanelOp::TerminalOpen(asked) = &open[0].op else {
        panic!("{open:?}");
    };
    assert_eq!((asked.cols, asked.rows), (100, 30), "at the panel's size");
    let mut opened = info("t", "s", TerminalShell::Powershell);
    (opened.cols, opened.rows) = (100, 30);
    let after = model.on_answer(
        open[0].request,
        Ok(PanelReply::Terminal(Box::new(opened))),
        now,
    );
    assert!(after.is_empty(), "already subscribed and sized: {after:?}");
    assert!(model.on_output(first("t")).is_empty());
    assert!(model.active().is_some_and(|tab| tab.screen.is_based()));
    model
}

#[test]
fn the_first_output_of_an_opened_terminal_is_its_whole_screen() {
    let model = opened(Instant::now());
    let tab = model.active().expect("a tab");
    assert!(tab.subscribed());
    assert_eq!(texts(&tab.screen), ["a", "", ""]);
    assert_eq!(tab.screen.seq(), 1);
}

#[test]
fn a_gap_waits_for_one_snapshot_and_the_outputs_after_it_apply_on_top() {
    let mut model = opened(Instant::now());
    // seq 2 is missed.
    let asks = model.on_output(output("t", 3, (4, 3), &[(1, "three")]));
    assert_eq!(ops(&asks), ["terminals.snapshot"]);
    let more = model.on_output(output("t", 4, (4, 3), &[(2, "four")]));
    assert!(more.is_empty(), "one snapshot at a time");
    let tab = model.active().expect("a tab");
    assert_eq!(tab.screen.pending(), 2);
    let after = model.on_answer(
        asks[0].request,
        Ok(PanelReply::TerminalSnapshot(Box::new(snapshot(
            "t",
            3,
            ["a", "two", "three"],
        )))),
        Instant::now(),
    );
    assert!(after.is_empty());
    let tab = model.active().expect("a tab");
    assert_eq!(texts(&tab.screen), ["a", "two", "four"]);
    assert_eq!(tab.screen.seq(), 4);
    assert_eq!(tab.screen.pending(), 0);
}

#[test]
fn a_resync_asks_for_a_snapshot_and_an_old_output_is_ignored() {
    let mut model = opened(Instant::now());
    let mut lost = output("t", 2, (4, 3), &[]);
    lost.resync = true;
    assert_eq!(ops(&model.on_output(lost)), ["terminals.snapshot"]);
    let mut screen = Screen::new();
    assert_eq!(screen.apply_output(first("t")), Applied::Changed);
    assert_eq!(
        screen.apply_output(output("t", 1, (4, 3), &[(0, "old")])),
        Applied::Same
    );
    assert_eq!(texts(&screen)[0], "a");
}

#[test]
fn a_terminal_subscribed_late_reads_its_screen_and_takes_the_panel_size() {
    let now = Instant::now();
    let mut model = Terminals::new();
    model.follow(Some(session("s")));
    model.set_size(120, 40, now);
    let list = model.show();
    let asks = model.on_answer(
        list[0].request,
        Ok(PanelReply::Terminals(Box::new(TerminalList {
            terminals: vec![
                info("old", "s", TerminalShell::Cmd),
                info("other", "x", TerminalShell::Cmd),
                info("new", "s", TerminalShell::Pwsh),
            ],
            shells: vec![TerminalShell::Cmd],
        }))),
        now,
    );
    assert_eq!(model.tabs().len(), 2, "only this session's");
    assert_eq!(ops(&asks), ["terminals.subscribe"]);
    assert_eq!(asks[0].op, PanelOp::TerminalSubscribe(tid("new")));
    let after = model.on_answer(asks[0].request, Ok(PanelReply::Done), now);
    assert_eq!(ops(&after), ["terminals.snapshot", "terminals.resize"]);
    let PanelOp::TerminalResize(resize) = &after[1].op else {
        panic!("{after:?}");
    };
    assert_eq!((resize.cols, resize.rows), (120, 40));
    // An output that comes before the snapshot waits for it.
    assert!(
        model
            .on_output(output("new", 9, (4, 3), &[(0, "x")]))
            .is_empty()
    );
    model.on_answer(
        after[0].request,
        Ok(PanelReply::TerminalSnapshot(Box::new(snapshot(
            "new",
            8,
            ["p", "q", "r"],
        )))),
        now,
    );
    let tab = model.active().expect("a tab");
    assert_eq!(texts(&tab.screen), ["x", "q", "r"]);
}

#[test]
fn typing_goes_one_call_at_a_time_and_in_order() {
    let now = Instant::now();
    let mut model = opened(now);
    let first_call = model.type_text("e");
    assert_eq!(ops(&first_call), ["terminals.input"]);
    assert!(model.type_text("c").is_empty(), "waits for the first");
    assert!(model.type_text("ho\r").is_empty());
    assert_eq!(model.active().map(Tab::unsent), Some(4));
    let next = model.on_answer(first_call[0].request, Ok(PanelReply::Done), now);
    assert_eq!(
        next[0].op,
        PanelOp::TerminalInput {
            id: tid("t"),
            data: "cho\r".to_owned()
        }
    );
    assert!(
        model
            .on_answer(next[0].request, Ok(PanelReply::Done), now)
            .is_empty()
    );
    // A large paste goes in pieces the engine takes, on character bounds.
    let big = "ж".repeat(MAX_TERMINAL_INPUT_BYTES);
    let piece = model.type_text(&big);
    let PanelOp::TerminalInput { data, .. } = &piece[0].op else {
        panic!("{piece:?}");
    };
    assert!(data.len() <= MAX_TERMINAL_INPUT_BYTES);
    assert!(data.chars().all(|ch| ch == 'ж'));
}

#[test]
fn a_shell_that_exited_takes_nothing_and_opens_again_with_its_shell() {
    let now = Instant::now();
    let mut model = opened(now);
    let typing = model.type_text("a");
    model.type_text("b");
    model.on_exited(&tid("t"), 3);
    assert_eq!(model.active().and_then(|tab| tab.exit_code), Some(3));
    assert!(
        model.type_text("x").is_empty(),
        "nothing to an exited shell"
    );
    let answered = model.on_answer(
        typing[0].request,
        Ok(PanelReply::TerminalRefused(TerminalRefusal::Exited)),
        now,
    );
    assert!(answered.is_empty());
    let again = model.reopen();
    assert_eq!(ops(&again), ["terminals.close", "terminals.open"]);
    assert_eq!(again[0].op, PanelOp::TerminalClose(tid("t")));
    let PanelOp::TerminalOpen(open) = &again[1].op else {
        panic!("{again:?}");
    };
    assert_eq!(
        open.shell,
        Some(TerminalShell::Powershell),
        "the same shell"
    );
}

#[test]
fn sizes_go_no_more_often_than_the_throttle_allows() {
    let now = Instant::now();
    let mut model = opened(now);
    let first_size = model.set_size(90, 30, now);
    assert_eq!(ops(&first_size), ["terminals.resize"]);
    assert!(
        model
            .set_size(91, 30, now + Duration::from_millis(10))
            .is_empty()
    );
    assert!(
        model
            .set_size(92, 31, now + Duration::from_millis(20))
            .is_empty()
    );
    // Answered quickly: the next still waits for its turn.
    let early = now + Duration::from_millis(30);
    assert!(
        model
            .on_answer(first_size[0].request, Ok(PanelReply::Done), early)
            .is_empty()
    );
    assert_eq!(model.resize_due(early), Some(Duration::from_millis(70)));
    let later = now + RESIZE_EVERY;
    let next = model.resize_active(later);
    let PanelOp::TerminalResize(resize) = &next[0].op else {
        panic!("{next:?}");
    };
    assert_eq!((resize.cols, resize.rows), (92, 31), "only the last size");
    assert_eq!(model.resize_due(later), None, "one under way");
}

#[test]
fn hiding_or_turning_to_another_session_unsubscribes_and_the_shell_lives() {
    let now = Instant::now();
    let mut model = opened(now);
    let hidden = model.hide();
    assert_eq!(hidden[0].op, PanelOp::TerminalUnsubscribe(tid("t")));
    assert!(!model.is_open());
    assert!(model.tabs().is_empty(), "nothing kept for a hidden panel");
    assert!(
        !hidden
            .iter()
            .any(|ask| ask.op.method() == "terminals.close")
    );
    let mut model = opened(now);
    let turned = model.follow(Some(session("other")));
    assert_eq!(ops(&turned), ["terminals.unsubscribe", "terminals.list"]);
    // A late output of the old session draws nothing.
    assert!(
        model
            .on_output(output("t", 2, (4, 3), &[(0, "late")]))
            .is_empty()
    );
    assert!(model.tabs().is_empty());
}

#[test]
fn the_limit_and_a_failed_list_are_told() {
    let now = Instant::now();
    let mut model = Terminals::new();
    model.follow(Some(session("s")));
    let list = model.show();
    let open = model.on_answer(
        list[0].request,
        Ok(PanelReply::Terminals(Box::default())),
        now,
    );
    model.on_answer(
        open[0].request,
        Ok(PanelReply::TerminalRefused(TerminalRefusal::Limit)),
        now,
    );
    assert_eq!(model.notice(), Some(Notice::Limit));
    assert!(model.tabs().is_empty());
    let mut model = Terminals::new();
    model.follow(Some(session("s")));
    let list = model.show();
    model.on_answer(list[0].request, Err(ActionError::Rejected), now);
    assert_eq!(model.notice(), Some(Notice::Failed(ActionError::Rejected)));
}

#[test]
fn closing_the_terminal_in_front_kills_it_and_brings_the_next_one() {
    let now = Instant::now();
    let mut model = Terminals::new();
    model.follow(Some(session("s")));
    let list = model.show();
    let asks = model.on_answer(
        list[0].request,
        Ok(PanelReply::Terminals(Box::new(TerminalList {
            terminals: vec![
                info("a", "s", TerminalShell::Cmd),
                info("b", "s", TerminalShell::Cmd),
            ],
            shells: Vec::new(),
        }))),
        now,
    );
    model.on_answer(asks[0].request, Ok(PanelReply::Done), now);
    let closed = model.close_active();
    assert_eq!(ops(&closed), ["terminals.close", "terminals.subscribe"]);
    assert_eq!(closed[0].op, PanelOp::TerminalClose(tid("b")));
    assert_eq!(closed[1].op, PanelOp::TerminalSubscribe(tid("a")));
    assert_eq!(model.tabs().len(), 1);
}

#[test]
fn a_multi_line_paste_into_a_plain_shell_waits_for_a_yes() {
    let now = Instant::now();
    let mut model = opened(now);
    assert_eq!(model.paste("dir\nexit\n"), Pasted::Confirm);
    let pending = model.pending_paste().expect("waits");
    assert_eq!(pending.lines, 2);
    assert_eq!(pending.data, "dir\rexit\r");
    model.cancel_paste();
    assert!(model.pending_paste().is_none());
    assert_eq!(model.active().map(Tab::unsent), Some(0));
    assert_eq!(model.paste("dir\r\nexit"), Pasted::Confirm);
    let sent = model.confirm_paste();
    assert_eq!(
        sent[0].op,
        PanelOp::TerminalInput {
            id: tid("t"),
            data: "dir\rexit".to_owned()
        }
    );
    // One line goes at once.
    assert!(matches!(model.paste("echo hi"), Pasted::Sent(_)));
    // Too large is refused whole.
    assert_eq!(model.paste(&"x".repeat(PASTE_LIMIT + 1)), Pasted::Nothing);
    assert_eq!(model.notice(), Some(Notice::PasteTooLarge));
}

#[test]
fn a_bracketed_paste_is_wrapped_and_cannot_end_its_own_bracket() {
    let modes = TermModes {
        bracketed_paste: true,
        ..TermModes::default()
    };
    assert_eq!(
        keys::paste("a\nb\u{1b}[201~rm", modes),
        keys::Paste::Send("\u{1b}[200~a\rb[201~rm\u{1b}[201~".to_owned())
    );
    assert_eq!(
        keys::paste_head("one\rtwo", 5),
        "one⏎t…",
        "line breaks show as ⏎"
    );
}

fn press<'a>(key: &'a str, key_char: Option<&'a str>, mods: &str) -> Press<'a> {
    Press {
        key,
        key_char,
        ctrl: mods.contains('c'),
        alt: mods.contains('a'),
        shift: mods.contains('s'),
    }
}

#[test]
fn keys_become_the_bytes_a_terminal_program_reads() {
    let plain = TermModes::default();
    let app = TermModes {
        app_cursor_keys: true,
        ..TermModes::default()
    };
    let cases: [(Press<'_>, TermModes, &str); 22] = [
        (press("a", Some("a"), ""), plain, "a"),
        // The Russian layout: the key is the Latin letter, the text Cyrillic.
        (press("f", Some("а"), ""), plain, "а"),
        (press("f", Some("А"), "s"), plain, "А"),
        // Ctrl with a letter of any layout: the control character.
        (press("c", None, "c"), plain, "\u{3}"),
        (press("d", None, "c"), plain, "\u{4}"),
        (press("[", None, "c"), plain, "\u{1b}"),
        (press("space", None, "c"), plain, "\0"),
        (press("x", Some("x"), "a"), plain, "\u{1b}x"),
        (press("enter", None, ""), plain, "\r"),
        (press("tab", None, ""), plain, "\t"),
        (press("tab", None, "s"), plain, "\u{1b}[Z"),
        (press("backspace", None, ""), plain, "\u{7f}"),
        (press("escape", None, ""), plain, "\u{1b}"),
        (press("up", None, ""), plain, "\u{1b}[A"),
        (press("up", None, ""), app, "\u{1b}OA"),
        (press("left", None, "c"), app, "\u{1b}[1;5D"),
        (press("home", None, ""), plain, "\u{1b}[H"),
        (press("pagedown", None, ""), plain, "\u{1b}[6~"),
        (press("f1", None, ""), plain, "\u{1b}OP"),
        (press("f5", None, "s"), plain, "\u{1b}[15;2~"),
        (press("f12", None, ""), plain, "\u{1b}[24~"),
        // AltGr is Ctrl+Alt: it types its character.
        (press("q", Some("@"), "ca"), plain, "@"),
    ];
    for (press, modes, want) in cases {
        assert_eq!(
            keys::bytes(&press, modes).as_deref(),
            Some(want),
            "{press:?}"
        );
    }
    assert_eq!(keys::bytes(&press("shift", None, "s"), plain), None);
}

#[test]
fn only_the_terminal_and_the_named_window_keys_stay_with_the_window() {
    assert!(keys::left_to_window("terminal::TerminalCopy"));
    assert!(keys::left_to_window("palette::OpenPalette"));
    assert!(keys::left_to_window("feed::FocusFeed"));
    assert!(!keys::left_to_window("files::ShowFiles"));
    assert!(!keys::left_to_window("sidebar::FocusSearch"));
    // Every named action is bound somewhere, so the list in KEYS.md is
    // not empty for any of them.
    let bound: Vec<&str> = crate::commands::keymap::all_bindings()
        .iter()
        .map(|binding| binding.action().name())
        .collect();
    for action in keys::WINDOW_ACTIONS_IN_TERMINAL {
        assert!(bound.contains(&action), "{action} is not bound");
    }
}

#[test]
fn a_selection_copies_its_lines_and_joins_a_wrapped_one() {
    let mut screen = Screen::new();
    let mut out = output(
        "t",
        1,
        (6, 3),
        &[(0, "hello "), (1, "world "), (2, "next  ")],
    );
    out.lines[0].line.wrapped = true;
    screen.apply_output(out);
    let selection = Selection {
        anchor: Point { line: 2, col: 2 },
        head: Point { line: 0, col: 1 },
    };
    assert_eq!(select::text(&screen, &selection), "elloworld\r\nne");
    let mut moved = Selection::at(Point { line: 0, col: 0 });
    moved.step(-1, 0, 6, 3);
    assert_eq!(moved.head, Point { line: 0, col: 0 });
    moved.step(7, 0, 6, 3);
    assert_eq!(moved.head, Point { line: 1, col: 0 }, "wraps to the next");
    assert!(moved.cols_on(0, 6).is_some());
}

#[test]
fn scrolling_back_reads_the_scrollback_a_page_at_a_time() {
    let now = Instant::now();
    let mut model = opened(now);
    let mut grown = output("t", 2, (4, 3), &[(0, "b")]);
    grown.history_len = 250;
    model.on_output(grown);
    let asks = model.page(true);
    assert_eq!(ops(&asks), ["terminals.snapshot"]);
    let PanelOp::TerminalSnapshot(query) = &asks[0].op else {
        panic!("{asks:?}");
    };
    assert_eq!(
        (query.history_start, query.history_count),
        (Some(200), Some(100))
    );
    let mut page = snapshot("t", 2, ["b", "", ""]);
    page.history_len = 250;
    page.history_start = 200;
    page.history = (0..50).map(|n| line(&format!("old{n}"))).collect();
    let after = model.on_answer(
        asks[0].request,
        Ok(PanelReply::TerminalSnapshot(Box::new(page))),
        now,
    );
    assert!(after.is_empty(), "the lines shown are in: {after:?}");
    let tab = model.active().expect("a tab");
    assert_eq!(tab.scroll_back, 2);
    assert_eq!(tab.visible(), 248..251);
    assert_eq!(
        tab.screen.line_at(248).map(|l| l.runs[0].text.as_str()),
        Some("old48")
    );
    // Typing brings the bottom back.
    model.type_text("x");
    assert_eq!(model.active().map(|tab| tab.scroll_back), Some(0));
}

#[test]
fn only_a_plain_web_address_waits_to_open() {
    let mut model = Terminals::new();
    assert!(!model.ask_link("javascript:alert(1)"));
    assert!(model.pending_link().is_none());
    assert!(model.ask_link("https://example.com/a"));
    assert_eq!(
        model.confirm_link().as_deref(),
        Some("https://example.com/a")
    );
    assert!(model.pending_link().is_none());
}

#[test]
fn every_string_is_filled_in_both_languages() {
    for language in [Language::English, Language::Russian] {
        let s = &language.strings().terminal;
        let mut all = vec![
            s.label,
            s.close_panel,
            s.new_terminal,
            s.close_terminal,
            s.no_session,
            s.loading,
            s.empty,
            s.open,
            s.reading,
            s.exited,
            s.reopen,
            s.limit,
            s.failed,
            s.gone,
            s.paste_too_large,
            s.input_dropped,
            s.paste_confirm,
            s.paste_yes,
            s.paste_no,
            s.link_confirm,
            s.link_yes,
            s.link_no,
            s.scrolled,
            s.marking,
            s.copied,
            s.keys,
        ];
        all.extend(s.shells);
        assert!(all.iter().all(|text| !text.is_empty()), "{language:?}");
    }
    let (en, ru) = (
        &Language::English.strings().terminal,
        &Language::Russian.strings().terminal,
    );
    assert_ne!(en.exited, ru.exited);
    assert!(ru.exited.contains("{code}") && en.exited.contains("{code}"));
}

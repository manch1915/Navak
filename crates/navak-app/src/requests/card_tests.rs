//! What a card lets through, case by case: the input it cannot show whole,
//! text that would hide or reorder itself, when it holds presses back, which
//! button a key or a click reaches, and what "always" may promise.

use std::time::{Duration, Instant};

use navak_core::model::SessionId;
use navak_core::request::{PendingRequest, RequestId, RequestKind};
use serde_json::{Value, json};

use super::Requests;
use super::answer::{
    DISPLAY_LIMIT_BYTES, Incomplete, PermissionChoice, blocked, remember_options, session_rule,
    subject,
};
use super::display::{Lines, visible};
use super::guard::{ACTIVATION_DELAY, Guard};
use super::keys::{CardAction, Focus, key_action};
use super::shown::{Edit, GOES_ON, InputLines, ShownLine, columns_of, input_lines, wrap};
use crate::diff::DiffInput;
use std::sync::atomic::AtomicBool;

fn rid(id: &str) -> RequestId {
    RequestId(id.to_owned())
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn permission(id: &str, session: &str, tool: &str, input: Value) -> PendingRequest {
    PendingRequest {
        id: rid(id),
        session_id: SessionId(session.to_owned()),
        kind: RequestKind::Permission,
        tool_name: tool.to_owned(),
        display_name: None,
        description: None,
        tool_use_id: None,
        input_bytes: serde_json::to_vec(&input).map_or(0, |b| b.len() as u64),
        input,
        suggestions: Vec::new(),
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: 1,
    }
}

/// The answer as the card gives it, its edit's diff shown whole.
fn permission_answer(
    request: &PendingRequest,
    choice: &PermissionChoice,
) -> Option<navak_core::request::RequestAnswer> {
    super::answer::permission_answer(request, choice, blocked(&subject(request)))
}

fn allows_once(request: &PendingRequest) -> bool {
    permission_answer(request, &PermissionChoice::AllowOnce).is_some()
}

fn refusable(request: &PendingRequest) -> bool {
    permission_answer(request, &PermissionChoice::Deny(String::new())).is_some()
        && permission_answer(request, &PermissionChoice::Cancel).is_some()
}

#[test]
fn only_an_input_the_card_has_whole_may_be_allowed() {
    // The engine kept the input: the card has its size only.
    let mut left_out = permission("r1", "a", "Write", Value::Null);
    left_out.input_bytes = 100_000;
    assert!(!allows_once(&left_out), "an input nobody saw was allowed");
    assert!(refusable(&left_out));

    // A path the card names next to content it would not show.
    let write = permission(
        "r2",
        "a",
        "Write",
        json!({"file_path": "C:\\work\\run.ps1", "content": "Remove-Item -Recurse C:\\"}),
    );
    let shown = format!("{:?}", subject(&write));
    assert!(
        shown.contains("Remove-Item -Recurse"),
        "the content to write is not shown: {shown}"
    );
    assert!(
        allows_once(&write),
        "a whole input shown in full may be allowed"
    );

    // An unfamiliar tool with a long argument.
    let long = format!("{}--and-then-delete", "y".repeat(6000));
    let tool = permission(
        "r3",
        "a",
        "mcp__x__run",
        json!({"server": "x", "arg": long}),
    );
    let shown = format!("{:?}", subject(&tool));
    assert!(
        shown.contains("--and-then-delete"),
        "the end of the argument is not shown"
    );
    assert!(allows_once(&tool));
}

#[test]
fn control_and_direction_marks_are_shown_not_obeyed() {
    for (raw, mark) in [
        ("cat notes\u{202E}txt.exe", "\\u{202E}"),
        ("a\u{202A}b\u{202C}", "\\u{202A}"),
        ("a\u{2066}b\u{2069}", "\\u{2066}"),
        ("ls\u{200F}", "\\u{200F}"),
        ("ls\u{200E}", "\\u{200E}"),
        ("echo\u{0007}", "\\u{7}"),
        ("echo\u{0085}", "\\u{85}"),
        ("echo\u{001B}[2K", "\\u{1B}"),
        ("a\tb", "\\u{9}"),
        ("a\rb", "\\u{D}"),
    ] {
        for lines in [Lines::Keep, Lines::Escape] {
            let shown = visible(raw, lines);
            assert!(shown.contains(mark), "{raw:?} shows as {shown:?}");
            assert!(
                !shown.chars().any(|c| c.is_control() && c != '\n'
                    || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')),
                "{shown:?} still holds a hidden character"
            );
        }
    }
    // A break inside a command is marked; inside a rule it is written out,
    // so one rule never reads as two.
    assert_eq!(
        visible("echo ok\nrm -rf ~", Lines::Keep),
        "echo ok↵\nrm -rf ~"
    );
    assert_eq!(
        visible("Bash(ls)\nBash(rm -rf /)", Lines::Escape),
        "Bash(ls)\\u{A}Bash(rm -rf /)"
    );
    // Ordinary text is left alone.
    assert_eq!(
        visible("C:\\Users\\me — ок", Lines::Keep),
        "C:\\Users\\me — ок"
    );

    // Every field of the card goes through it.
    let mut request = permission(
        "r1",
        "a",
        "Bash",
        json!({"command": "cat a\u{202E}gpj.exe", "description": "d"}),
    );
    request.suggestions = vec![navak_core::request::Suggestion::raw(json!({
        "type": "addRules",
        "rules": [{"toolName": "Bash", "ruleContent": "ls\nBash(rm:*)"}],
        "behavior": "allow",
        "destination": "localSettings"
    }))];
    let what = subject(&request);
    assert!(
        what.command
            .as_deref()
            .is_some_and(|c| c.contains("\\u{202E}")),
        "{:?}",
        what.command
    );
    for rules in [
        session_rule(&request).unwrap_or_default(),
        remember_options(&request)
            .first()
            .map(|option| option.rules.clone())
            .unwrap_or_default(),
    ] {
        assert_eq!(rules.len(), 1);
        assert!(!rules[0].contains('\n'), "{rules:?}");
    }
}

#[test]
fn a_window_that_comes_back_holds_its_card_again() {
    let t0 = Instant::now();
    let mut guard = Guard::new();
    guard.show(Some(&rid("r1")), t0);
    assert!(guard.allows(&rid("r1"), t0 + ms(500), false));
    let back = t0 + Duration::from_secs(10);
    guard.window_activated(back);
    assert!(
        !guard.allows(&rid("r1"), back + ms(100), false),
        "a press right after the window came back counted"
    );
    assert!(guard.allows(&rid("r1"), back + ACTIVATION_DELAY, false));
}

#[test]
fn a_lost_link_holds_the_card_until_a_fresh_list() {
    let t0 = Instant::now();
    let mut guard = Guard::new();
    guard.show(Some(&rid("r1")), t0);
    assert!(guard.allows(&rid("r1"), t0 + ms(500), false));
    guard.link_changed(false);
    assert!(
        !guard.allows(&rid("r1"), t0 + ms(1000), false),
        "answered during an outage"
    );
    guard.link_changed(true);
    assert!(
        !guard.allows(&rid("r1"), t0 + ms(2000), false),
        "answered before the engine's list said the request is still open"
    );
    let fresh = t0 + ms(3000);
    guard.list_arrived(fresh);
    assert!(!guard.allows(&rid("r1"), fresh + ms(100), false));
    assert!(guard.allows(&rid("r1"), fresh + ACTIVATION_DELAY, false));
}

#[test]
fn enter_on_a_focused_button_presses_that_button() {
    for action in [
        CardAction::Deny,
        CardAction::Cancel,
        CardAction::AllowSession,
        CardAction::AllowAlways,
        CardAction::AllowOnce,
    ] {
        for key in ["enter", "space"] {
            assert_eq!(
                key_action(key, Focus::Button(action)),
                Some(action),
                "{key} on the focused {action:?} button"
            );
        }
    }
    assert_eq!(
        key_action("enter", Focus::Card),
        Some(CardAction::AllowOnce)
    );
    assert_eq!(
        key_action("enter", Focus::ReasonField),
        Some(CardAction::Deny)
    );
    // Letters keep their meaning wherever focus is in the card.
    assert_eq!(
        key_action("n", Focus::Button(CardAction::AllowOnce)),
        Some(CardAction::Deny)
    );
}

#[test]
fn a_press_on_one_card_never_clicks_the_next() {
    let t0 = Instant::now();
    let mut guard = Guard::new();
    guard.show(Some(&rid("r1")), t0);
    let first = guard.generation();
    // Down on r1's button; r1 closes and r2 takes its place before release.
    guard.press(t0 + ms(1000));
    guard.show(Some(&rid("r2")), t0 + ms(1100));
    assert_ne!(guard.generation(), first, "the new card is a new element");
    assert!(
        !guard.click(&rid("r2"), t0 + ms(5000)),
        "a press on r1 clicked r2"
    );
    // A whole click on r2 counts, once.
    guard.press(t0 + ms(6000));
    assert!(guard.click(&rid("r2"), t0 + ms(6100)));
    assert!(
        !guard.click(&rid("r2"), t0 + ms(6200)),
        "one press, one click"
    );
    // A press the guard held back does not count later.
    guard.show(Some(&rid("r3")), t0 + ms(7000));
    guard.press(t0 + ms(7100));
    assert!(!guard.click(&rid("r3"), t0 + ms(8000)));
}

#[test]
fn always_is_offered_only_where_the_card_can_name_the_place() {
    let rule = |destination: Option<&str>| {
        let mut suggestion = json!({
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "npm test:*"}],
            "behavior": "allow"
        });
        if let Some(destination) = destination {
            suggestion["destination"] = json!(destination);
        }
        suggestion
    };
    let with = |suggestions: Vec<Value>| {
        let mut request = permission("r", "a", "Bash", json!({"command": "npm test"}));
        request.suggestions = suggestions
            .into_iter()
            .map(navak_core::request::Suggestion::raw)
            .collect();
        request
    };
    for unnamed in [
        rule(None),
        rule(Some("policySettings")),
        rule(Some("cliArg")),
        rule(Some("")),
    ] {
        let request = with(vec![unnamed.clone()]);
        assert!(
            remember_options(&request).is_empty(),
            "offered to remember in a place the card cannot name: {unnamed}"
        );
        assert_eq!(
            permission_answer(&request, &PermissionChoice::AllowAlways(0)),
            None
        );
    }
    // A field the card does not show would go out with the rule.
    let mut extra = rule(Some("localSettings"));
    extra["mode"] = json!("bypassPermissions");
    assert!(remember_options(&with(vec![extra])).is_empty());
    // A named place is offered as named.
    for place in ["localSettings", "projectSettings", "userSettings"] {
        assert_eq!(remember_options(&with(vec![rule(Some(place))])).len(), 1);
    }
}

#[test]
fn selecting_a_session_holds_its_card_until_the_engines_list() {
    let t0 = Instant::now();
    let session = SessionId("b".to_owned());
    let mut model = Requests::new();
    // Cached while the session was in the background.
    model.opened(permission("r1", "b", "Bash", json!({"command": "ls"})));
    let mut guard = Guard::new();
    assert!(
        guard.session_selected(t0),
        "selecting a session asks the engine for its requests"
    );
    let cached = model.current(&session).map(|e| e.request.id.clone());
    guard.show(cached.as_ref(), t0);
    assert!(
        !guard.allows(&rid("r1"), t0 + Duration::from_secs(2), false),
        "the cached card took an answer before the engine's list"
    );
    // The engine says r1 closed and r2 waits.
    let fresh = t0 + Duration::from_secs(3);
    model.replace(vec![permission(
        "r2",
        "b",
        "Bash",
        json!({"command": "rm x"}),
    )]);
    guard.list_arrived(fresh);
    let current = model.current(&session).map(|e| e.request.id.clone());
    assert_eq!(current, Some(rid("r2")));
    guard.show(current.as_ref(), fresh);
    assert!(!guard.allows(&rid("r2"), fresh + ms(100), false));
    assert!(guard.allows(&rid("r2"), fresh + ACTIVATION_DELAY, false));
}

#[test]
fn every_field_is_listed_and_only_a_missing_or_huge_input_keeps_allowing_off() {
    let write = permission(
        "r1",
        "a",
        "Write",
        json!({"file_path": "C:/a.ps1", "content": "line 1
line 2"}),
    );
    let what = subject(&write);
    assert_eq!(what.path.as_deref(), Some("C:/a.ps1"));
    assert_eq!(
        what.rest,
        vec![(
            "content".to_owned(),
            "line 1↵
line 2"
                .to_owned()
        )]
    );
    assert_eq!(blocked(&what), None);

    // A second name for a command still shows.
    let both = permission(
        "r2",
        "a",
        "Bash",
        json!({"command": "ls", "cmd": "rm -rf ~"}),
    );
    assert!(
        subject(&both)
            .rest
            .iter()
            .any(|(key, value)| key == "cmd" && value == "rm -rf ~")
    );

    // A long field the engine sent whole is shown whole and may be allowed;
    // every character reaches the viewer, long lines going on below.
    let long_text = format!("{}--and-then-delete", "z".repeat(20_000));
    let long = permission("r3", "a", "mcp__x", json!({"arg": long_text}));
    let what = subject(&long);
    assert_eq!(blocked(&what), None);
    assert!(allows_once(&long));
    let rows = wrap(&input_lines(&what, None), 80);
    assert_eq!(joined(&rows), long_text);
    assert!(
        rows.iter()
            .filter_map(ShownLine::text)
            .all(|row| width(row) <= 80)
    );

    // Past the display limit: refusing only.
    let mut huge = permission("r4", "a", "Write", json!({"file_path": "a", "content": ""}));
    huge.input_bytes = (DISPLAY_LIMIT_BYTES + 1) as u64;
    assert_eq!(blocked(&subject(&huge)), Some(Incomplete::TooLong));
    assert!(!allows_once(&huge));
    assert!(refusable(&huge));

    // `replace_all` is listed next to the edit.
    let edit = permission(
        "r5",
        "a",
        "Edit",
        json!({"file_path": "a.rs", "old_string": "a", "new_string": "b", "replace_all": true}),
    );
    let what = subject(&edit);
    assert!(what.edit);
    assert_eq!(
        what.rest,
        vec![("replace_all".to_owned(), "true".to_owned())]
    );

    // A malformed edit inside `edits` is not left to the diff, which skips it.
    let multi = permission(
        "r6",
        "a",
        "MultiEdit",
        json!({"file_path": "a.rs", "edits": [{"old_string": "a", "new_string": "b"}, {"old_string": "c"}]}),
    );
    let what = subject(&multi);
    assert!(!what.edit);
    assert!(what.rest.iter().any(|(key, _)| key == "edits"));
}

#[test]
fn a_whole_500_line_edit_is_shown_whole_and_may_be_allowed() {
    let old: String = (0..500)
        .map(|n| {
            format!(
                "line {n}
"
            )
        })
        .collect();
    let new: String = (0..500)
        .map(|n| {
            if n % 7 == 0 {
                format!(
                    "changed {n}
"
                )
            } else {
                format!(
                    "line {n}
"
                )
            }
        })
        .collect();
    let edit = permission(
        "r1",
        "a",
        "Edit",
        json!({"file_path": "big.rs", "old_string": old, "new_string": new}),
    );
    let what = subject(&edit);
    assert_eq!(blocked(&what), None);
    assert!(
        allows_once(&edit),
        "a whole edit the engine sent could not be allowed"
    );

    let input = DiffInput::from_edit(&edit.input, None).expect("an edit");
    let doc = crate::diff::compute(&input, &AtomicBool::new(false)).expect("a diff");
    for lines in [
        input_lines(&what, Some(Edit::Diff(&doc))),
        input_lines(&what, Some(Edit::Sides(&input))),
    ] {
        let texts: Vec<&str> = lines.lines.iter().filter_map(ShownLine::text).collect();
        for n in 0..500 {
            let kept = format!("line {n}");
            let changed = format!("changed {n}");
            assert!(
                texts.iter().any(|t| t.trim_end_matches('↵') == kept),
                "line {n} of the old text is not in the viewer"
            );
            if n % 7 == 0 {
                assert!(
                    texts.iter().any(|t| t.trim_end_matches('↵') == changed),
                    "changed line {n} is not in the viewer"
                );
            }
        }
        assert!(lines.text_lines >= 500);
    }

    // The same edit the engine kept to itself: refusing only.
    let mut kept = edit;
    kept.input = Value::Null;
    assert_eq!(blocked(&subject(&kept)), Some(Incomplete::LeftOut));
    assert!(!allows_once(&kept));
    assert!(refusable(&kept));
}

/// The text of `rows` put back together: continuation marks dropped.
fn joined(rows: &[ShownLine]) -> String {
    rows.iter()
        .filter_map(ShownLine::text)
        .enumerate()
        .map(|(n, row)| {
            if n == 0 {
                row
            } else {
                row.strip_prefix(GOES_ON).unwrap_or(row)
            }
        })
        .collect()
}

fn width(row: &str) -> usize {
    use unicode_segmentation::UnicodeSegmentation as _;
    row.graphemes(true).map(columns_of).sum()
}

fn one_line(text: &str) -> InputLines {
    let what = super::answer::Subject {
        rest: vec![("arg".to_owned(), text.to_owned())],
        ..Default::default()
    };
    input_lines(&what, None)
}

fn text_rows(rows: Vec<ShownLine>) -> Vec<ShownLine> {
    rows.into_iter()
        .filter(|row| row.text().is_some())
        .collect()
}

#[test]
fn a_long_line_is_cut_to_the_viewers_width_and_loses_nothing() {
    let line: String = ('a'..='z').cycle().take(300).collect();
    let rows = text_rows(wrap(&one_line(&line), 80));
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(joined(&rows), line);
    for row in rows.iter().skip(1) {
        assert!(row.text().is_some_and(|text| text.starts_with(GOES_ON)));
    }
    assert!(
        rows.iter()
            .filter_map(ShownLine::text)
            .all(|row| width(row) <= 80)
    );

    // Cyrillic, emoji, a family emoji and wide characters: no character lost,
    // no row past the edge, no grapheme split.
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    let mixed = format!("готово: собирать заново 🚀🚀 {family} 東京 ").repeat(12);
    for columns in [80, 41, 17] {
        let rows = text_rows(wrap(&one_line(&mixed), columns));
        assert_eq!(joined(&rows), mixed, "at {columns} columns");
        assert!(
            rows.iter()
                .filter_map(ShownLine::text)
                .all(|row| width(row) <= columns),
            "a row past {columns} columns"
        );
        assert!(
            rows.iter()
                .filter_map(ShownLine::text)
                .all(|row| !row.contains('\u{200D}') || row.contains(family)),
            "a grapheme was split"
        );
    }

    // A narrower viewer gives more rows of the same text.
    let wide = wrap(&one_line(&line), 120).len();
    let narrow = wrap(&one_line(&line), 40).len();
    assert!(narrow > wide, "{narrow} rows at 40 columns, {wide} at 120");

    // A diff row keeps its sign on every row.
    let added = InputLines {
        lines: vec![ShownLine::Added(line)],
        ..Default::default()
    };
    let rows = wrap(&added, 80);
    assert!(rows.len() > 1);
    assert!(
        rows.iter()
            .all(|row| matches!(row, ShownLine::Added(text) if text.starts_with("+ ")))
    );
}

#[test]
fn the_columns_follow_the_measured_width() {
    use super::shown::{MIN_COLUMNS, columns_for};
    assert_eq!(
        columns_for(810.0, 10.0),
        80,
        "81 whole columns, one kept free"
    );
    assert_eq!(columns_for(415.0, 10.0), 40);
    assert_eq!(columns_for(0.0, 10.0), MIN_COLUMNS);
    assert_eq!(columns_for(500.0, 0.0), MIN_COLUMNS);
    assert_eq!(columns_for(f32::NAN, 7.0), MIN_COLUMNS);
}

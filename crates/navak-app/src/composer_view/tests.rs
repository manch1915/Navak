//! The field's keys against the rest of the window, and what it says in
//! each state.

use gpui_kit::AppContext as _;

use super::{
    FieldButton, bindings, can_send, content_of, field_button, hints, notice_text, placeholder,
    send_tooltip,
};
use crate::composer::keys::{BoundBy, FIELD_CONTEXT, KEYS, KeyAction};
use crate::composer::{Chip, ChipKind, Draft, EnterDuringTurn, Hold, Notice, Phase};
use crate::engine::ActionError;
use crate::i18n::Language;

/// Every binding of the window, as `(keys, context, action)`.
fn window_bindings() -> Vec<(String, String, String)> {
    let mut all = crate::feed_view::bindings();
    all.extend(crate::sidebar::bindings());
    all.extend(crate::sidebar::search::bindings());
    all.extend(crate::sidebar::session_actions::bindings());
    all.extend(bindings());
    all.iter()
        .map(|binding| {
            (
                format!("{:?}", binding.keystrokes()),
                binding
                    .predicate()
                    .map_or_else(String::new, |p| p.to_string()),
                binding.action().name().to_owned(),
            )
        })
        .collect()
}

fn keystrokes(keys: &'static str) -> String {
    format!(
        "{:?}",
        gpui_kit::KeyBinding::new(keys, super::FocusPreviousRegion, None).keystrokes()
    )
}

#[test]
fn the_fields_keys_clash_with_nothing_on_its_focus_path() {
    // Focus in the field passes the window root and the field's own
    // wrapper: the feed's and the panel's contexts are not on its path.
    let path = ["", crate::sidebar::WINDOW_CONTEXT, FIELD_CONTEXT];
    let all = window_bindings();
    for entry in KEYS
        .iter()
        .filter(|entry| entry.bound_by != BoundBy::Window)
    {
        let keys = keystrokes(entry.keys);
        let clashes: Vec<_> = all
            .iter()
            .filter(|(k, context, _)| *k == keys && path.contains(&context.as_str()))
            // The field's own binding of a key it binds itself.
            .filter(|(_, context, action)| {
                !(entry.bound_by == BoundBy::Field
                    && context == FIELD_CONTEXT
                    && action.starts_with("composer::"))
            })
            .collect();
        assert!(
            clashes.is_empty(),
            "{} in the field is taken by {clashes:?}",
            entry.keys
        );
    }
}

#[test]
fn copy_and_select_all_in_the_field_are_the_inputs_not_the_feeds() {
    // The feed catches `Ctrl+C` and `Ctrl+A` in its capture phase; that
    // phase runs only on the feed's focus path. Nothing binds the two keys
    // where focus in the field passes, so they reach the text input.
    let all = window_bindings();
    for keys in ["ctrl-c", "ctrl-a"] {
        let keys = keystrokes(keys);
        let feed_context = crate::feed_view::CONTEXT;
        for (k, context, action) in &all {
            if *k == keys {
                assert_eq!(
                    context, feed_context,
                    "{action} on {keys} outside the feed reaches the field"
                );
            }
        }
    }
    for action in [KeyAction::Copy, KeyAction::SelectAll] {
        assert!(
            KEYS.iter()
                .any(|entry| entry.action == action && entry.bound_by == BoundBy::Library)
        );
    }
}

#[test]
fn f6_and_shift_f6_are_bound_once_on_the_window() {
    let all = window_bindings();
    for (keys, action) in [
        ("f6", "feed::FocusFeed"),
        ("shift-f6", "composer::FocusPreviousRegion"),
    ] {
        let keys = keystrokes(keys);
        let found: Vec<_> = all.iter().filter(|(k, _, _)| *k == keys).collect();
        assert_eq!(found.len(), 1, "{keys}: {found:?}");
        assert_eq!(found[0].1, crate::sidebar::WINDOW_CONTEXT);
        assert_eq!(found[0].2, action);
    }
}

#[test]
fn every_window_row_of_the_key_table_is_the_binding_registered() {
    let all = window_bindings();
    for entry in KEYS
        .iter()
        .filter(|entry| entry.bound_by == BoundBy::Window)
    {
        let action = match entry.action {
            KeyAction::NextRegion => "feed::FocusFeed",
            KeyAction::PreviousRegion => "composer::FocusPreviousRegion",
            other => panic!("{other:?} is not a window key"),
        };
        let keys = keystrokes(entry.keys);
        assert!(
            all.iter().any(|(k, context, a)| *k == keys
                && context == crate::sidebar::WINDOW_CONTEXT
                && a == action),
            "the table lists {} for {action}, the window binds something else",
            entry.keys
        );
    }
}

#[test]
fn every_state_has_its_placeholder_and_hints_in_both_languages() {
    for language in [Language::English, Language::Russian] {
        let s = &language.strings().composer;
        let phases = [
            Phase::NoSession,
            Phase::Offline,
            Phase::Idle,
            Phase::Turn,
            Phase::Asleep,
            Phase::Failed,
        ];
        let mut seen = Vec::new();
        for phase in phases {
            let text = placeholder(s, phase);
            assert!(!text.is_empty());
            assert!(!seen.contains(&text), "{phase:?} shares its placeholder");
            seen.push(text);
        }
        let turn = hints(s, Phase::Turn, EnterDuringTurn::Queue);
        assert_eq!(turn[0], ("Enter", s.hint_queue));
        assert_eq!(turn[1], ("Ctrl Enter", s.hint_steer));
        let swapped = hints(s, Phase::Turn, EnterDuringTurn::Steer);
        assert_eq!(swapped[0], ("Enter", s.hint_steer));
        assert_eq!(
            hints(s, Phase::Asleep, EnterDuringTurn::Queue)[0].1,
            s.hint_wake
        );
        assert!(hints(s, Phase::Offline, EnterDuringTurn::Queue).is_empty());
    }
}

#[test]
fn during_a_turn_an_empty_field_offers_stop_and_typed_text_offers_send() {
    assert_eq!(field_button(Phase::Turn, true, false), FieldButton::Stop);
    // Something typed: Enter would queue it, so the button does too.
    assert_eq!(
        field_button(Phase::Turn, false, false),
        FieldButton::Send { enabled: true }
    );
    // A message on its way: nothing to stop from here, nothing to send.
    assert_eq!(
        field_button(Phase::Turn, true, true),
        FieldButton::Send { enabled: false }
    );
    // Outside a turn there is nothing to stop.
    for phase in [Phase::Idle, Phase::Asleep, Phase::Failed, Phase::Offline] {
        assert_eq!(
            field_button(phase, true, false),
            FieldButton::Send { enabled: false },
            "{phase:?}"
        );
    }
    assert_eq!(
        field_button(Phase::Idle, false, false),
        FieldButton::Send { enabled: true }
    );
}

#[test]
fn the_keys_live_in_the_send_buttons_tooltip_not_under_the_field() {
    let s = &Language::Russian.strings().composer;
    assert_eq!(
        send_tooltip(s, Phase::Turn, EnterDuringTurn::Queue).as_ref(),
        "В очередь · Enter"
    );
    assert_eq!(
        send_tooltip(s, Phase::Idle, EnterDuringTurn::Queue).as_ref(),
        "Отправить · Enter"
    );
    // No keys to name without a session: the plain name.
    assert_eq!(
        send_tooltip(s, Phase::NoSession, EnterDuringTurn::Queue).as_ref(),
        s.send
    );
}

#[test]
fn a_refusal_says_why_and_that_the_text_stayed() {
    let strings = Language::Russian.strings();
    let (text, error) =
        notice_text(strings, Notice::Refused(ActionError::Unavailable)).unwrap_or_default();
    assert!(error);
    assert!(text.contains(strings.composer.failed_send));
    assert!(text.contains(strings.reason_unavailable));
    assert!(text.contains(strings.composer.kept));
    assert_eq!(notice_text(strings, Notice::Held(Hold::Empty)), None);
    assert!(notice_text(strings, Notice::Held(Hold::AttachmentsPending)).is_some());
    // A lost answer is not a refusal: it says the message may be queued.
    let (unknown, _) = notice_text(strings, Notice::Unknown).unwrap_or_default();
    assert_eq!(unknown.as_ref(), strings.composer.failed_unknown);
    assert!(!unknown.contains(strings.composer.failed_send));
    for notice in [
        Notice::Held(Hold::Unconfirmed),
        Notice::Held(Hold::TooLong),
        Notice::Held(Hold::TooManyPicks),
        Notice::Refused(ActionError::PickUnsupported),
        Notice::Refused(ActionError::PickExpired),
        Notice::Held(Hold::Sending),
        Notice::Refused(ActionError::TooLarge),
        Notice::DraftLost,
    ] {
        assert!(notice_text(strings, notice).is_some(), "{notice:?}");
    }
}

fn check_script() -> String {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/composer-check.ps1");
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn the_check_script_fails_when_sending_is_broken() {
    let script = check_script();
    assert!(
        script.contains("expect:sent="),
        "the default steps state no expectation about what was sent"
    );
    assert!(
        script.contains("COMPOSER failed=") && script.contains("throw"),
        "the script does not fail on unmet expectations"
    );
    assert!(
        script.contains("$sends") && script.contains("-ne $ExpectSends"),
        "the script does not count the engine's SEND lines"
    );
    assert!(
        script.contains("clipboard:seed"),
        "the copy check can pass on a clipboard left from before"
    );
}

#[test]
fn the_send_button_is_live_only_when_a_press_would_send() {
    assert!(can_send(Phase::Idle, false, false));
    assert!(can_send(Phase::Turn, false, false));
    assert!(can_send(Phase::Asleep, false, false));
    assert!(!can_send(Phase::Idle, true, false), "an empty field");
    assert!(!can_send(Phase::Idle, false, true), "a message on its way");
    assert!(!can_send(Phase::Offline, false, false));
    assert!(!can_send(Phase::NoSession, false, false));
}

#[test]
fn a_draft_with_chips_goes_into_the_input_with_its_tokens() {
    let mut composer = crate::composer::Composer::new();
    composer.buffer_mut().insert("Глянь ");
    composer
        .buffer_mut()
        .insert_chip(ChipKind::Path("a b/план.md".to_owned()));
    composer.buffer_mut().insert(" и ");
    composer
        .buffer_mut()
        .insert_chip(ChipKind::Command("review".to_owned()));
    let draft = composer.draft();
    let content = content_of(&draft);
    let tokens: Vec<_> = content
        .tokens()
        .iter()
        .map(|span| (span.range(), span.token().id().to_string()))
        .collect();
    let chips: Vec<_> = draft.chips.iter().map(|chip| chip.range.clone()).collect();
    assert_eq!(tokens.len(), 2, "every chip is a token of the input");
    assert_eq!(
        tokens
            .iter()
            .map(|(range, _)| range.clone())
            .collect::<Vec<_>>(),
        chips
    );
    assert_eq!(tokens[0].1, "path:a b/план.md");
    assert_eq!(tokens[1].1, "command:review");
    // A chip whose range does not hold its text stays plain text.
    let broken = Draft {
        text: "жук".to_owned(),
        chips: vec![Chip {
            range: 0..1,
            kind: ChipKind::Path("x".to_owned()),
        }],
        ..Draft::default()
    };
    assert!(content_of(&broken).tokens().is_empty());
    assert_eq!(content_of(&broken).text().as_ref(), "жук");
}

fn preview_field(
    cx: &mut gpui_kit::TestAppContext,
    language: Language,
) -> (
    gpui_kit::AnyWindowHandle,
    gpui_kit::Entity<super::ComposerView>,
) {
    use super::ComposerView;
    use gpui_kit::WindowOptions;

    cx.update(gpui_kit::init);
    cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            crate::theme::install(
                crate::theme::embedded_themes().unwrap(),
                crate::theme::ThemeChoice::Dark,
                crate::theme::Density::default(),
                window.appearance(),
                cx,
            );
            cx.new(|cx| {
                let mut field = ComposerView::new(language.strings(), window, cx);
                field.extras = super::attachments::Extras::default();
                field
            })
        })
        .unwrap()
    })
}

#[gpui_kit::test]
fn restored_page_element_chips_show_the_selected_fragment_before_send(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use navak_core::model::{SessionId, SessionState};
    let mut draft = crate::composer::Composer::new();
    let picks = [
        serde_json::json!({"tag":"section","selector":":root","inner":"<article></article>"}),
        serde_json::json!({"tag":"main","selector":":root","inner":"<span>…"}),
        serde_json::json!({"tag":"button","selector":":root"}),
    ];
    for pick in picks {
        draft
            .buffer_mut()
            .insert_chip(ChipKind::PageElement(serde_json::from_value(pick).unwrap()));
        draft.buffer_mut().insert(" ");
    }
    let restored = Draft::from_json(&draft.draft().to_json()).unwrap();
    let (handle, field) = preview_field(cx, Language::English);
    cx.update_window(handle, |_, window, cx| {
        field.update(cx, |field, cx| {
            let id = SessionId("example".into());
            assert!(field.desk.preload(vec![(id.clone(), restored)]).is_none());
            field.set_session(Some((id, SessionState::Idle)), window, cx);
            let input = field.input.read(cx);
            // InputToken draws each token's label; the selector remains in its accessible name.
            let labels: Vec<&str> = input
                .tokens()
                .iter()
                .map(|span| span.token().label().as_ref())
                .collect();
            assert_eq!(
                labels,
                [
                    "<section><article></article></section>",
                    "<main><span>…",
                    "<button>"
                ]
            );
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        for (tag, fragment) in [
            ("section", "<section><article></article></section>"),
            ("main", "<main><span>…"),
            ("button", "<button>"),
        ] {
            let name = format!("Page element <{tag}> · :root");
            let chip = window.find_by_label(&name);
            assert_eq!(chip.value(), Some(name.as_str()));
            assert_eq!(chip.description(), Some(fragment));
            let remove = Language::English.strings().composer.remove_page_element;
            window.find_by_label(&format!("{remove} <{tag}> · :root"));
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn preview_picks_preserve_selection_support_backspace_and_reject_pending_or_other_sessions(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::composer::Press;
    use gpui_kit::test::TestWindowExt as _;
    use navak_core::model::{SessionId, SessionState};
    let (handle, field) = preview_field(cx, Language::English);
    let session = SessionId("one".into());
    let element = || {
        serde_json::from_value(
            serde_json::json!({"tag":"button","selector":":root > :nth-child(2)"}),
        )
        .unwrap()
    };
    let wire = "[<button> :root > :nth-child(2)]";
    cx.update_window(handle, |_, window, cx| {
        field.update(cx, |field, cx| {
            field.set_session(Some((session.clone(), SessionState::Idle)), window, cx);
            field.type_text("é original", window, cx);
            field.input.update(cx, |input, cx| {
                input.set_selected_range_with_direction(0..2, true, cx)
            });
            assert!(!field.insert_page_element(&SessionId("other".into()), element(), window, cx));
            assert_eq!(field.input.read(cx).value().as_ref(), "é original");
            for _ in 0..2 {
                assert!(field.insert_page_element(&session, element(), window, cx));
                assert_eq!(field.input.read(cx).selected_range(), 0..2);
                assert_eq!(field.input.read(cx).cursor(), 0);
            }
            let draft = field.model(cx).draft();
            assert_eq!(draft.text, format!("é original{wire}{wire}"));
            assert_eq!(draft.chips.len(), 2);
            assert!(draft.attachments.is_empty());
            assert!(field.desk.has_unsaved());
            assert!(!field.is_sending());
            let content = super::content_of(&Draft::from_json(&draft.to_json()).unwrap());
            assert!(
                content
                    .tokens()
                    .iter()
                    .all(|s| s.token().label().as_ref() == "<button>"
                        && s.token().text().as_ref() == wire)
            );
            assert_eq!(content.tokens().len(), 2);
            let end = draft.text.len();
            field.take_focus(window, cx);
            field
                .input
                .update(cx, |input, cx| input.set_selected_range(end..end, cx));
        });
        window.render_frame(cx);
        window.press("backspace", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        field.update(cx, |field, cx| {
            let draft = field.model(cx).draft();
            assert_eq!(draft.text, format!("é original{wire}"));
            assert_eq!(draft.chips.len(), 1);
            field.submit(Press::Enter, window, cx);
            assert!(field.is_sending());
            assert!(!field.insert_page_element(&session, element(), window, cx));
            assert_eq!(field.input.read(cx).value().as_ref(), draft.text);
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn page_element_remove_button_targets_one_reference_in_the_open_draft_before_send(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::engine::SessionAction;
    use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
    use navak_core::model::{SessionId, SessionState};
    let (handle, field) = preview_field(cx, Language::Russian);
    let first = SessionId("primary".into());
    let second = SessionId("other".into());
    let mut requests = cx.events::<super::ComposerRequest, _>(&field);
    let populate = |field: &mut super::ComposerView,
                    session: &SessionId,
                    window: &mut gpui_kit::Window,
                    cx: &mut gpui_kit::Context<super::ComposerView>| {
        field.set_session(Some((session.clone(), SessionState::Idle)), window, cx);
        field.type_text("é ", window, cx);
        for index in [2, 3] {
            let element = serde_json::from_value(serde_json::json!({
                "tag": "button",
                "selector": format!(":root > :nth-child({index})"),
                "inner": "<span>…",
            }))
            .unwrap();
            assert!(field.insert_page_element(session, element, window, cx));
        }
    };
    let start = cx
        .update_window(handle, |_, window, cx| {
            field.update(cx, |field, cx| {
                populate(field, &first, window, cx);
                let span = field.input.read(cx).tokens()[1].clone();
                let sent = field.sent_count();
                populate(field, &second, window, cx);
                assert!(!field.remove_page_element(
                    &first,
                    sent,
                    &span.range(),
                    span.token(),
                    window,
                    cx
                ));
                assert_eq!(field.input.read(cx).tokens().len(), 2);
                field.set_session(Some((first.clone(), SessionState::Idle)), window, cx);
                span.range().start
            })
        })
        .unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.find_by_label("Убрать элемент страницы <button> · :root > :nth-child(3)");
        window.click(("composer-page-element-remove", start), cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        requests.try_recv().is_err(),
        "removing a chip sent a request"
    );
    cx.update_window(handle, |_, window, cx| {
        field.update(cx, |field, cx| {
            assert_eq!(
                field.model(cx).draft().text,
                "é [:root > :nth-child(2) · <button><span>…]"
            );
            assert_eq!(field.input.read(cx).tokens().len(), 1);
            let retained = field.draft_for_page_pick(cx).unwrap();
            assert_eq!(retained.len(), 1);
            assert_eq!(retained[0].selector(), ":root > :nth-child(2)");
            assert_eq!(retained[0].inner(), Some("<span>…"));
            field.take_focus(window, cx);
        });
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let request = requests.try_recv().unwrap().0;
    assert_eq!(request.session, first);
    let SessionAction::Send(message) = request.action else {
        panic!("expected the normal send action")
    };
    assert_eq!(message.text, "é [:root > :nth-child(2) · <button><span>…]");
    assert_eq!(message.picks.len(), 1);
    assert_eq!(message.picks[0].selector(), ":root > :nth-child(2)");
    assert_eq!(message.picks[0].inner(), Some("<span>…"));
    assert_eq!(
        SessionAction::Send(message).method(),
        "sessions.send_picked"
    );
    assert!(requests.try_recv().is_err());
}

#[test]
fn dropping_the_file_state_stops_its_walk() {
    let state = super::FileState::new(std::path::PathBuf::from("."));
    let cancel = state.cancel.clone();
    drop(state);
    assert!(
        cancel.load(std::sync::atomic::Ordering::Acquire),
        "the walk of a session no longer shown went on"
    );
}

#[test]
fn rich_page_element_token_survives_a_draft_round_trip() {
    let snapshot = serde_json::json!({"tag":"main","selector":":root","inner":"…","details":{
        "selector":r"#box\7c one","html":"<main><input value=\"…\"></main>",
        "html_truncated":false,"computed":[["display","grid"]]}});
    let picked = serde_json::from_value(snapshot).unwrap();
    let token = super::page_element::token_id(&picked);
    assert_eq!(
        super::page_element::from_token(&token),
        Some(picked.clone())
    );
    let mut composer = crate::composer::Composer::new();
    composer
        .buffer_mut()
        .insert_chip(ChipKind::PageElement(picked));
    let restored = Draft::from_json(&composer.draft().to_json()).unwrap();
    assert_eq!(restored.text, "[:root · <main><input value=\"…\"></main>]");
    assert_eq!(
        content_of(&restored).tokens()[0].token().id().to_string(),
        token
    );
}

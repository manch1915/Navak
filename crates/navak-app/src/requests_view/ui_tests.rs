//! The card's keys through GPUI's real dispatch, in a headless window: a
//! message field, a field standing for the command palette, the card of the
//! open session and the card of a pane beside it. Keys go where focus is,
//! as they would on screen; the card's clock is moved past its hold rather
//! than waited out.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Context, Entity, Focusable as _, IntoElement,
    ParentElement as _, Point, Render, Styled as _, TestAppContext, Window, WindowBounds,
    WindowOptions, div, px, size,
};
use navak_core::model::SessionId;
use navak_core::request::{PendingRequest, RequestClosed, RequestId, RequestKind};
use serde_json::json;

use super::{RequestsRequest, RequestsView};
use crate::engine::{ActionRequest, SessionAction};
use crate::requests::keys::CardAction;

/// Past the hold of a card that has just come on screen or taken focus.
const PAST_THE_HOLD: Duration = Duration::from_secs(2);

struct Harness {
    field: Entity<InputState>,
    palette: Entity<InputState>,
    card: Entity<RequestsView>,
    other: Entity<RequestsView>,
    _subscriptions: Vec<gpui_kit::Subscription>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(div().child(Input::new(&self.field)))
            .child(div().child(Input::new(&self.palette)))
            .child(self.card.clone())
            .child(self.other.clone())
    }
}

type Answers = Rc<RefCell<Vec<ActionRequest>>>;

fn session(id: &str) -> SessionId {
    SessionId(id.to_owned())
}

/// A shell command the agent asks to run, with a rule it offers to keep
/// in the project's settings ("always").
fn permission(id: &str, session_id: &str) -> PendingRequest {
    let input = json!({"command": "npm test", "description": "Run the tests"});
    PendingRequest {
        id: RequestId(id.to_owned()),
        session_id: session(session_id),
        kind: RequestKind::Permission,
        tool_name: "Bash".to_owned(),
        display_name: None,
        description: None,
        tool_use_id: None,
        input_bytes: serde_json::to_vec(&input).map_or(0, |b| b.len() as u64),
        input,
        suggestions: vec![navak_core::request::Suggestion::raw(json!({
            "type": "addRules",
            "rules": [{"toolName": "Bash", "ruleContent": "npm test:*"}],
            "behavior": "allow",
            "destination": "localSettings"
        }))],
        allowed_decisions: Vec::new(),
        blocked_path: None,
        decision_reason: None,
        opened_at: 1,
    }
}

/// A window with the field, the "palette", the card of session `a` showing
/// `mine` and the card of session `b` showing one request, both past
/// their hold; focus in the message field.
fn open(
    cx: &mut TestAppContext,
    mine: Vec<PendingRequest>,
) -> (AnyWindowHandle, Entity<Harness>, Answers) {
    cx.update(gpui_kit::init);
    let answers: Answers = Rc::new(RefCell::new(Vec::new()));
    let collected = answers.clone();
    let (handle, harness) = cx.update(|cx| {
        let bounds = Bounds {
            origin: Point::default(),
            size: size(px(1200.), px(1400.)),
        };
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                let themes = crate::theme::embedded_themes().expect("themes");
                crate::theme::install(
                    themes,
                    crate::theme::ThemeChoice::Dark,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                let strings = crate::i18n::Language::Russian.strings();
                cx.new(|cx| {
                    let field = cx.new(|cx| InputState::new(window, cx));
                    let palette = cx.new(|cx| InputState::new(window, cx));
                    let card = cx.new(|cx| RequestsView::new(strings, window, cx));
                    let other = cx.new(|cx| RequestsView::new(strings, window, cx));
                    let mut subscriptions = Vec::new();
                    for view in [&card, &other] {
                        let collected = collected.clone();
                        subscriptions.push(cx.subscribe(
                            view,
                            move |_: &mut Harness, _, request: &RequestsRequest, _| {
                                collected.borrow_mut().push(request.0.clone());
                            },
                        ));
                    }
                    Harness {
                        field,
                        palette,
                        card,
                        other,
                        _subscriptions: subscriptions,
                    }
                })
            },
        )
        .expect("a test window")
    });
    cx.update_window(handle, |_, window, cx| {
        let (card, other) = {
            let harness = harness.read(cx);
            (harness.card.clone(), harness.other.clone())
        };
        card.update(cx, |card, cx| {
            card.set_rules_supported(true, cx);
            card.set_session(Some(session("a")), window, cx);
            card.apply_list(mine, window, cx);
            card.advance_clock(PAST_THE_HOLD);
        });
        other.update(cx, |other, cx| {
            other.set_rules_supported(true, cx);
            other.set_session(Some(session("b")), window, cx);
            other.apply_list(vec![permission("b1", "b")], window, cx);
            other.advance_clock(PAST_THE_HOLD);
        });
        let field = harness.read(cx).field.read(cx).focus_handle(cx);
        window.focus(&field, cx);
        window.render_frame(cx);
    })
    .expect("the window");
    (handle, harness, answers)
}

fn press(cx: &mut TestAppContext, handle: AnyWindowHandle, keys: &str) {
    cx.update_window(handle, |_, window, cx| window.press(keys, cx))
        .expect("the window");
    cx.run_until_parked();
}

fn answered(answers: &Answers) -> usize {
    answers
        .borrow()
        .iter()
        .filter(|request| matches!(request.action, SessionAction::Answer(_)))
        .count()
}

/// Every key the card answers to, one-off and lasting.
const CARD_KEYS: [&str; 9] = ["enter", "1", "2", "3", "y", "s", "a", "shift-r", "r"];

#[gpui_kit::test]
fn keys_typed_outside_the_card_answer_nothing(cx: &mut TestAppContext) {
    let (handle, harness, answers) = open(cx, vec![permission("a1", "a")]);
    let ready = harness.read_with(cx, |h, cx| h.card.read(cx).armed());
    assert!(ready, "the card is past its hold");
    // In the message field.
    for keys in CARD_KEYS {
        press(cx, handle, keys);
    }
    assert_eq!(answered(&answers), 0, "keys in the message field answered");
    // On the card of the pane beside: its own keys answer its own request,
    // never this one; and nothing lasting from one press.
    cx.update_window(handle, |_, window, cx| {
        let other = harness.read(cx).other.read(cx).focus().clone();
        window.focus(&other, cx);
        window.render_frame(cx);
    })
    .expect("the window");
    harness.update(cx, |h, cx| {
        h.other
            .update(cx, |other, _| other.advance_clock(PAST_THE_HOLD))
    });
    for keys in ["a", "shift-r", "r"] {
        press(cx, handle, keys);
    }
    assert!(
        answers
            .borrow()
            .iter()
            .all(|request| request.session == session("b")),
        "a key on the card beside answered this session's request"
    );
    assert_eq!(
        answered(&answers),
        0,
        "one press of a lasting answer answered"
    );
    // In the palette.
    cx.update_window(handle, |_, window, cx| {
        let palette = harness.read(cx).palette.read(cx).focus_handle(cx);
        window.focus(&palette, cx);
        window.render_frame(cx);
    })
    .expect("the window");
    for keys in CARD_KEYS {
        press(cx, handle, keys);
    }
    assert_eq!(answered(&answers), 0, "keys in the palette answered");
}

/// The handler's own gate, under GPUI's routing: a key that reached the
/// card's handler while focus is elsewhere (a stray path, a focus moved by
/// an earlier handler of the same key) still answers nothing.
#[gpui_kit::test]
fn the_cards_key_handler_answers_nothing_with_focus_elsewhere(cx: &mut TestAppContext) {
    let (handle, harness, answers) = open(cx, vec![permission("a1", "a")]);
    for keys in CARD_KEYS {
        cx.update_window(handle, |_, window, cx| {
            let card = harness.read(cx).card.clone();
            let event = gpui_kit::KeyDownEvent {
                keystroke: gpui_kit::Keystroke::parse(keys).expect("a keystroke"),
                is_held: false,
                prefer_character_input: false,
            };
            card.update(cx, |card, cx| card.on_key(&event, window, cx));
        })
        .expect("the window");
        cx.run_until_parked();
    }
    assert_eq!(
        answered(&answers),
        0,
        "the handler answered with focus in the field"
    );
}

#[gpui_kit::test]
fn a_click_on_the_command_leaves_focus_where_it_was(cx: &mut TestAppContext) {
    let (handle, harness, answers) = open(cx, vec![permission("a1", "a")]);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let card = harness.read(cx).card.entity_id();
        window
            .within(gpui_kit::ElementId::View(card))
            .click("request-command", cx);
    })
    .expect("the window");
    cx.run_until_parked();
    let (in_card, in_field) = cx
        .update_window(handle, |_, window, cx| {
            let h = harness.read(cx);
            (
                h.card.read(cx).has_focus(window, cx),
                h.field.read(cx).focus_handle(cx).is_focused(window),
            )
        })
        .expect("the window");
    assert!(!in_card, "a click on the card's text took focus into it");
    assert!(
        in_field,
        "the message field lost focus to a click on the card"
    );
    harness.update(cx, |h, cx| {
        h.card
            .update(cx, |card, _| card.advance_clock(PAST_THE_HOLD))
    });
    press(cx, handle, "a");
    press(cx, handle, "a");
    assert_eq!(
        answered(&answers),
        0,
        "letters after a click on the card answered"
    );
}

#[gpui_kit::test]
fn always_from_the_keyboard_takes_two_presses(cx: &mut TestAppContext) {
    let (handle, harness, answers) = open(cx, vec![permission("a1", "a")]);
    cx.update_window(handle, |_, window, cx| {
        let card = harness.read(cx).card.read(cx).focus().clone();
        window.focus(&card, cx);
        window.render_frame(cx);
    })
    .expect("the window");
    // Focus coming in held the card back again.
    let held = harness.read_with(cx, |h, cx| h.card.read(cx).armed());
    assert!(!held, "focus coming into the card did not hold it back");
    harness.update(cx, |h, cx| {
        h.card
            .update(cx, |card, _| card.advance_clock(PAST_THE_HOLD))
    });
    press(cx, handle, "a");
    assert_eq!(answered(&answers), 0, "one press of «always» answered");
    let marked = harness.read_with(cx, |h, cx| h.card.read(cx).confirming());
    assert_eq!(marked, Some(CardAction::AllowAlways));
    press(cx, handle, "a");
    assert_eq!(answered(&answers), 1, "the second press answers once");
    let keeps_rule = match &answers.borrow()[0].action {
        SessionAction::Answer(answer) => answer.answer.suggestion.is_some(),
        _ => false,
    };
    assert!(keeps_rule, "the answer is «always»");
}

#[gpui_kit::test]
fn the_next_request_takes_focus_off_a_lasting_button(cx: &mut TestAppContext) {
    let (handle, harness, answers) = open(cx, vec![permission("a1", "a"), permission("a2", "a")]);
    // Focus on «always», then refuse the first request by its digit.
    cx.update_window(handle, |_, window, cx| {
        let always = harness
            .read(cx)
            .card
            .read(cx)
            .button_focus(CardAction::AllowAlways)
            .cloned()
            .expect("the always button");
        window.focus(&always, cx);
        window.render_frame(cx);
    })
    .expect("the window");
    harness.update(cx, |h, cx| {
        h.card
            .update(cx, |card, _| card.advance_clock(PAST_THE_HOLD))
    });
    press(cx, handle, "1");
    assert_eq!(answered(&answers), 1);
    let sent = answers.borrow()[0].request;
    // The engine takes it and closes the request: the next one shows.
    cx.update_window(handle, |_, window, cx| {
        let card = harness.read(cx).card.clone();
        card.update(cx, |card, cx| {
            card.answer_done(sent, Ok(()), window, cx);
            card.on_closed(
                &session("a"),
                &RequestId("a1".to_owned()),
                RequestClosed::Answered,
                window,
                cx,
            );
        });
        window.render_frame(cx);
    })
    .expect("the window");
    let (on_card, on_always) = cx
        .update_window(handle, |_, window, cx| {
            let card = harness.read(cx).card.read(cx);
            (
                card.focus().is_focused(window),
                card.button_focus(CardAction::AllowAlways)
                    .is_some_and(|always| always.is_focused(window)),
            )
        })
        .expect("the window");
    assert!(!on_always, "focus stayed on «always» for the next request");
    assert!(on_card, "focus went to the card itself");
    let shown = harness.read_with(cx, |h, cx| h.card.read(cx).shown.clone());
    assert_eq!(shown, Some(RequestId("a2".to_owned())));
}

#[test]
fn the_harness_request_offers_always() {
    let request = permission("a1", "a");
    assert_eq!(crate::requests::answer::remember_options(&request).len(), 1);
}

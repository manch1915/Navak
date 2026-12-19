use super::*;

fn start(state: &mut State, id: u64) -> DictationRequest {
    state
        .toggle(|| Ok((NonZeroU64::new(id).unwrap(), DictationModel::Small)))
        .unwrap()
}

#[test]
fn release_while_opening_stops_immediately_and_drops_a_late_start_ack() {
    let mut state = State::Idle;
    let take = NonZeroU64::new(1).unwrap();
    let begin = start(&mut state, take.get());
    assert_eq!(
        begin,
        DictationRequest::Start {
            take,
            model: DictationModel::Small
        }
    );
    let finish = state.toggle(|| unreachable!()).unwrap();
    assert_eq!(finish, DictationRequest::Finish { take });
    assert!(state.answer(request_id(begin), DictationReply::Recording) == Outcome::None);
    assert_eq!(state, State::Finishing(take));
    assert!(state.answer(request_id(finish), DictationReply::Cancelled) == Outcome::None);
    assert_eq!(state, State::Idle);
}

#[test]
fn a_cancelled_take_cannot_revive_or_replace_its_successor() {
    let mut state = State::Idle;
    let take = NonZeroU64::new(1).unwrap();
    let begin = start(&mut state, take.get());
    assert_eq!(state.cancel(), Some(DictationRequest::Cancel { take }));
    let next = start(&mut state, 2);
    for (op, reply) in [
        (begin, DictationReply::Recording),
        (
            DictationRequest::Finish { take },
            DictationReply::Finished {
                text: "late".into(),
            },
        ),
    ] {
        assert!(state.answer(request_id(op), reply) == Outcome::None);
    }
    state.answer(request_id(next), DictationReply::Recording);
    assert_eq!(state, State::Recording(NonZeroU64::new(2).unwrap()));
}

#[test]
fn a_phrase_returns_once_and_silence_does_nothing() {
    for text in ["", " \n ", "слова"] {
        let mut state = State::Idle;
        let begin = start(&mut state, 9);
        state.answer(request_id(begin), DictationReply::Recording);
        let finish = state.toggle(|| unreachable!()).unwrap();
        assert!(state.toggle(|| unreachable!()).is_none());
        let reply = DictationReply::Finished { text: text.into() };
        let out = state.answer(request_id(finish), reply.clone());
        assert!(
            out == if text.trim().is_empty() {
                Outcome::None
            } else {
                Outcome::Insert(text.into())
            }
        );
        assert!(state.answer(request_id(finish), reply) == Outcome::None);
    }
}

#[gpui_kit::test]
fn the_field_keeps_a_phrase_at_the_caret_and_rejects_late_finishes(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::composer::Press;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, WindowOptions};
    use navak_core::model::{SessionId, SessionState};

    cx.update(gpui_kit::init);
    let (handle, field) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            crate::theme::install(
                crate::theme::embedded_themes().unwrap(),
                crate::theme::ThemeChoice::Dark,
                crate::theme::Density::default(),
                window.appearance(),
                cx,
            );
            cx.new(|cx| {
                let mut field =
                    ComposerView::new(crate::i18n::Language::Russian.strings(), window, cx);
                field.extras = crate::composer_view::attachments::Extras::default();
                field.connect_dictation(Controls::new(SelectedModel::for_test(
                    DictationModel::Small,
                )));
                field
            })
        })
        .unwrap()
    });
    let session = |id: &str| Some((SessionId(id.to_owned()), SessionState::Idle));
    let take = |id| NonZeroU64::new(id).unwrap();
    let finish = |id| request_id(DictationRequest::Finish { take: take(id) });
    let phrase = || DictationReply::Finished {
        text: "ёж".into()
    };
    cx.update_window(handle, |_, window, cx| {
        field.update(cx, |field, cx| {
            field.set_session(session("one"), window, cx);
            field.type_text("АБ", window, cx);
            field.input.update(cx, |input, cx| {
                input.set_selected_range_with_direction(2..2, false, cx)
            });
            field.toggle_dictation(window, cx);
            field.toggle_dictation(window, cx);
            field.dictation_answer(finish(1), phrase(), window, cx);
            assert_eq!(field.input.read(cx).value().as_ref(), "АёжБ");
            assert!(!field.is_sending());
            field.toggle_dictation(window, cx);
        });
        window.render_frame(cx);
        window.press("escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        field.update(cx, |field, cx| {
            assert_eq!(field.voice, State::Idle);
            field.dictation_answer(finish(2), phrase(), window, cx);
            field.toggle_dictation(window, cx);
            field.toggle_dictation(window, cx);
            field.set_session(session("two"), window, cx);
            field.set_session(session("one"), window, cx);
            field.dictation_answer(finish(3), phrase(), window, cx);
            assert_eq!(field.input.read(cx).value().as_ref(), "АёжБ");
            field.toggle_dictation(window, cx);
            field.toggle_dictation(window, cx);
            field.submit(Press::Enter, window, cx);
            field.dictation_answer(finish(4), phrase(), window, cx);
            assert!(field.is_sending());
            assert_eq!(field.input.read(cx).value().as_ref(), "АёжБ");
        });
    })
    .unwrap();
}

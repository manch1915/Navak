//! Synthetic snapshots and GPUI's in-memory test window.

use super::*;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{TestAppContext, WindowOptions};
use navak_plugins::FieldNode;
use std::{cell::RefCell, rc::Rc};

#[test]
fn accessible_control_names_use_labels_and_a_nonempty_fallback() {
    assert_eq!(control_name("Save draft", "save"), "Save draft");
    assert_eq!(control_name("  ", "save"), "save");
    assert_eq!(control_name("", "subject"), "subject");
}

#[gpui_kit::test]
fn tab_from_field_and_keyboard_button_activation_emit_the_current_values(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let (window, panel) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            crate::theme::install(
                crate::theme::embedded_themes().unwrap(),
                crate::theme::ThemeChoice::Dark,
                crate::theme::Density::default(),
                window.appearance(),
                cx,
            );
            let tree = PanelTree {
                node_count: 3,
                root: Node::List {
                    children: vec![
                        Node::Field(FieldNode {
                            id: "name".into(),
                            label: "Name".into(),
                            value: String::new(),
                            placeholder: None,
                        }),
                        Node::Button {
                            action: "save".into(),
                            label: "Save".into(),
                            payload: "draft".into(),
                        },
                    ],
                },
            };
            PluginPanel::new_card(tree, navak_redact::Lang::En, window, cx).unwrap()
        })
        .unwrap()
    });

    cx.update_window(window, |_, window, cx| {
        let captured = seen.clone();
        cx.subscribe(&panel, move |_, event: &PanelAction, _| {
            captured.borrow_mut().push(event.clone())
        })
        .detach();
        let field = &panel.read(cx).fields["name"].input;
        window.focus(&field.read(cx).focus_handle(cx), cx);
        window.render_frame(cx);
        assert_eq!(window.find(("plugin-field", 1usize)).label(), Some("Name"));
        assert_eq!(window.find(("plugin-action", 2usize)).label(), Some("Save"));
        window.input("a", cx);
    })
    .unwrap();
    for key in ["tab", "shift-tab", "tab", "enter", "space"] {
        cx.update_window(window, |_, window, cx| window.press(key, cx))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }
    let expected = PanelAction {
        action: "save".into(),
        payload: "draft".into(),
        fields: BTreeMap::from([("name".into(), "a".into())]),
    };
    assert!(*seen.borrow() == [expected.clone(), expected]);
}

#[gpui_kit::test]
fn late_fingerprints_remask_cached_content_and_only_safe_edits_leave_the_window(
    cx: &mut TestAppContext,
) {
    use crate::secrets::Known;
    use navak_redact::{Fingerprints, KnownSecrets, Lang};
    use std::sync::Arc;

    const SAMPLE: &str = "sample-panel-private-31415";
    cx.update(gpui_kit::init);
    let (handle, panel) = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
            crate::theme::install(
                crate::theme::embedded_themes().unwrap(),
                crate::theme::ThemeChoice::Light,
                crate::theme::Density::default(),
                window.appearance(),
                cx,
            );
            let field = |id: &str, value: &str| {
                Node::Field(FieldNode {
                    id: id.into(),
                    label: SAMPLE.into(),
                    value: value.into(),
                    placeholder: Some(SAMPLE.into()),
                })
            };
            let children = vec![
                Node::Text {
                    text: SAMPLE.into(),
                },
                Node::Heading {
                    text: SAMPLE.into(),
                },
                field("first", SAMPLE),
                field("second", "initial"),
                field("third", ""),
                Node::Button {
                    action: "save".into(),
                    label: SAMPLE.into(),
                    payload: "draft".into(),
                },
                Node::Button {
                    action: "submit".into(),
                    label: "Submit".into(),
                    payload: SAMPLE.into(),
                },
            ];
            PluginPanel::new_card(
                PanelTree {
                    node_count: 1 + children.len(),
                    root: Node::Row { children },
                },
                Lang::En,
                window,
                cx,
            )
            .unwrap()
        })
        .unwrap()
    });

    cx.update_window(handle, |_, window, cx| {
        let edited = panel.read(cx).fields["second"].input.clone();
        edited.update(cx, |input, cx| input.set_value("local edit", window, cx));
        let prints = Fingerprints::build(&KnownSecrets::from_values([SAMPLE]), [91; 32]);
        cx.set_global(Redaction {
            on: true,
            known: Some(Arc::new(Known::new(prints, false))),
        });
        // Recheck on activation even before the next frame or observer delivery.
        assert!(panel.read(cx).action("submit", SAMPLE, cx).is_none());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let state = panel.read(cx);
        let Node::Row { children } = &state.shown else { panic!("expected row"); };
        let Node::Text { text } = &children[0] else { panic!("expected text"); };
        assert!(!text.is_empty() && !text.contains(SAMPLE));
        assert_eq!(window.find(("plugin-text", 1usize)).value(), Some(text.as_str()));
        assert!(matches!(&children[1], Node::Heading { text } if !text.is_empty() && !text.contains(SAMPLE)));
        for index in [3,4,5] {
            let field = window.find(("plugin-field", index as usize));
            assert!(field.label().is_some_and(|label| !label.is_empty() && !label.contains(SAMPLE)));
            assert!(field.placeholder().is_some_and(|hint| !hint.contains(SAMPLE)));
        }
        let button = window.find(("plugin-action", 6usize));
        assert!(button.label().is_some_and(|label| !label.is_empty() && !label.contains(SAMPLE)));
        assert_eq!(window.find(("plugin-action", 7usize)).disabled(), Some(true));
        let safe = state.action("save", "draft", cx).expect("safe action");
        assert!(!safe.fields.contains_key("first"));
        assert_eq!(safe.fields["second"], "local edit");
        assert!(state.fields["first"].input.read(cx).value().is_empty());
    }).unwrap();
}

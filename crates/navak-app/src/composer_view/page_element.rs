use std::ops::Range;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InlineToken, InlineTokenContext, InputToken};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, IconName, Sizable as _, h_flex};
use gpui_kit::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, WeakEntity,
    Window, div,
};
use navak_core::model::SessionId;
use navak_ipc::PreviewPickedElement;

use super::ComposerView;
use crate::i18n::ComposerStrings;

pub(super) fn token_id(element: &PreviewPickedElement) -> String {
    if element.has_details()
        && let Ok(json) = serde_json::to_string(element)
    {
        return format!("page-element-json:{json}");
    }
    let mut id = format!(
        "page-element:{} {}",
        element.tag(),
        element.structural_selector()
    );
    if let Some(inner) = element.inner() {
        id.push('|');
        id.push_str(inner);
    }
    id
}

pub(super) fn from_token(id: &str) -> Option<PreviewPickedElement> {
    if let Some(json) = id.strip_prefix("page-element-json:") {
        return serde_json::from_str(json).ok();
    }
    let (tag, rest) = id.strip_prefix("page-element:")?.split_once(' ')?;
    let json = match rest.split_once('|') {
        Some((selector, inner)) => {
            serde_json::json!({"tag":tag, "selector":selector, "inner":inner})
        }
        None => serde_json::json!({"tag":tag, "selector":rest}),
    };
    serde_json::from_value(json).ok()
}

fn project_name(
    element: &mut PreviewPickedElement,
    token_id: &str,
    grants: Option<&std::collections::VecDeque<(String, u64)>>,
    known: Option<&crate::secrets::Known>,
) {
    let current = known.filter(|fingerprints| {
        grants.is_some_and(|names| {
            names
                .iter()
                .any(|(id, reviewed)| id == token_id && *reviewed == fingerprints.generation())
        })
    });
    element.mask_selector(|name| {
        current.is_some_and(|fingerprints| fingerprints.find(name).is_empty())
    });
}

pub(super) fn renderer(
    field: WeakEntity<ComposerView>,
    session: Option<SessionId>,
    sent: u64,
    strings: &'static ComposerStrings,
) -> impl Fn(&InlineTokenContext, &mut Window, &mut App) -> AnyElement {
    move |context, _, cx| {
        let chip = InputToken::new(context);
        let token = context.token();
        let Some(mut element) = from_token(token.id()) else {
            return chip.into_any_element();
        };
        let Some(session) = session.clone() else {
            return chip.into_any_element();
        };
        if element.has_named_selector() {
            let owner = field.upgrade();
            let known = crate::secrets::Redaction::known(cx);
            project_name(
                &mut element,
                token.id(),
                owner.as_ref().map(|field| &field.read(cx).pick_names),
                known.as_deref(),
            );
        }
        let tag = element.tag();
        let selector = element.selector();
        let label = SharedString::from(format!("{} <{tag}> · {selector}", strings.page_element));
        let mut name = element.chip_label();
        if element.has_details() {
            name.push_str(" · CSS ");
            match element.computed_styles() {
                Some(styles) if !styles.is_empty() => {
                    let shown: Vec<_> = styles
                        .iter()
                        .map(|(key, value)| format!("{key}: {value}"))
                        .collect();
                    name.push_str(&shown.join(", "));
                }
                _ => name.push('—'),
            }
        }
        let name = SharedString::from(name);
        let remove = SharedString::from(format!(
            "{} <{tag}> · {selector}",
            strings.remove_page_element
        ));
        let range = context.range();
        let token = token.clone();
        let field = field.clone();
        let start = range.start;
        h_flex()
            .max_w(context.available_width())
            .h(context.line_height())
            .child(
                div()
                    .id(("composer-page-element", start))
                    .min_w_0()
                    .overflow_hidden()
                    .role(gpui_kit::Role::Label)
                    .aria_label(label.clone())
                    .aria_value(label)
                    .aria_description(name.clone())
                    .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
                    .child(chip)
                    .test_support(),
            )
            .child(
                Button::new(("composer-page-element-remove", start))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tab_stop(true)
                    .accessibility_label(remove.clone())
                    .tooltip(remove)
                    .disabled(context.is_disabled() || context.is_readonly())
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = field.update(cx, |field, cx| {
                            field.remove_page_element(&session, sent, &range, &token, window, cx)
                        });
                    }),
            )
            .into_any_element()
    }
}

impl ComposerView {
    pub(super) fn remove_page_element(
        &mut self,
        session: &SessionId,
        sent: u64,
        range: &Range<usize>,
        token: &InlineToken,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session() != Some(session) || self.sent_count() != sent || !self.editable(cx) {
            return false;
        }
        let removed = self.input.update(cx, |input, cx| {
            // Recheck the rendered occurrence: edits may already have moved or removed this token.
            if !input
                .tokens()
                .iter()
                .any(|span| span.range() == *range && span.token() == token)
            {
                return false;
            }
            let selection = input.selected_range();
            let reversed = input.cursor() == selection.start;
            input.set_selected_range(range.clone(), cx);
            input.replace("", window, cx);
            let after = |at: usize| {
                if at <= range.start {
                    at
                } else {
                    at.saturating_sub(range.len()).max(range.start)
                }
            };
            input.set_selected_range_with_direction(
                after(selection.start)..after(selection.end),
                reversed,
                cx,
            );
            input.focus(window, cx);
            true
        });
        if removed {
            self.changed(cx);
            self.follow(cx);
            cx.notify();
        }
        removed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use navak_redact::{Fingerprints, KnownSecrets};

    #[test]
    fn a_restored_view_or_a_changed_fingerprint_set_only_shows_the_structural_path() {
        let pick: PreviewPickedElement = serde_json::from_value(serde_json::json!({
            "tag":"main","selector":":root","details":{"selector":r"#fixture\3a name",
            "html":"<main></main>","html_truncated":false,"computed":null}
        }))
        .unwrap();
        let token = token_id(&pick);
        let prints = |values: &[&str]| {
            crate::secrets::Known::new(
                Fingerprints::build(&KnownSecrets::from_values(values.iter().copied()), [7; 32]),
                true,
            )
        };
        let public = prints(&[]);
        let private = prints(&["fixture:name"]);
        let retired = prints(&[]);
        let grants = [(token.clone(), public.generation())].into();
        let show = |grants, known| {
            let mut shown = pick.clone();
            project_name(&mut shown, &token, grants, known);
            shown.selector().to_owned()
        };
        assert_eq!(show(Some(&grants), Some(&public)), pick.selector());
        assert_eq!(show(None, Some(&public)), ":root");
        let missing = [(token.clone(), 0)].into();
        assert_eq!(show(Some(&missing), None), ":root");
        assert_eq!(show(Some(&grants), Some(&private)), ":root");
        assert_eq!(show(Some(&grants), Some(&retired)), ":root");
    }
}

//! Owner consent and a QR rendered from the engine's matrix.
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Bounds, Context, Div, Entity, IntoElement, ParentElement as _, Styled as _, canvas, div, fill,
    point, px, rgb, size,
};
use navak_ipc::{PairingOffered, PairingScope};

use super::pairing::{Choice, Permission, Step};
use super::{Action, Page};
use crate::requests::display::label;
use crate::settings_view::SettingsView;
use crate::settings_view::section::SectionCx;
use crate::theme::{TextRoleStyle as _, px_rems};

/// Snap module edges to physical pixels, including at fractional OS scaling.
/// Keep a four-module white border in both application themes.
fn qr(offer: &PairingOffered) -> impl IntoElement + use<> {
    let modules = offer.qr_modules.clone();
    let w = usize::from(offer.qr_width);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let scale = window.scale_factor();
            let cell = (f32::from(bounds.size.width) * scale / (w + 8) as f32).floor();
            let margin = (f32::from(bounds.size.width) * scale - cell * w as f32) / 2.0;
            let x0 = (f32::from(bounds.origin.x) * scale + margin).round();
            let y0 = (f32::from(bounds.origin.y) * scale + margin).round();
            window.paint_quad(fill(bounds, rgb(0xffffff)));
            for (y, row) in modules.chunks_exact(w).enumerate() {
                let mut col = 0;
                while col < w {
                    if !row[col] {
                        col += 1;
                        continue;
                    }
                    let left = col;
                    while col < w && row[col] {
                        col += 1;
                    }
                    window.paint_quad(fill(
                        Bounds::new(
                            point(
                                px((x0 + left as f32 * cell) / scale),
                                px((y0 + y as f32 * cell) / scale),
                            ),
                            size(px((col - left) as f32 * cell / scale), px(cell / scale)),
                        ),
                        rgb(0),
                    ));
                }
            }
        },
    )
    .flex_none()
    .size(px(196.))
}

pub(super) fn render(page: &Entity<Page>, scx: &SectionCx, cx: &mut Context<SettingsView>) -> Div {
    let p = page.read(cx);
    let opts = p.actions();
    let pair = &p.pairing;
    let t = scx.tokens;
    let s = &scx.strings.settings.devices.pair;
    let button = |id: &'static str,
                  choice: Choice,
                  title: &'static str,
                  ico: IconName,
                  selected: Option<bool>| {
        let action = Action::Pair(choice);
        let at = opts.iter().position(|a| a == &action);
        let spoken = match selected {
            None => title.to_owned(),
            Some(on) => format!("{title} · {}", if on { s.on } else { s.off }),
        };
        let page = page.clone();
        let control = Button::new(id)
            .small()
            .ghost()
            .icon(Icon::new(ico))
            .label(title)
            .accessibility_label(spoken)
            .disabled(at.is_none())
            .when_some(at, |b, i| {
                b.on_click(cx.listener(move |view, _, window, cx| {
                    if page.read(cx).actions().get(i) == Some(&action) {
                        view.activate_option(i, window, cx);
                    }
                }))
            });
        div()
            .rounded(t.radius.md)
            .border_1()
            .border_color(if at.is_some_and(|i| scx.focused(i)) {
                t.border.focus
            } else {
                gpui_kit::transparent_black()
            })
            .child(control)
    };
    let tools = || h_flex().items_center().flex_wrap().gap(px_rems(4));
    let content = || v_flex().w_full().min_w_0().gap(px_rems(6));
    let hint = |value: String| {
        div()
            .text_role(t.font.caption)
            .text_color(t.text.secondary)
            .child(value)
    };
    let origin = pair.origin.clone().unwrap_or_default();
    let back = || {
        button(
            "pair-back",
            Choice::Back,
            s.back,
            IconName::ChevronLeft,
            None,
        )
    };
    let retry = || {
        button(
            "pair-new",
            Choice::Add(origin.clone()),
            s.retry,
            IconName::RefreshCw,
            None,
        )
    };
    let seconds = pair.remaining();
    let deadline = || {
        hint(format!(
            "{} {}:{:02}",
            s.expires,
            seconds / 60,
            seconds % 60
        ))
    };
    let failure = || hint(s.failed.to_owned());
    let body = match &pair.step {
        Step::List => content()
            .child(
                tools()
                    .child(button(
                        "pair-add",
                        Choice::Add(origin.clone()),
                        s.add,
                        IconName::Plus,
                        None,
                    ))
                    .when(!origin.is_empty(), |r| r.child(hint(origin.clone()))),
            )
            .when(pair.failed, |v| v.child(failure()))
            .when(!pair.failed && pair.loaded && origin.is_empty(), |v| {
                v.child(hint(s.disabled.into()))
            }),
        Step::Starting => content()
            .child(hint(s.start.into()))
            .child(tools().child(back())),
        Step::Scan(offer) if pair.current() && !pair.failed => content()
            .child(div().text_role(t.font.strong).child(s.scan))
            .child(
                tools().gap(px_rems(16)).child(qr(offer)).child(
                    v_flex()
                        .flex_1()
                        .min_w(px_rems(160))
                        .gap(px_rems(8))
                        .child(hint(s.manual.into()))
                        .child(
                            div()
                                .text_role(t.font.strong)
                                .child(format!("{origin}/pair")),
                        )
                        .child(deadline())
                        .child(tools().child(button(
                            "pair-copy",
                            Choice::Copy(offer.id.clone()),
                            if pair.copied { s.copied } else { s.copy },
                            IconName::Copy,
                            None,
                        ))),
                ),
            )
            .child(tools().child(back())),
        Step::Review {
            name,
            grant,
            matched,
            risk,
        } if pair.current() && !pair.failed => {
            let check = |id, p, text, checked| {
                button(
                    id,
                    Choice::Toggle(grant.clone(), p),
                    text,
                    if checked {
                        IconName::SquareCheck
                    } else {
                        IconName::Square
                    },
                    Some(checked),
                )
            };
            let fp = label(&grant.key_fingerprint, 96);
            let code = label(&grant.check_code, 8);
            let approvals = grant.scopes.contains(&PairingScope::Approve);
            content()
                .child(div().text_role(t.font.strong).child(label(name, 80)))
                .child(hint(format!("{} · {fp}", s.key)))
                .child(
                    tools()
                        .gap(px_rems(12))
                        .child(div().text_role(t.font.title).child(code))
                        .child(div().text_role(t.font.strong).child(s.compare))
                        .child(deadline()),
                )
                .child(
                    div()
                        .text_role(t.font.caption)
                        .text_color(t.text.secondary)
                        .child(s.permissions),
                )
                .child(
                    tools()
                        .child(check(
                            "pair-read",
                            Permission::Read,
                            s.rights[0],
                            grant.scopes.contains(&PairingScope::Read),
                        ))
                        .child(check(
                            "pair-send",
                            Permission::Send,
                            s.rights[1],
                            grant.scopes.contains(&PairingScope::Send),
                        ))
                        .child(check(
                            "pair-approve",
                            Permission::Approve,
                            s.rights[2],
                            approvals,
                        )),
                )
                .when(approvals, |v| {
                    v.child(tools().child(check("pair-risk", Permission::Risk, s.risk, *risk)))
                })
                .child(tools().child(check(
                    "pair-match",
                    Permission::Match,
                    s.match_codes,
                    *matched,
                )))
                .child(
                    tools()
                        .child(button(
                            "pair-refuse",
                            Choice::Refuse(grant.id.clone()),
                            s.refuse,
                            IconName::Close,
                            None,
                        ))
                        .child(button(
                            "pair-confirm",
                            Choice::Confirm(grant.clone()),
                            s.confirm,
                            IconName::Check,
                            None,
                        )),
                )
        }
        Step::Review { grant, .. } => content()
            .child(if pair.failed {
                failure()
            } else {
                hint(s.ended.into())
            })
            .child(tools().child(button(
                "pair-refuse",
                Choice::Refuse(grant.id.clone()),
                s.refuse,
                IconName::Close,
                None,
            ))),
        Step::Scan(_) => content()
            .child(if pair.failed {
                failure()
            } else {
                hint(s.ended.into())
            })
            .child(tools().child(back())),
        Step::Permitted => content()
            .child(div().text_role(t.font.strong).child(s.permitted))
            .child(tools().child(back())),
        Step::Ended => content()
            .child(if pair.failed || pair.write_failed {
                failure()
            } else {
                hint(s.ended.into())
            })
            .child(tools().child(back()).child(retry())),
    };
    body.when(
        pair.write_failed && !pair.failed && !matches!(pair.step, Step::Ended),
        |b| b.child(failure()),
    )
}

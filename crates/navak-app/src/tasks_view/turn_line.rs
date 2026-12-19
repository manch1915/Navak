//! The compact figures under a turn. The keyboard cursor spells them out.
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{Div, ParentElement as _, Styled as _, div};
use navak_core::event::TurnSummary;

use super::strings::TasksStrings;
use crate::feed::turn_summary::TurnDigest;
use crate::feed_view::ink::Ink;
use crate::i18n::{FeedStrings, group_digits};
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};
use crate::ui::figure;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Measure {
    Calls,
    Errors,
    Files,
    Tokens,
}

impl Measure {
    fn counts(d: &TurnDigest) -> impl Iterator<Item = (Self, u64)> {
        let nonzero = |n: u32| (n != 0).then_some(u64::from(n));
        [
            (Self::Calls, nonzero(d.tool_calls)),
            (Self::Errors, nonzero(d.tool_errors)),
            (Self::Files, nonzero(d.files)),
            (Self::Tokens, d.tokens),
        ]
        .into_iter()
        .filter_map(|(kind, count)| count.map(|count| (kind, count)))
    }

    fn icon(self) -> IconName {
        match self {
            Self::Calls => IconName::Wrench,
            Self::Errors => IconName::CircleAlert,
            Self::Files => IconName::Files,
            Self::Tokens => IconName::Layers,
        }
    }

    fn label(self, fs: &FeedStrings, s: &TasksStrings, count: u64) -> String {
        let forms = match self {
            Self::Calls => s.calls,
            Self::Errors => s.errors,
            Self::Files => s.files,
            Self::Tokens => s.tokens,
        };
        fs.count(count, forms).replacen(' ', "\u{a0}", 1)
    }
}

fn outcome(fs: &FeedStrings, d: &TurnDigest) -> &'static str {
    if d.completed {
        fs.turn_done
    } else {
        fs.turn_failed
    }
}

fn elapsed(fs: &FeedStrings, summary: &TurnSummary) -> String {
    let seconds = summary.duration_ms as f64 / 1000.;
    format!(
        "{}\u{a0}{}",
        format!("{seconds:.1}").replace('.', fs.decimal),
        fs.seconds
    )
}

/// How the turn ended with its time, then its counts and failed calls apart.
pub fn turn_parts(
    fs: &FeedStrings,
    s: &TasksStrings,
    summary: &TurnSummary,
    d: &TurnDigest,
) -> (String, String, Option<String>) {
    let lead = format!("{} · {}", outcome(fs, d), elapsed(fs, summary));
    let mut rest = Vec::new();
    let mut errors = None;
    for (kind, count) in Measure::counts(d) {
        let label = kind.label(fs, s, count);
        if kind == Measure::Errors {
            errors = Some(label);
        } else {
            rest.push(label);
        }
    }
    if d.partial {
        rest.push(s.partial.to_owned());
    }
    (lead, rest.join(" · "), errors)
}

/// The full text of a turn's outcome and figures, in reading order.
pub fn turn_line(
    fs: &FeedStrings,
    s: &TasksStrings,
    summary: &TurnSummary,
    d: &TurnDigest,
) -> String {
    let mut words = vec![outcome(fs, d).to_owned(), elapsed(fs, summary)];
    words.extend(Measure::counts(d).map(|(kind, count)| kind.label(fs, s, count)));
    if d.partial {
        words.push(s.partial.to_owned());
    }
    words.join(" · ")
}

pub(super) fn render(
    fs: &FeedStrings,
    s: &TasksStrings,
    summary: &TurnSummary,
    d: &TurnDigest,
    t: &NavakTokens,
    focused: bool,
) -> Div {
    let ink = Ink::of(t);
    let (mark, color) = if d.completed {
        (IconName::CircleCheck, ink.text2)
    } else {
        (IconName::CircleX, ink.red)
    };
    let time = elapsed(fs, summary);
    let lead = format!("{} · {time}", outcome(fs, d));
    let figures = h_flex()
        .w_full()
        .min_h(px_rems(19))
        .gap_x(px_rems(14))
        .gap_y(px_rems(2))
        .flex_wrap()
        .items_center()
        .text_size(px_rems(13))
        .line_height(px_rems(19))
        .tabular_figures()
        .child(figure(
            mark,
            lead,
            (d.completed && !focused).then_some(time),
            color,
        ))
        .children(Measure::counts(d).map(|(kind, count)| {
            let failed = kind == Measure::Errors;
            figure(
                kind.icon(),
                kind.label(fs, s, count),
                (!focused && !failed).then(|| group_digits(count)),
                if failed { ink.red } else { ink.muted },
            )
        }))
        .when(d.partial, |row| {
            row.child(div().text_color(ink.muted).child(s.partial))
        });
    v_flex()
        .w_full()
        .gap(px_rems(10))
        .child(figures)
        .child(div().h(px_rems(1)).w_full().bg(ink.line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    #[test]
    fn a_reported_zero_has_a_token_figure_and_an_unknown_total_has_none() {
        let empty = TurnDigest::default();
        assert!(Measure::counts(&empty).next().is_none());
        let reported = TurnDigest {
            tokens: Some(0),
            ..empty
        };
        let figures: Vec<_> = Measure::counts(&reported)
            .map(|(kind, count)| (kind.icon(), count))
            .collect();
        assert_eq!(figures, [(IconName::Layers, 0)]);
    }

    #[test]
    fn the_token_figure_has_an_inflected_name_in_each_language() {
        for (language, n, expected) in [
            (Language::English, 1, "1\u{a0}token"),
            (Language::English, 2, "2\u{a0}tokens"),
            (Language::Russian, 1, "1\u{a0}токен"),
            (Language::Russian, 2, "2\u{a0}токена"),
            (Language::Russian, 5, "5\u{a0}токенов"),
        ] {
            let strings = language.strings();
            assert_eq!(
                Measure::Tokens.label(&strings.feed, &strings.tasks, n),
                expected
            );
        }
    }
}

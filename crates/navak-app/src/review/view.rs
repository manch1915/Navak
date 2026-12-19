//! The check by two agents as the changes panel draws it: a card in
//! place of the diff with the session's earlier checks, the estimate and
//! its two-press start, the run's progress and the report. The model is
//! [`super::Review`]; the keys and clicks here only call it.
//!
//! Keys (`docs/KEYS.md`): `Ctrl+Alt+V` asks for an estimate (over a shown
//! estimate it presses the start); on the card `↑↓` move, `Enter` opens a
//! run or presses the start, `Delete` cancels a run, `Esc` goes back.
//! `Enter` is read by the key handler, not bound: a binding would turn a
//! held key's repeats into fresh presses.

use std::ops::Range;
use std::time::Instant;

use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, Context, Div, Hsla, InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    uniform_list,
};
use navak_core::model::AgentKind;
use navak_ipc::{
    FindingStatus, NoteKind, ReviewDiff, ReviewFinding, ReviewProviders, ReviewRun, ReviewSide,
    ReviewState, Verdict,
};

use super::strings::ReviewStrings;
use super::{Problem, Step, Watched};
use crate::changes_view::{ChangesCommand, ChangesView};
use crate::engine::{PanelRequest, ReviewRefusal};
use crate::i18n::Strings;
use crate::panel_frame as frame;
use crate::sidebar::WINDOW_CONTEXT;
use crate::switches_view::agent_name;
use crate::theme::{ActiveTokens as _, NavakTokens, TextRoleStyle as _, mono_font, px_rems};

gpui_kit::actions!(
    review,
    [
        /// Asks what a check of the session's changes by two agents would
        /// take; over a shown estimate, presses its start.
        CheckWithTwoAgents,
        /// Cancels the check that runs on the card.
        CancelCheck,
        /// The next row of the card.
        CheckNext,
        /// The previous row of the card.
        CheckPrevious,
        /// Back: from an estimate or a report to the list, from the list
        /// the card closes.
        CheckBack,
    ]
);

/// Key context of the card while it holds focus.
pub const REVIEW_CONTEXT: &str = "TwoAgentCheck";

/// Findings shown before their list scrolls.
const VISIBLE_FINDINGS: usize = 6;

/// Every binding of the card.
pub fn bindings() -> Vec<KeyBinding> {
    let card = Some(REVIEW_CONTEXT);
    vec![
        KeyBinding::new("ctrl-alt-v", CheckWithTwoAgents, Some(WINDOW_CONTEXT)),
        KeyBinding::new("down", CheckNext, card),
        KeyBinding::new("up", CheckPrevious, card),
        KeyBinding::new("delete", CancelCheck, card),
        KeyBinding::new("escape", CheckBack, card),
    ]
}

/// The position of `kind` in [`ReviewStrings::note_words`].
pub fn note_index(kind: NoteKind) -> usize {
    match kind {
        NoteKind::AgentFailed => 0,
        NoteKind::TimedOut => 1,
        NoteKind::TooLarge => 2,
        NoteKind::Unparsable => 3,
        NoteKind::OutsideDiff => 4,
        NoteKind::Malformed => 5,
        NoteKind::OverLimit => 6,
        NoteKind::UnknownFinding => 7,
        NoteKind::InvalidWithoutEvidence => 8,
        NoteKind::RequestsRefused => 9,
        NoteKind::Other => 10,
        NoteKind::ProviderIncompatible => 11,
    }
}

/// The verdict's badge: a mark and a word, so it reads without colour.
pub fn verdict_label(s: &ReviewStrings, verdict: Option<Verdict>) -> &'static str {
    match verdict {
        Some(Verdict::Valid) => s.verdict_valid,
        Some(Verdict::Invalid) => s.verdict_invalid,
        Some(Verdict::Unclear) => s.verdict_unclear,
        None => s.verdict_none,
    }
}

/// A run's state in words.
pub fn state_text(s: &ReviewStrings, state: ReviewState) -> &'static str {
    match state {
        ReviewState::Running => s.state_running,
        ReviewState::Done => s.state_done,
        ReviewState::Partial => s.state_partial,
        ReviewState::Failed => s.state_failed,
        ReviewState::Cancelled => s.state_cancelled,
        ReviewState::Other => s.state_other,
    }
}

/// Which diff, in words.
pub fn target_text(s: &ReviewStrings, target: ReviewDiff) -> &'static str {
    match target {
        ReviewDiff::Unstaged => s.target_unstaged,
        ReviewDiff::Staged => s.target_staged,
        ReviewDiff::Base => s.target_base,
    }
}

/// What went wrong, in words.
pub fn problem_text(strings: &Strings, problem: Problem) -> String {
    let s = &strings.review;
    match problem {
        Problem::ChoiceChanged => s.choice_changed.to_owned(),
        Problem::Refused(refusal) => match refusal {
            ReviewRefusal::Unsupported => s.err_unsupported,
            ReviewRefusal::Gone => s.err_gone,
            ReviewRefusal::Changed => s.err_changed,
            ReviewRefusal::Limit => s.err_limit,
            ReviewRefusal::TooLarge => s.err_too_large,
            ReviewRefusal::Empty => s.err_empty,
            ReviewRefusal::NotARepository => s.err_not_a_repository,
            ReviewRefusal::AgentMissing => s.err_agent_missing,
        }
        .to_owned(),
        Problem::Failed(crate::engine::ActionError::Unknown) => s.err_unsure.to_owned(),
        Problem::Failed(error) => s.err_failed.replace(
            "{reason}",
            crate::side_panel::view::reason(&strings.panels, error),
        ),
        Problem::NoSession => s.err_no_session.to_owned(),
    }
}

/// Where a running check is, in words.
pub fn progress_text(strings: &Strings, watched: &Watched) -> String {
    let s = &strings.review;
    match watched.working() {
        Some(agent) => s
            .running
            .replace("{round}", &watched.round().to_string())
            .replace("{agent}", agent_name(&strings.switches, agent)),
        None => s.running_idle.to_owned(),
    }
}

/// A run's notes in words, or `None` without notes.
pub fn notes_text(s: &ReviewStrings, run: &ReviewRun) -> Option<String> {
    if run.notes.is_empty() {
        return None;
    }
    let list = run
        .notes
        .iter()
        .map(|note| {
            let side = match note.side {
                ReviewSide::A => "A",
                ReviewSide::B => "B",
            };
            format!(
                "{side}: {} ×{}",
                s.note_words[note_index(note.kind)],
                note.count
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(s.notes.replace("{list}", &list))
}

/// An agent's text as it may be drawn: direction and zero-width marks
/// become visible `<U+XXXX>`, other control characters but line breaks
/// and tabs become spaces. A finding cannot hide part of itself.
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' | '\t' => out.push(ch),
            '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{061C}'
            | '\u{FEFF}' => out.push_str(&format!("<U+{:04X}>", ch as u32)),
            _ if ch.is_control() => out.push(' '),
            _ => out.push(ch),
        }
    }
    out
}

/// A finding's place: `file:line`.
pub fn place(finding: &ReviewFinding) -> String {
    format!("{}:{}", visible(&finding.file), finding.line)
}

// --- The view's side --------------------------------------------------------------

impl ChangesView {
    fn emit_review(
        &mut self,
        asks: impl IntoIterator<Item = PanelRequest>,
        cx: &mut Context<Self>,
    ) {
        for ask in asks {
            cx.emit(ChangesCommand(ask));
        }
    }

    /// Shows the card with focus in it, unless the panel shows already.
    fn show_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.is_open() {
            self.show(self.model.tab(), window, cx);
        }
        self.review.set_target(match self.model.target() {
            navak_ipc::DiffTarget::Staged => ReviewDiff::Staged,
            _ => ReviewDiff::Unstaged,
        });
        let asks = self.review.open();
        self.emit_review(asks, cx);
        window.focus(&self.review_focus, cx);
    }

    /// The command and the header button: the card shows, and the estimate
    /// is asked for (over a shown estimate, the start is pressed).
    pub fn check_with_two_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_review(window, cx);
        let asks = self.review.command(false, Instant::now());
        self.emit_review(asks, cx);
        cx.notify();
    }

    /// The header button that only shows the card and its list.
    pub fn open_checks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review.is_open() {
            self.review.close();
            self.focus_tab(window, cx);
        } else {
            self.show_review(window, cx);
        }
        cx.notify();
    }

    /// The start button.
    pub(crate) fn press_check_start(&mut self, held: bool, cx: &mut Context<Self>) {
        if let super::Press::Send(ask) = self.review.press_start(held, Instant::now()) {
            self.emit_review([ask], cx);
        }
        cx.notify();
    }

    /// «Cancel check».
    pub fn cancel_check(&mut self, cx: &mut Context<Self>) {
        let ask = self.review.cancel();
        self.emit_review(ask, cx);
        cx.notify();
    }

    fn check_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (open, asks) = self.review.back();
        self.emit_review(asks, cx);
        if !open {
            self.focus_tab(window, cx);
        }
        cx.notify();
    }

    fn open_check_run(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.review.select(row);
        let ask = self.review.open_run(row);
        self.emit_review(ask, cx);
        window.focus(&self.review_focus, cx);
        cx.notify();
    }

    fn select_finding(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.review.select(row);
        window.focus(&self.review_focus, cx);
        cx.notify();
    }

    fn on_review_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.modified() {
            return;
        }
        if keystroke.key == "enter" || keystroke.key == "space" {
            cx.stop_propagation();
            let asks = self.review.enter(event.is_held, Instant::now());
            self.emit_review(asks, cx);
            cx.notify();
        }
    }

    fn moved_in_review(&mut self, down: bool, cx: &mut Context<Self>) {
        self.review.step_cursor(down);
        self.findings_scroll
            .scroll_to_item(self.review.cursor(), gpui_kit::ScrollStrategy::Center);
        cx.notify();
    }

    /// The card's actions and its `Enter` key.
    pub(crate) fn review_actions(
        &self,
        element: gpui_kit::Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        element
            .on_action(cx.listener(|this, _: &CheckNext, _, cx| this.moved_in_review(true, cx)))
            .on_action(
                cx.listener(|this, _: &CheckPrevious, _, cx| this.moved_in_review(false, cx)),
            )
            .on_action(cx.listener(|this, _: &CancelCheck, _, cx| this.cancel_check(cx)))
            .on_action(cx.listener(|this, _: &CheckBack, window, cx| this.check_back(window, cx)))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                this.on_review_key(event, cx);
            }))
    }
}

// --- Drawing -------------------------------------------------------------------------

fn caption(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    frame::quiet(t, text)
}

fn line(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px_rems(13))
        .line_height(px_rems(19))
        .text_color(t.text.secondary)
        .child(text.into())
}

/// A section's name, as the other panels label theirs.
fn label(t: &NavakTokens, text: impl Into<SharedString>) -> Div {
    caption(t, text).font_weight(crate::theme::fonts::EMPHASIS)
}

/// A short tinted label: a run's state, a finding's verdict.
fn badge(t: &NavakTokens, text: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .flex_none()
        .px(px_rems(6))
        .rounded(t.radius.sm)
        .bg(color.alpha(if t.is_dark() { 0.12 } else { 0.1 }))
        .text_size(px_rems(12))
        .line_height(px_rems(19))
        .font_weight(crate::theme::fonts::EMPHASIS)
        .text_color(color)
        .whitespace_nowrap()
        .child(text.into())
}

/// The colour of a run's state: green when it ended whole, amber when
/// part of it was dropped, red when it failed, quiet otherwise.
fn run_color(t: &NavakTokens, state: ReviewState) -> Hsla {
    match state {
        ReviewState::Done => t.signal.success,
        ReviewState::Partial => t.attention.text,
        ReviewState::Failed => t.signal.danger,
        ReviewState::Running => t.text.secondary,
        ReviewState::Cancelled | ReviewState::Other => t.text.tertiary,
    }
}

/// A toolkit button in the panels' look; see [`frame::styled_button`].
fn button(
    t: &NavakTokens,
    cx: &gpui_kit::App,
    id: &'static str,
    text: impl Into<SharedString>,
    key: Option<&str>,
    kind: frame::ActionKind,
    stance: frame::Stance,
) -> Button {
    frame::styled_button(t, cx, Button::new(id), text, key, kind, stance)
}

/// The card in place of the diff.
pub fn render(
    this: &mut ChangesView,
    window: &mut Window,
    cx: &mut Context<ChangesView>,
) -> AnyElement {
    let t = *cx.tokens();
    let strings = this.strings;
    let s = &strings.review;
    if let Step::Estimate(_) = this.review.step() {
        this.review.shown(Instant::now());
    }
    let focused = this.review_focus.is_focused(window);
    let header = frame::header_bar()
        .child(frame::header_icon(&t, IconName::CircleCheck))
        .child(frame::title(&t, s.title))
        .child(caption(&t, target_text(s, this.review.target())).flex_none())
        .child(frame::panel_key(&t, "Ctrl+Alt+V"));
    let mut card = v_flex().gap(px_rems(10));
    if let Some(problem) = this.review.problem() {
        card = card.child(div().id("review-problem").child(frame::notice(
            &t,
            frame::Tone::Attention,
            problem_text(strings, problem),
        )));
    }
    let (keys, shown): (&str, &[&str]) = match this.review.step() {
        Step::History | Step::Estimating => (s.keys_history, &["Ctrl+Alt+V"]),
        Step::Estimate(_) | Step::Starting(_) => (s.keys_estimate, &["Enter", "Esc"]),
        Step::Run(watched) if watched.run.state == ReviewState::Running => {
            (s.keys_run, &["Delete"])
        }
        Step::Run(_) => (s.keys_run, &[]),
    };
    card = match this.review.step().clone() {
        Step::History => history(this, card, &t, focused, cx),
        Step::Estimating => card.child(frame::middle(&t, IconName::LoaderCircle, s.estimating, "")),
        Step::Estimate(shown) | Step::Starting(shown) => {
            let starting = matches!(this.review.step(), Step::Starting(_));
            estimate(this, card, &t, &shown, starting, cx)
        }
        Step::Run(watched) => run(this, card, &t, &watched, focused, cx),
    };
    let element = div()
        .id("review-card")
        .key_context(REVIEW_CONTEXT)
        .track_focus(&this.review_focus);
    this.review_actions(element, cx)
        .aria_label(s.title)
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(header)
        .child(crate::ui::divider(&t))
        .child(
            v_flex()
                .id("review-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px_rems(10))
                .py(px_rems(10))
                .child(card),
        )
        .children(
            (!frame::hints_left(keys, shown).is_empty()).then(|| frame::key_bar(&t, keys, shown)),
        )
        .into_any_element()
}

fn history(
    this: &ChangesView,
    card: Div,
    t: &NavakTokens,
    focused: bool,
    cx: &mut Context<ChangesView>,
) -> Div {
    let s = &this.strings.review;
    let check = cx.entity();
    let unsupported = this.review.unsupported();
    let card = card.child(
        h_flex().child(
            button(
                t,
                cx,
                "review-check",
                s.check,
                Some("Ctrl+Alt+V"),
                frame::ActionKind::Primary,
                frame::Stance::enabled(!unsupported),
            )
            .tooltip(if unsupported {
                s.unsupported
            } else {
                "Ctrl+Alt+V"
            })
            .on_click(move |_, window, cx| {
                check.update(cx, |this, cx| this.check_with_two_agents(window, cx));
            }),
        ),
    );
    if unsupported {
        return card;
    }
    let mut runs = v_flex()
        .gap(px_rems(2))
        .child(label(t, s.history).pb(px_rems(4)));
    if !this.review.history_read() {
        return card.child(runs.child(caption(t, s.loading)));
    }
    if this.review.history().is_empty() {
        return card.child(runs.child(caption(t, s.no_runs)));
    }
    let cursor = this.review.cursor();
    let tokens = *t;
    runs = runs.children(this.review.history().iter().enumerate().map(|(row, run)| {
        let open = cx.entity();
        let [a, b] = reviewer_labels(
            this.strings,
            run.agent_a,
            run.agent_b,
            run.provider.as_ref(),
        );
        let agents = format!("{a} → {b}");
        let counts = s
            .summary
            .replace("{n}", &run.findings.to_string())
            .replace("{confirmed}", &run.confirmed.to_string())
            .replace("{check}", &run.needs_check.to_string());
        frame::highlight(
            &tokens,
            h_flex().id(("review-run", row)),
            row == cursor,
            focused,
        )
        .w_full()
        .h(px_rems(frame::ROW_PX))
        .px(px_rems(8))
        .gap(px_rems(10))
        .items_center()
        .cursor_pointer()
        .child(badge(
            &tokens,
            state_text(s, run.state),
            run_color(&tokens, run.state),
        ))
        .child(line(&tokens, agents).flex_shrink_0())
        .child(
            caption(&tokens, counts)
                .flex_1()
                .min_w_0()
                .truncate()
                .tabular_figures(),
        )
        .on_click(move |_, window, cx| {
            open.update(cx, |this, cx| this.open_check_run(row, window, cx));
        })
    }));
    card.child(runs)
}

fn reviewer_labels(
    strings: &Strings,
    a: AgentKind,
    b: AgentKind,
    providers: Option<&ReviewProviders>,
) -> [String; 2] {
    [(a, providers.map(|p| &p.a)), (b, providers.map(|p| &p.b))].map(|(agent, pick)| {
        let name = crate::switches::provider_label(pick.map(|p| &p.provider))
            .unwrap_or_else(|| agent_name(&strings.switches, agent).to_owned());
        match pick.and_then(|p| p.model.as_deref()) {
            Some(model) => format!("{name} · {model}"),
            None => name,
        }
    })
}

fn reviewer_menu(
    button: Button,
    target: gpui_kit::Entity<ChangesView>,
    estimate_id: String,
    side: ReviewSide,
    current: navak_ipc::ReviewerPick,
    choices: std::sync::Arc<Vec<(String, navak_ipc::ReviewerPick)>>,
) -> impl IntoElement {
    button.dropdown_menu(move |mut menu, _, _| {
        for (name, pick) in choices.iter() {
            let target = target.clone();
            let estimate_id = estimate_id.clone();
            let pick = pick.clone();
            let entry = PopupMenuItem::new(name.clone())
                .checked(pick == current)
                .on_click(move |_, _, cx| {
                    target.update(cx, |this, cx| {
                        let ask = this
                            .review
                            .choose_reviewer(&estimate_id, side, pick.clone());
                        this.emit_review(ask, cx);
                        cx.notify();
                    });
                });
            menu = menu.item(entry);
        }
        menu
    })
}

/// The estimate, its two-press start and the way back.
fn estimate(
    this: &ChangesView,
    card: Div,
    t: &NavakTokens,
    shown: &super::Shown,
    starting: bool,
    cx: &mut Context<ChangesView>,
) -> Div {
    let strings = this.strings;
    let s = &strings.review;
    let e = &shown.estimate;
    let [a, b] = reviewer_labels(strings, e.agent_a, e.agent_b, e.provider.as_ref());
    let mut facts = v_flex()
        .gap(px_rems(6))
        .px(px_rems(12))
        .py(px_rems(10))
        .rounded(t.radius.lg)
        .border_1()
        .border_color(t.border.strong)
        .child(
            line(
                t,
                s.estimate
                    .replace("{files}", &e.files.to_string())
                    .replace("{chars}", &e.diff_chars.to_string())
                    .replace("{turns}", &e.turns.to_string())
                    .replace("{tokens}", &e.approx_tokens.to_string()),
            )
            .text_color(t.text.primary)
            .tabular_figures(),
        )
        .child(line(t, s.agents.replace("{a}", &a).replace("{b}", &b)))
        .child(caption(
            t,
            s.timeout
                .replace("{minutes}", &e.timeout_seconds.div_ceil(60).to_string()),
        ))
        .child(caption(
            t,
            if e.provider
                .as_ref()
                .is_some_and(|p| p.a.provider.is_custom() || p.b.provider.is_custom())
            {
                s.diff_only
            } else {
                s.read_only
            },
        ));
    if e.provider.as_ref().is_some_and(|p| p.single_provider) {
        facts = facts.child(caption(t, s.single_provider));
    }
    if !starting
        && !shown.unsure
        && let Some(confirmed) = &e.provider
    {
        let pick_view = cx.entity();
        if let Some(choices) = &this.review.choices {
            let mut menus = h_flex().gap(px_rems(8)).flex_wrap();
            if choices.is_empty() {
                menus = menus.child(caption(t, s.no_provider));
            } else {
                for (index, (side, current, label)) in [
                    (ReviewSide::A, &confirmed.a, &a),
                    (ReviewSide::B, &confirmed.b, &b),
                ]
                .into_iter()
                .enumerate()
                {
                    let role = s.reviewer_roles[index];
                    let button = Button::new(("reviewer-menu", index))
                        .small()
                        .label(label.clone())
                        .tooltip(role)
                        .accessibility_label(format!("{role} · {label}"))
                        .dropdown_caret(true);
                    menus = menus.child(reviewer_menu(
                        button,
                        pick_view.clone(),
                        e.estimate_id.clone(),
                        side,
                        current.clone(),
                        choices.clone(),
                    ));
                }
            }
            facts = facts.child(menus);
        } else {
            facts = facts.child(
                h_flex().child(
                    Button::new("review-choose-models")
                        .small()
                        .label(s.choose_models)
                        .on_click(move |_, _, cx| {
                            pick_view.update(cx, |this, cx| {
                                let ask = this.review.read_choices();
                                this.emit_review(ask, cx);
                                cx.notify();
                            })
                        }),
                ),
            );
        }
    }
    if e.redacted > 0 {
        facts = facts.child(caption(
            t,
            s.redacted.replace("{n}", &e.redacted.to_string()),
        ));
    }
    let mut card = card.child(facts);
    if starting {
        return card.child(
            h_flex()
                .gap(px_rems(8))
                .items_center()
                .child(frame::mark(IconName::LoaderCircle, t.text.tertiary))
                .child(caption(t, s.starting)),
        );
    }
    if shown.armed.is_some() {
        card = card.child(frame::notice(t, frame::Tone::Attention, s.confirm));
    }
    let press = cx.entity();
    let back = cx.entity();
    card.child(
        h_flex()
            .gap(px_rems(8))
            .flex_wrap()
            .child(
                button(
                    t,
                    cx,
                    "review-start",
                    if shown.unsure { s.repeat } else { s.start },
                    Some("Enter ×2"),
                    frame::ActionKind::Primary,
                    frame::Stance {
                        chosen: shown.armed.is_some(),
                        ..frame::Stance::default()
                    },
                )
                .tooltip("Enter")
                .on_click(move |_, _, cx| {
                    press.update(cx, |this, cx| this.press_check_start(false, cx));
                }),
            )
            .child(
                button(
                    t,
                    cx,
                    "review-back",
                    strings.changes.cancel,
                    Some("Esc"),
                    frame::ActionKind::Ghost,
                    frame::Stance::default(),
                )
                .tooltip("Esc")
                .on_click(move |_, window, cx| {
                    back.update(cx, |this, cx| this.check_back(window, cx));
                }),
            ),
    )
}

fn run(
    this: &ChangesView,
    card: Div,
    t: &NavakTokens,
    watched: &Watched,
    focused: bool,
    cx: &mut Context<ChangesView>,
) -> Div {
    let strings = this.strings;
    let s = &strings.review;
    let running = watched.run.state == ReviewState::Running;
    let run = &watched.run;
    let [a, b] = reviewer_labels(strings, run.agent_a, run.agent_b, run.provider.as_ref());
    let mut status = h_flex()
        .gap(px_rems(8))
        .items_center()
        .flex_wrap()
        .when(running, |row| {
            row.child(crate::session_status::glyph(
                crate::session_status::SessionStatus::Working,
                t.session.working.icon,
            ))
        })
        .when(!running, |row| {
            row.child(badge(
                t,
                state_text(s, watched.run.state),
                run_color(t, watched.run.state),
            ))
            .child(line(t, format!("{a} → {b}")))
        })
        .when(running, |row| {
            row.child(line(t, progress_text(strings, watched)).text_color(t.text.primary))
        });
    if run.provider.as_ref().is_some_and(|p| p.single_provider) {
        status = status.child(caption(t, s.single_provider));
    }
    if running {
        let cancel = cx.entity();
        status = status
            .child(
                caption(
                    t,
                    s.found_so_far
                        .replace("{n}", &watched.run.findings.to_string()),
                )
                .tabular_figures(),
            )
            .child(
                button(
                    t,
                    cx,
                    "review-cancel",
                    if watched.cancelling {
                        s.cancelling
                    } else {
                        s.cancel
                    },
                    Some("Delete"),
                    frame::ActionKind::Danger,
                    frame::Stance {
                        disabled: watched.cancelling,
                        loading: watched.cancelling,
                        chosen: false,
                    },
                )
                .tooltip("Delete")
                .on_click(move |_, _, cx| cancel.update(cx, |this, cx| this.cancel_check(cx))),
            );
    }
    let mut card = card.child(status);
    if let Some(notes) = notes_text(s, &watched.run) {
        card = card.child(frame::notice(t, frame::Tone::Note, notes));
    }
    if running {
        return card;
    }
    let Some(findings) = &watched.findings else {
        return card.child(caption(t, s.report_loading));
    };
    if findings.is_empty() {
        return card.child(frame::middle(t, IconName::CircleCheck, s.no_findings, ""));
    }
    card = card.child(
        label(
            t,
            s.summary
                .replace("{n}", &findings.len().to_string())
                .replace("{confirmed}", &watched.run.confirmed.to_string())
                .replace("{check}", &watched.run.needs_check.to_string()),
        )
        .tabular_figures(),
    );
    card.child(finding_list(this, t, findings.len(), focused, cx))
        .children(
            this.review
                .selected_finding()
                .map(|f| detail(this, t, f, watched)),
        )
}

fn badge_color(t: &NavakTokens, status: FindingStatus) -> gpui_kit::Hsla {
    match status {
        FindingStatus::Confirmed => t.signal.success,
        FindingStatus::Disputed | FindingStatus::Unclear | FindingStatus::Unchecked => {
            t.attention.text
        }
        FindingStatus::Other => t.text.tertiary,
    }
}

fn finding_list(
    this: &ChangesView,
    t: &NavakTokens,
    count: usize,
    focused: bool,
    cx: &mut Context<ChangesView>,
) -> impl IntoElement {
    let view = cx.entity();
    let tokens = *t;
    let row_h = px_rems(frame::ROW_PX);
    uniform_list(
        "review-findings",
        count,
        move |range: Range<usize>, _, cx| {
            let this = view.read(cx);
            let s = &this.strings.review;
            let cursor = this.review.cursor();
            let Step::Run(watched) = this.review.step() else {
                return Vec::new();
            };
            let Some(findings) = &watched.findings else {
                return Vec::new();
            };
            range
                .filter_map(|at| findings.get(at).map(|f| (at, f)))
                .map(|(at, finding)| {
                    let pick = view.clone();
                    frame::highlight(
                        &tokens,
                        h_flex().id(("review-finding", at)),
                        at == cursor,
                        focused,
                    )
                    .w_full()
                    .h(row_h)
                    .px(px_rems(8))
                    .gap(px_rems(10))
                    .items_center()
                    .cursor_pointer()
                    .child(div().w(px_rems(118)).flex_shrink_0().flex().child(badge(
                        &tokens,
                        verdict_label(s, finding.verdict),
                        badge_color(&tokens, finding.status),
                    )))
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(mono_font())
                            .text_size(px_rems(12))
                            .line_height(px_rems(19))
                            .text_color(tokens.text.tertiary)
                            .child(
                                format!("{} · {:?}", visible(&finding.id), finding.severity)
                                    .to_lowercase(),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px_rems(12))
                            .line_height(px_rems(19))
                            .text_color(tokens.text.primary)
                            .child(place(finding)),
                    )
                    .on_click(move |_, window, cx| {
                        pick.update(cx, |this, cx| this.select_finding(at, window, cx));
                    })
                })
                .collect()
        },
    )
    .track_scroll(&this.findings_scroll)
    .w_full()
    .h(row_h * (count.clamp(1, VISIBLE_FINDINGS) as f32))
    .flex_shrink_0()
}

fn detail(
    this: &ChangesView,
    t: &NavakTokens,
    finding: &ReviewFinding,
    watched: &Watched,
) -> impl IntoElement {
    let strings = this.strings;
    let s = &strings.review;
    let (finder, checker) = match finding.side {
        ReviewSide::A => (watched.run.agent_a, watched.run.agent_b),
        ReviewSide::B => (watched.run.agent_b, watched.run.agent_a),
    };
    let section = |title: String, body: String| {
        v_flex().gap(px_rems(3)).child(label(t, title)).child(
            div()
                .text_size(px_rems(13))
                .line_height(px_rems(19))
                .text_color(t.text.primary)
                .child(body),
        )
    };
    let mut head = h_flex()
        .gap(px_rems(8))
        .items_center()
        .flex_wrap()
        .child(badge(
            t,
            verdict_label(s, finding.verdict),
            badge_color(t, finding.status),
        ))
        .child(
            div()
                .min_w_0()
                .font_family(mono_font())
                .text_size(px_rems(12))
                .line_height(px_rems(19))
                .text_color(t.text.primary)
                .child(place(finding)),
        )
        .child(caption(
            t,
            s.found_by
                .replace("{agent}", agent_name(&strings.switches, finder)),
        ));
    if finding.needs_check {
        head = head.child(badge(t, s.needs_check, t.attention.text));
    }
    v_flex()
        .id("review-detail")
        .flex_shrink_0()
        .gap(px_rems(10))
        .px(px_rems(12))
        .py(px_rems(10))
        .rounded(t.radius.lg)
        .border_1()
        .border_color(t.border.strong)
        .child(head)
        .child(section(s.scenario.to_owned(), visible(&finding.scenario)))
        .child(section(s.reproduce.to_owned(), visible(&finding.reproduce)))
        .children(finding.evidence.as_ref().map(|evidence| {
            section(
                s.evidence
                    .replace("{agent}", agent_name(&strings.switches, checker)),
                visible(evidence),
            )
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ActionError;
    use crate::i18n::Language;

    #[test]
    fn every_key_parses_and_enter_is_left_to_the_key_handler() {
        for binding in bindings() {
            let _ = binding.keystrokes();
        }
        let bound_enter = bindings().iter().any(|binding| {
            binding
                .keystrokes()
                .iter()
                .any(|stroke| stroke.key() == "enter" || stroke.key() == "space")
        });
        assert!(!bound_enter, "Enter is bound as an action");
    }

    #[test]
    fn verdicts_read_without_colour_and_differ() {
        for language in [Language::English, Language::Russian] {
            let s = &language.strings().review;
            let labels = [
                verdict_label(s, Some(Verdict::Valid)),
                verdict_label(s, Some(Verdict::Invalid)),
                verdict_label(s, Some(Verdict::Unclear)),
                verdict_label(s, None),
            ];
            assert!(labels[0].contains("VALID") && !labels[0].contains("INVALID"));
            assert!(labels[1].contains("INVALID"));
            assert!(labels[2].contains("UNCLEAR"));
            // Each starts with its own mark.
            let marks: std::collections::BTreeSet<char> =
                labels.iter().filter_map(|l| l.chars().next()).collect();
            assert_eq!(marks.len(), 4, "{labels:?}");
        }
    }

    #[test]
    fn every_problem_and_note_has_words_in_both_languages() {
        let problems = [
            Problem::Refused(ReviewRefusal::Unsupported),
            Problem::Refused(ReviewRefusal::Gone),
            Problem::Refused(ReviewRefusal::Changed),
            Problem::Refused(ReviewRefusal::Limit),
            Problem::Refused(ReviewRefusal::TooLarge),
            Problem::Refused(ReviewRefusal::Empty),
            Problem::Refused(ReviewRefusal::NotARepository),
            Problem::Refused(ReviewRefusal::AgentMissing),
            Problem::Failed(ActionError::Unavailable),
            Problem::Failed(ActionError::Unknown),
            Problem::NoSession,
        ];
        for language in [Language::English, Language::Russian] {
            let strings = language.strings();
            for problem in problems {
                let text = problem_text(strings, problem);
                assert!(
                    !text.is_empty() && !text.contains('{'),
                    "{problem:?}: {text}"
                );
            }
            for word in strings.review.note_words {
                assert!(!word.is_empty());
            }
        }
        let ru = Language::Russian.strings();
        assert!(problem_text(ru, Problem::Refused(ReviewRefusal::Unsupported)).contains("1.20"));
    }

    #[test]
    fn hidden_marks_in_an_agents_text_are_shown() {
        let text = "ok\u{202E}evil\u{200B}\u{7}\nnext";
        assert_eq!(visible(text), "ok<U+202E>evil<U+200B> \nnext");
    }
}

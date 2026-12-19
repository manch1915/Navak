//! The providers section: every model provider with its state, a check of
//! one, the sign-in of a built-in one (the CLI's own login in a console), the
//! default for new sessions, the agents added through "Other agent (ACP)",
//! and the form that adds, changes or deletes a custom provider. The state and its rules are
//! [`crate::providers::ProvidersBoard`]; this module only draws it and routes
//! the keyboard.
//!
//! Keys: `↑↓` walk the buttons (or the form's fields and buttons), `Enter`
//! runs one or puts the keyboard in a field. In a field `Tab` and
//! `Shift+Tab` move between fields. From the last field, `Tab` reaches the
//! first remaining form option. `Enter` saves and `Esc` leaves the field.

use gpui_kit::component::input::{Escape, Input};
use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement, KeyBinding,
    NoAction, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div,
};
use navak_core::model::AgentKind;
use navak_core::model::Timestamp;
use navak_core::provider::{CheckOutcome, ProviderProblem, ProviderState, ProviderStatus};
use navak_ipc::ProviderInfo;

use super::SettingsView;
use super::model::Pane;
use super::section::{Section, SectionCx, group, row_button};
use super::strings::SettingsStrings;
use crate::i18n::Strings;
use crate::providers::strings::ProvidersStrings;
use crate::providers::view::ProvidersPage;
use crate::providers::{
    AgentState, Check, Field, Load, Opt, Problem, ProviderRefusal, ProvidersBoard, SignInNote, Tone,
};
use crate::theme::{NavakTokens, TextRoleStyle as _, px_rems};
use crate::ui::ButtonKind;

gpui_kit::actions!(
    providers,
    [
        /// To the next field of the provider form.
        ProviderFieldNext,
        /// To the previous field of the provider form.
        ProviderFieldPrevious,
    ]
);

/// Key context of a field of the provider form.
pub const FIELD_CONTEXT: &str = "ProviderField";

/// The keys of the form's fields. Space, arrows and Enter belong to the
/// field there, not to the settings screen around it.
pub fn bindings() -> Vec<KeyBinding> {
    let at = Some(FIELD_CONTEXT);
    vec![
        KeyBinding::new("tab", ProviderFieldNext, at),
        KeyBinding::new("shift-tab", ProviderFieldPrevious, at),
        KeyBinding::new("space", NoAction, at),
        KeyBinding::new("enter", NoAction, at),
        KeyBinding::new("up", NoAction, at),
        KeyBinding::new("down", NoAction, at),
        KeyBinding::new("left", NoAction, at),
        KeyBinding::new("right", NoAction, at),
    ]
}

/// The providers section.
pub struct Providers {
    strings: &'static ProvidersStrings,
    page: Entity<ProvidersPage>,
    bound: bool,
}

impl Providers {
    /// The section over the window's providers.
    pub fn new(strings: &'static Strings, page: Entity<ProvidersPage>) -> Self {
        Self {
            strings: &strings.providers,
            page,
            bound: false,
        }
    }
}

/// The colour of a tone.
fn tone_color(t: &NavakTokens, tone: Tone) -> Hsla {
    match tone {
        Tone::Good => t.signal.success,
        Tone::Attention => t.attention.solid,
        Tone::Bad => t.signal.danger,
        Tone::Quiet => t.text.faint,
    }
}

/// A provider state in words.
pub fn status_words(s: &ProvidersStrings, status: ProviderStatus) -> &'static str {
    match status {
        ProviderStatus::Connected => s.status_connected,
        ProviderStatus::NotInstalled => s.status_not_installed,
        ProviderStatus::SignedOut => s.status_signed_out,
        ProviderStatus::LimitReached => s.status_limit,
        ProviderStatus::Unavailable => s.status_unavailable,
        ProviderStatus::Unknown => s.status_unknown,
    }
}

/// A provider's state line: the state, the problem when there is one, and
/// when a used-up limit ends if the engine knows it.
pub fn provider_state_line(
    s: &ProvidersStrings,
    state: &ProviderState,
    now: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> String {
    let mut line = status_words(s, state.status).to_owned();
    if state.status == ProviderStatus::LimitReached
        && let Some(at) = state.resume_at
    {
        line.push(' ');
        line.push_str(
            &s.resumes
                .replace("{time}", &crate::limits::words::clock(at, now, tz)),
        );
    }
    if let Some(problem) = state.problem {
        line.push_str(" — ");
        line.push_str(problem_words(s, problem));
    }
    line
}

/// An added agent's state in words, with its tone.
pub fn agent_state_words(s: &ProvidersStrings, state: AgentState) -> (&'static str, Tone) {
    match state {
        AgentState::Ready => (s.acp_ready, Tone::Good),
        AgentState::NotFound => (s.acp_not_found, Tone::Quiet),
        AgentState::NotAllowed => (s.acp_not_allowed, Tone::Attention),
        AgentState::Unknown => (s.acp_unknown, Tone::Quiet),
    }
}

/// The note after a sign-in console was asked for, with its colour.
pub fn sign_in_words(
    s: &ProvidersStrings,
    note: SignInNote,
    name: &str,
) -> (String, fn(&NavakTokens) -> Hsla) {
    let command = crate::providers::sign_in::login_text(note.agent()).unwrap_or_default();
    let fill = |text: &str| text.replace("{name}", name).replace("{command}", &command);
    match note {
        SignInNote::Opened(_) => (fill(s.sign_in_opened), |t| t.text.secondary),
        SignInNote::Failed(_) => (fill(s.sign_in_failed), |t| t.signal.danger),
        SignInNote::Skipped(_) => (fill(s.sign_in_skipped), |t| t.text.tertiary),
    }
}

/// A provider problem in words.
pub fn problem_words(s: &ProvidersStrings, problem: ProviderProblem) -> &'static str {
    match problem {
        ProviderProblem::CliNotFound => s.problem_cli_not_found,
        ProviderProblem::CliPathMissing => s.problem_cli_path_missing,
        ProviderProblem::NotSignedIn => s.problem_not_signed_in,
        ProviderProblem::KeyMissing => s.problem_key_missing,
        ProviderProblem::KeyAddressMismatch => s.problem_key_address,
        ProviderProblem::Unreachable => s.problem_unreachable,
        ProviderProblem::BadKey => s.problem_bad_key,
        ProviderProblem::InsufficientFunds => s.problem_funds,
        ProviderProblem::ModelNotFound => s.problem_model,
        ProviderProblem::RateLimited => s.problem_rate,
        ProviderProblem::ServerError => s.problem_server,
        ProviderProblem::Tls => s.problem_tls,
        ProviderProblem::NotAnApi => s.problem_not_api,
        ProviderProblem::Other => s.problem_other,
    }
}

/// A check in words, with its tone.
pub fn check_words(s: &ProvidersStrings, check: &Check) -> (String, Tone) {
    match check {
        Check::Running => (s.checking.to_owned(), Tone::Quiet),
        Check::Done(done) if done.outcome == CheckOutcome::Ok => (
            s.check_ok
                .replace("{ms}", &done.latency_ms.unwrap_or(0).to_string()),
            Tone::Good,
        ),
        Check::Done(done) => {
            let what = done
                .outcome
                .problem()
                .map_or(s.problem_other, |problem| problem_words(s, problem));
            let text = match done.http_status {
                Some(status) => s
                    .check_failed_status
                    .replace("{what}", what)
                    .replace("{status}", &status.to_string()),
                None => s.check_failed.replace("{what}", what),
            };
            (text, crate::providers::check_tone(done.outcome))
        }
        Check::Refused(refusal) => (refusal_words(s, refusal), Tone::Bad),
        Check::Failed(error) => (
            refusal_words(s, &ProviderRefusal::Failed(*error)),
            Tone::Bad,
        ),
    }
}

/// A refusal in words.
pub fn refusal_words(s: &ProvidersStrings, refusal: &ProviderRefusal) -> String {
    match refusal {
        ProviderRefusal::Unsupported => s.unsupported.to_owned(),
        ProviderRefusal::Changed => s.refused_changed.to_owned(),
        ProviderRefusal::Gone => s.refused_gone.to_owned(),
        ProviderRefusal::Refused(reason) if reason.is_empty() => s.refused_plain.to_owned(),
        ProviderRefusal::Refused(reason) => s.refused.replace("{reason}", reason),
        ProviderRefusal::Failed(crate::engine::ActionError::Unavailable) => {
            s.failed_unavailable.to_owned()
        }
        ProviderRefusal::Failed(_) => s.failed.to_owned(),
    }
}

/// A field problem in words.
pub fn problem_text(s: &ProvidersStrings, problem: Problem) -> &'static str {
    match problem {
        Problem::NameEmpty => s.need_name,
        Problem::NameTooLong => s.name_too_long,
        Problem::UrlEmpty => s.need_url,
        Problem::UrlScheme => s.url_scheme,
        Problem::UrlInsecure => s.url_insecure,
        Problem::UrlSecret(_) => s.url_secret,
        Problem::KeyRequired => s.need_key,
        Problem::ModelsEmpty => s.need_models,
        Problem::ModelsTooMany => s.too_many_models,
    }
}

/// The line under a provider's name: agent, how it signs in, address, models.
pub fn meta_line(s: &ProvidersStrings, info: &ProviderInfo) -> String {
    let runtime = match info.runtime {
        AgentKind::Codex => s.runtime_codex,
        _ => s.runtime_claude,
    };
    let mut parts = vec![runtime.to_owned()];
    if ProvidersBoard::is_custom(info) {
        parts.push(if info.has_key { s.custom } else { s.no_key }.to_owned());
        if let Some(url) = &info.base_url {
            parts.push(navak_core::provider::url_scheme_and_host(url));
        }
        if !info.models.is_empty() {
            parts.push(s.models.replace("{count}", &info.models.len().to_string()));
        }
    } else {
        parts.push(s.builtin.to_owned());
    }
    parts.join(" · ")
}

/// The label column of a form row, centred on a field's first line.
fn label_cell(t: &NavakTokens, label: &'static str) -> gpui_kit::Div {
    div()
        .flex_none()
        .w(px_rems(104))
        .pt(px_rems(6))
        .text_role(t.font.strong)
        .text_color(t.text.primary)
        .child(label)
}

fn caption(t: &NavakTokens, text: impl Into<SharedString>, color: Hsla) -> gpui_kit::Div {
    div()
        .text_role(t.font.caption)
        .text_color(color)
        .child(text.into())
}

impl Section for Providers {
    fn id(&self) -> &'static str {
        "providers"
    }

    fn icon(&self) -> Icon {
        Icon::new(IconName::Network)
    }

    fn title(&self, _: &SettingsStrings) -> &'static str {
        self.strings.title
    }

    fn hint(&self, _: &SettingsStrings) -> &'static str {
        self.strings.hint
    }

    /// The section lays out its own scrolling so the form's buttons can
    /// stay pinned under the fields on a low window.
    fn scrolls_itself(&self) -> bool {
        true
    }

    fn options(&self, cx: &App) -> usize {
        self.page.read(cx).board().options().len()
    }

    fn shown(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        if !self.bound {
            self.bound = true;
            cx.bind_keys(bindings());
        }
        self.page.update(cx, |page, cx| page.shown(window, cx));
    }

    fn hidden(&mut self, window: &mut Window, cx: &mut Context<SettingsView>) {
        self.page.update(cx, |page, cx| page.hidden(window, cx));
    }

    fn activate(&mut self, option: usize, window: &mut Window, cx: &mut Context<SettingsView>) {
        let Some(opt) = self.page.read(cx).board().options().get(option).cloned() else {
            return;
        };
        let opens = matches!(opt, Opt::Add | Opt::Edit(_));
        let closes = matches!(opt, Opt::Cancel);
        self.page
            .update(cx, |page, cx| page.activate(&opt, window, cx));
        if opens || closes {
            // The options changed under the cursor: start the form at its first
            // field, the list at the add button it was opened from.
            let page = self.page.clone();
            cx.defer_in(window, move |this, _, cx| {
                let board = page.read(cx).board();
                let options = board.options();
                let at = if opens {
                    0
                } else {
                    board.index_of(&Opt::Add).unwrap_or(0)
                };
                this.cursor.point(at, options.len());
                cx.notify();
            });
        }
    }

    fn render(
        &mut self,
        scx: &SectionCx,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        if self.page.read(cx).board().form().is_some() {
            return self.form(scx, window, cx);
        }
        let list = self.list(scx, cx);
        scrolling(list).size_full().into_any_element()
    }
}

impl Providers {
    fn button(
        &self,
        scx: &SectionCx,
        index: usize,
        kind: ButtonKind,
        label: &'static str,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        row_button(
            scx.tokens,
            ("providers-option", index),
            kind,
            label,
            scx.focused(index),
        )
        // Ghost buttons sit inside rows of text: a strong label there
        // outshouts the provider's name.
        .when(kind == ButtonKind::Ghost, |b| {
            b.font_weight(gpui_kit::FontWeight::NORMAL)
        })
        .on_click(cx.listener(move |this, _, window, cx| this.activate_option(index, window, cx)))
        .into_any_element()
    }

    fn list(&self, scx: &SectionCx, cx: &mut Context<SettingsView>) -> AnyElement {
        let t = scx.tokens;
        let s = self.strings;
        let board = self.page.read(cx).board().clone();
        let options = board.options();
        let index = |opt: &Opt| options.iter().position(|at| at == opt);
        let mut body = v_flex().gap(px_rems(16));

        let state_line = match board.load() {
            Load::Idle | Load::Loading if board.providers().is_empty() => {
                Some((s.loading.to_owned(), t.text.tertiary))
            }
            Load::Unsupported => Some((s.unsupported.to_owned(), t.text.tertiary)),
            Load::Failed(_) => Some((s.load_failed.to_owned(), t.signal.danger)),
            _ => None,
        };
        let notice = board.notice().map(|refusal| refusal_words(s, refusal));
        let retry = index(&Opt::Retry);
        if state_line.is_some() || notice.is_some() {
            body = body.child(
                h_flex()
                    .gap(px_rems(12))
                    .items_center()
                    .children(state_line.map(|(text, color)| caption(t, text, color)))
                    .children(notice.map(|text| caption(t, text, t.signal.danger)))
                    .children(
                        retry.map(|at| self.button(scx, at, ButtonKind::Secondary, s.retry, cx)),
                    ),
            );
        }

        let mut rows = Vec::new();
        for info in board.providers() {
            let id = info.id.clone();
            let is_default = board.default_provider() == Some(&id);
            let tone = crate::providers::tone(info.state.status);
            let state = LOCAL_ZONE.with(|tz| provider_state_line(s, &info.state, now_ms(), tz));
            let check = board.check(&id).map(|check| check_words(s, check));
            let deleting = board.deleting().filter(|deleting| deleting.id == id);

            // The check stands at the right of every row; the rarer actions
            // sit under the text, so rows keep one rhythm at any width.
            let mut check_button = None;
            let mut more = Vec::new();
            if deleting.is_none() {
                if let Some(at) = index(&Opt::Check(id.clone())) {
                    let label = if matches!(board.check(&id), Some(Check::Running)) {
                        s.checking
                    } else {
                        s.check
                    };
                    check_button = Some(self.button(scx, at, ButtonKind::Secondary, label, cx));
                }
                if let Some(at) =
                    ProvidersBoard::sign_in_agent(info).and_then(|agent| index(&Opt::SignIn(agent)))
                {
                    more.push(self.button(scx, at, ButtonKind::Ghost, s.sign_in, cx));
                }
                if let Some(at) = index(&Opt::MakeDefault(id.clone())) {
                    more.push(self.button(scx, at, ButtonKind::Ghost, s.make_default, cx));
                }
                if let Some(at) = index(&Opt::Edit(id.clone())) {
                    more.push(self.button(scx, at, ButtonKind::Ghost, s.edit, cx));
                }
                if let Some(at) = index(&Opt::Delete(id.clone())) {
                    more.push(self.button(scx, at, ButtonKind::Ghost, s.delete, cx));
                }
            }

            let name = h_flex()
                .gap(px_rems(8))
                .items_center()
                .child(
                    div()
                        .text_role(t.font.strong)
                        .text_color(t.text.primary)
                        .truncate()
                        .child(info.name.clone()),
                )
                .when(is_default, |name| {
                    name.child(
                        div()
                            .flex_none()
                            .px(px_rems(6))
                            .rounded(t.radius.icon)
                            .bg(t.surface.selected)
                            .text_role(t.font.caption)
                            .text_color(t.text.secondary)
                            .child(s.default_mark),
                    )
                });
            let mut text = v_flex()
                .flex_1()
                .min_w(px_rems(180))
                .gap(px_rems(2))
                .child(name)
                .child(caption(t, meta_line(s, info), t.text.tertiary))
                .child(
                    h_flex()
                        .gap(px_rems(6))
                        .items_center()
                        .child(
                            div()
                                .flex_none()
                                .size(px_rems(7))
                                .rounded_full()
                                .bg(tone_color(t, tone)),
                        )
                        .child(caption(
                            t,
                            state,
                            if tone == Tone::Bad {
                                t.signal.danger
                            } else {
                                t.text.secondary
                            },
                        )),
                );
            if let Some(note) = board
                .sign_in_note()
                .filter(|note| id.builtin_agent() == Some(note.agent()))
            {
                let (words, color) = sign_in_words(s, note, &info.name);
                text = text.child(caption(t, words, color(t)));
            }
            if let Some((words, tone)) = check {
                text = text.child(caption(
                    t,
                    words,
                    match tone {
                        Tone::Good => t.signal.success,
                        Tone::Bad => t.signal.danger,
                        Tone::Attention => t.attention.text,
                        Tone::Quiet => t.text.tertiary,
                    },
                ));
            }
            if !more.is_empty() {
                // Ghost buttons pad their label; pull them back to the text's edge.
                text = text.child(
                    h_flex()
                        .flex_wrap()
                        .gap(px_rems(2))
                        .mt(px_rems(4))
                        .ml(gpui_kit::rems(
                            -12. / crate::theme::metrics::REFERENCE_REM_PX,
                        ))
                        .children(more),
                );
            }
            let mut provider = v_flex().w_full().child(
                h_flex()
                    .w_full()
                    .items_start()
                    .justify_between()
                    .gap_x(px_rems(16))
                    .px(px_rems(16))
                    .py(px_rems(12))
                    .child(text)
                    .children(check_button),
            );
            if let Some(deleting) = deleting {
                let uses = match &deleting.counts {
                    None => s.delete_counting.to_owned(),
                    Some(counts) if counts.sessions == 0 && counts.tasks == 0 => {
                        s.delete_unused.to_owned()
                    }
                    Some(counts) => s
                        .delete_uses
                        .replace("{sessions}", &counts.sessions.to_string())
                        .replace("{tasks}", &counts.tasks.to_string()),
                };
                let mut confirm = h_flex().flex_none().gap(px_rems(6));
                if let Some(at) = index(&Opt::ConfirmDelete(id.clone())) {
                    confirm = confirm.child(self.button(
                        scx,
                        at,
                        ButtonKind::Primary,
                        s.delete_confirm,
                        cx,
                    ));
                }
                if let Some(at) = index(&Opt::KeepIt(id.clone())) {
                    confirm =
                        confirm.child(self.button(scx, at, ButtonKind::Secondary, s.keep, cx));
                }
                provider = provider.child(
                    h_flex()
                        .mx(px_rems(12))
                        .mb(px_rems(12))
                        .px(px_rems(12))
                        .py(px_rems(10))
                        .gap(px_rems(12))
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .rounded(t.radius.md)
                        .bg(t.card.inset)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w(px_rems(200))
                                .gap(px_rems(2))
                                .child(
                                    div()
                                        .text_role(t.font.strong)
                                        .text_color(t.text.primary)
                                        .child(s.delete_question.replace("{name}", &info.name)),
                                )
                                .child(caption(t, uses, t.text.tertiary))
                                .children(deleting.failed.as_ref().map(|refusal| {
                                    caption(t, refusal_words(s, refusal), t.signal.danger)
                                })),
                        )
                        .child(confirm),
                );
            }
            rows.push(provider.into_any_element());
        }
        if !rows.is_empty() {
            body = body.child(group(t, rows));
        }
        let agents: Vec<AnyElement> = board
            .agents()
            .iter()
            .map(|info| self.agent_row(scx, &board, &options, info, cx))
            .collect();
        if !agents.is_empty() {
            body = body.child(
                v_flex()
                    .gap(px_rems(8))
                    .child(
                        v_flex()
                            .px(px_rems(4))
                            .gap(px_rems(2))
                            .child(
                                div()
                                    .text_role(t.font.strong)
                                    .text_color(t.text.primary)
                                    .child(s.acp_title),
                            )
                            .child(caption(t, s.acp_hint, t.text.tertiary)),
                    )
                    .child(group(t, agents)),
            );
        }
        if let Some(at) = index(&Opt::Add) {
            let add = row_button(
                t,
                ("providers-option", at),
                ButtonKind::Secondary,
                s.add,
                scx.focused(at),
            )
            .child(crate::ui::icon(IconName::Plus, 14, t.text.secondary))
            .flex_row_reverse()
            .on_click(cx.listener(move |this, _, window, cx| this.activate_option(at, window, cx)));
            body = body.child(group(
                t,
                vec![
                    super::section::row(t, s.add_title, Some(s.add_hint.into()), add)
                        .into_any_element(),
                ],
            ));
        }
        body.into_any_element()
    }

    /// One agent the user added (ACP): its name, the unguarded mark, what it is, its
    /// state at the engine's last look, a check and, for the owner, removal.
    fn agent_row(
        &self,
        scx: &SectionCx,
        board: &ProvidersBoard,
        options: &[Opt],
        info: &navak_ipc::AgentInfo,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let t = scx.tokens;
        let s = self.strings;
        let index = |opt: &Opt| options.iter().position(|at| at == opt);
        let agent = info.agent;
        let name = info
            .name
            .clone()
            .unwrap_or_else(|| agent.as_str().to_owned());
        let (state, tone) = agent_state_words(s, crate::providers::agent_state(info));
        let removing = board.removing().filter(|removing| removing.agent == agent);

        let mut check_button = None;
        let mut more = Vec::new();
        if removing.is_none() {
            if let Some(at) = index(&Opt::CheckAgent(agent)) {
                let label = if board.agent_checking(agent) {
                    s.checking
                } else {
                    s.check
                };
                check_button = Some(self.button(scx, at, ButtonKind::Secondary, label, cx));
            }
            if let Some(at) = index(&Opt::RemoveAgent(agent)) {
                more.push(self.button(scx, at, ButtonKind::Ghost, s.remove, cx));
            }
        }

        let title = h_flex()
            .gap(px_rems(8))
            .items_center()
            .min_w_0()
            .child(
                div()
                    .text_role(t.font.strong)
                    .text_color(t.text.primary)
                    .truncate()
                    .child(name.clone()),
            )
            .when(info.unguarded == Some(true), |title| {
                title.child(
                    div()
                        .flex_none()
                        .px(px_rems(6))
                        .rounded(t.radius.icon)
                        .bg(t.attention.card)
                        .border_1()
                        .border_color(t.attention.border)
                        .text_role(t.font.caption)
                        .text_color(t.attention.text)
                        .child(s.acp_unguarded),
                )
            });
        // The command only reaches the owner: the engine leaves it out for anyone else.
        let mut meta = vec![s.acp_kind.to_owned()];
        if info.unguarded == Some(true) {
            meta.push(s.acp_unguarded_hint.to_owned());
        }
        let mut text = v_flex()
            .flex_1()
            .min_w(px_rems(180))
            .gap(px_rems(2))
            .child(title)
            .child(caption(t, meta.join(" · "), t.text.tertiary))
            .children(info.command.as_ref().map(|command| {
                div()
                    .text_role(t.font.caption)
                    .text_color(t.text.faint)
                    .truncate()
                    .child(command.clone())
            }))
            .child(
                h_flex()
                    .gap(px_rems(6))
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .size(px_rems(7))
                            .rounded_full()
                            .bg(tone_color(t, tone)),
                    )
                    .child(caption(
                        t,
                        state,
                        if tone == Tone::Bad {
                            t.signal.danger
                        } else {
                            t.text.secondary
                        },
                    )),
            );
        if !more.is_empty() {
            text = text.child(
                h_flex()
                    .flex_wrap()
                    .gap(px_rems(2))
                    .mt(px_rems(4))
                    .ml(gpui_kit::rems(
                        -12. / crate::theme::metrics::REFERENCE_REM_PX,
                    ))
                    .children(more),
            );
        }
        let mut row = v_flex().w_full().child(
            h_flex()
                .w_full()
                .items_start()
                .justify_between()
                .gap_x(px_rems(16))
                .px(px_rems(16))
                .py(px_rems(12))
                .child(text)
                .children(check_button),
        );
        if let Some(removing) = removing {
            let mut confirm = h_flex().flex_none().gap(px_rems(6));
            if let Some(at) = index(&Opt::ConfirmRemoveAgent(agent)) {
                confirm = confirm.child(self.button(scx, at, ButtonKind::Primary, s.remove, cx));
            }
            if let Some(at) = index(&Opt::KeepAgent(agent)) {
                confirm = confirm.child(self.button(scx, at, ButtonKind::Secondary, s.keep, cx));
            }
            row = row.child(
                h_flex()
                    .mx(px_rems(12))
                    .mb(px_rems(12))
                    .px(px_rems(12))
                    .py(px_rems(10))
                    .gap(px_rems(12))
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .rounded(t.radius.md)
                    .bg(t.card.inset)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px_rems(200))
                            .gap(px_rems(2))
                            .child(
                                div()
                                    .text_role(t.font.strong)
                                    .text_color(t.text.primary)
                                    .child(s.remove_question.replace("{name}", &name)),
                            )
                            .child(caption(t, s.remove_detail, t.text.tertiary))
                            .children(removing.failed.as_ref().map(|refusal| {
                                caption(t, refusal_words(s, refusal), t.signal.danger)
                            })),
                    )
                    .child(confirm),
            );
        }
        row.into_any_element()
    }

    fn form(
        &self,
        scx: &SectionCx,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let t = scx.tokens;
        let s = self.strings;
        let page = self.page.read(cx);
        let board = page.board().clone();
        let typing = page.focused_field(window, cx);
        let inputs: Vec<_> = Field::ALL
            .into_iter()
            .filter_map(|field| page.input(field).cloned().map(|input| (field, input)))
            .collect();
        let Some(form) = board.form() else {
            return div().into_any_element();
        };
        let options = board.options();
        let index = |opt: &Opt| options.iter().position(|at| at == opt);
        let heading = match &form.editing {
            Some(editing) => s.form_edit.replace("{name}", &editing.spec.name),
            None => s.form_new.to_owned(),
        };
        let mut fields = Vec::new();
        for (field, input) in inputs {
            let at = index(&Opt::Field(field)).unwrap_or(0);
            let (label, hint) = match field {
                Field::Name => (s.field_name, None),
                Field::Url => (s.field_url, Some(s.field_url_hint)),
                Field::Key => (s.field_key, Some(s.field_key_hint)),
                Field::Models => (s.field_models, Some(s.field_models_hint)),
            };
            let problem = form.problem(field);
            let ringed = scx.focused(at) && typing.is_none();
            let page_next = self.page.clone();
            let page_previous = self.page.clone();
            let page_leave = self.page.clone();
            let field_box = div()
                .key_context(FIELD_CONTEXT)
                .w_full()
                .rounded(t.radius.md)
                .border_1()
                .border_color(if ringed {
                    t.border.focus
                } else {
                    gpui_kit::transparent_black()
                })
                .on_action(cx.listener(move |this, _: &ProviderFieldNext, window, cx| {
                    let next = field.next();
                    if field == Field::Models {
                        let options = page_next.read(cx).board().options();
                        let next = options
                            .iter()
                            .position(|opt| !matches!(opt, Opt::Field(_)))
                            .unwrap_or(0);
                        this.focus.focus(window, cx);
                        this.cursor.enter(options.len());
                        this.cursor.point(next, options.len());
                    } else {
                        page_next.update(cx, |page, cx| page.focus(next, window, cx));
                        let options = page_next.read(cx).board().options();
                        if let Some(i) = options.iter().position(|o| *o == Opt::Field(next)) {
                            this.cursor.point(i, options.len());
                        }
                    }
                    cx.notify();
                }))
                .on_action(
                    cx.listener(move |this, _: &ProviderFieldPrevious, window, cx| {
                        let previous = field.previous();
                        page_previous.update(cx, |page, cx| page.focus(previous, window, cx));
                        let options = page_previous.read(cx).board().options();
                        if let Some(i) = options.iter().position(|o| *o == Opt::Field(previous)) {
                            this.cursor.point(i, options.len());
                        }
                        cx.notify();
                    }),
                )
                .on_action(cx.listener(move |this, _: &Escape, window, cx| {
                    // Leave the field; the cursor stays on it.
                    let options = page_leave.read(cx).board().options();
                    this.focus.focus(window, cx);
                    if this.cursor.pane() == Pane::Sections {
                        this.cursor.enter(options.len());
                    }
                    if let Some(i) = options.iter().position(|o| *o == Opt::Field(field)) {
                        this.cursor.point(i, options.len());
                    }
                    cx.notify();
                }))
                .child(Input::new(&input));
            let under = match problem {
                Some(problem) => Some(caption(t, problem_text(s, problem), t.signal.danger)),
                None => hint.map(|hint| caption(t, hint, t.text.tertiary)),
            };
            fields.push(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap(px_rems(16))
                    .px(px_rems(16))
                    .py(px_rems(6))
                    .child(label_cell(t, label))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px_rems(4))
                            .child(field_box)
                            .children(under)
                            .when(
                                field == Field::Key
                                    && form.compat() == navak_core::provider::Compat::Anthropic,
                                |cell| {
                                    cell.child(
                                        h_flex()
                                            .gap(px_rems(6))
                                            .items_center()
                                            .child(crate::ui::icon(
                                                IconName::TriangleAlert,
                                                13,
                                                t.attention.text,
                                            ))
                                            .child(
                                                caption(t, s.warning, t.text.secondary)
                                                    .flex_1()
                                                    .min_w_0(),
                                            ),
                                    )
                                },
                            ),
                    )
                    .into_any_element(),
            );
        }
        let mut runtimes = h_flex()
            .id("provider-agent-choices")
            .flex_1()
            .flex_wrap()
            .items_center()
            .gap(px_rems(6))
            .when(form.editing.is_none(), |row| {
                row.role(gpui_kit::Role::Group).aria_label(s.agent)
            });
        for (api, name) in [
            (navak_core::provider::Compat::Anthropic, "Claude Code"),
            (navak_core::provider::Compat::OpenAiResponses, "Codex"),
        ] {
            let chosen = form.compat() == api;
            if let Some(at) = index(&Opt::Api(api)) {
                let kind = if chosen {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Ghost
                };
                runtimes = runtimes.child(
                    row_button(t, ("providers-option", at), kind, name, scx.focused(at))
                        .when(chosen, |button| {
                            button.child(crate::ui::icon(IconName::Check, 13, t.text.primary))
                        })
                        .role(gpui_kit::Role::Button)
                        .aria_label(name)
                        .aria_toggled(if chosen {
                            gpui_kit::Toggled::True
                        } else {
                            gpui_kit::Toggled::False
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.activate_option(at, window, cx)
                        })),
                );
            } else if chosen {
                runtimes = runtimes.child(caption(t, name, t.text.primary));
            }
        }
        fields.push(
            h_flex()
                .w_full()
                .items_start()
                .gap(px_rems(16))
                .px(px_rems(16))
                .py(px_rems(6))
                .child(label_cell(t, s.agent))
                .child(runtimes)
                .into_any_element(),
        );

        let saving = form.saving.is_some();
        let mut actions = h_flex().gap(px_rems(8)).items_center().flex_wrap();
        if let Some(at) = index(&Opt::Save) {
            actions = actions.child(self.button(
                scx,
                at,
                ButtonKind::Primary,
                if saving { s.saving } else { s.save },
                cx,
            ));
        }
        if let Some(at) = index(&Opt::CheckDraft) {
            let label = if matches!(form.check, Some((_, Check::Running))) {
                s.checking
            } else {
                s.check_draft
            };
            actions = actions.child(self.button(scx, at, ButtonKind::Secondary, label, cx));
        }
        if let Some(at) = index(&Opt::Cancel) {
            actions = actions.child(self.button(scx, at, ButtonKind::Ghost, s.cancel, cx));
        }
        let check = form
            .check
            .as_ref()
            .map(|(_, check)| check_words(s, check))
            .map(|(words, tone)| {
                caption(
                    t,
                    words,
                    match tone {
                        Tone::Good => t.signal.success,
                        Tone::Bad => t.signal.danger,
                        Tone::Attention => t.attention.text,
                        Tone::Quiet => t.text.tertiary,
                    },
                )
            });
        let refusal = form
            .refusal
            .as_ref()
            .map(|refusal| caption(t, refusal_words(s, refusal), t.signal.danger));

        let fields_column = v_flex()
            .gap(px_rems(14))
            .child(
                div()
                    .text_role(t.font.subtitle)
                    .text_color(t.text.primary)
                    .child(heading),
            )
            .child(group(t, fields))
            .children(refusal)
            .children(check);
        // The fields scroll; Save, Check and Cancel stay pinned under them,
        // so a low window never hides them below its edge.
        v_flex()
            .size_full()
            .child(
                scrolling(fields_column.into_any_element())
                    .flex_1()
                    .min_h_0(),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .max_w(px_rems(super::OPTIONS_MAX_PX + 2 * FRAME_PAD_PX))
                    .px(px_rems(FRAME_PAD_PX))
                    .pt(px_rems(12))
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px_rems(12))
                    .child(actions)
                    .when(typing.is_some(), |row| {
                        row.child(caption(t, s.form_keys, t.text.tertiary))
                    }),
            )
            .into_any_element()
    }
}

/// What the section adds to the padding the screen gives a section that
/// scrolls itself, to line up with the other sections.
const FRAME_PAD_PX: u16 = 12;

thread_local! {
    static LOCAL_ZONE: jiff::tz::TimeZone = jiff::tz::TimeZone::system();
}

fn now_ms() -> Timestamp {
    jiff::Timestamp::now().as_millisecond()
}

/// The section's own scrolling column, padded and as wide as the screen
/// gives the other sections.
fn scrolling(content: AnyElement) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id("providers-scroll")
        .overflow_y_scroll()
        .px(px_rems(FRAME_PAD_PX))
        .pb(px_rems(12))
        .child(
            div()
                .w_full()
                .max_w(px_rems(super::OPTIONS_MAX_PX))
                .child(content),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Language;

    fn strings() -> &'static ProvidersStrings {
        &Language::English.strings().providers
    }

    fn limited(resume_at: Option<Timestamp>) -> ProviderState {
        ProviderState {
            status: ProviderStatus::LimitReached,
            problem: None,
            checked_at: None,
            resume_at,
        }
    }

    #[test]
    fn a_limit_shows_when_it_ends_if_the_engine_knows() {
        let s = strings();
        let tz = jiff::tz::TimeZone::UTC;
        // 2026-12-08 10:00 UTC, the limit ends at 14:30 the same day.
        let now: Timestamp = 1_796_724_000_000;
        let at = now + (4 * 60 + 30) * 60_000;
        let line = provider_state_line(s, &limited(Some(at)), now, &tz);
        assert!(line.starts_with(s.status_limit), "{line}");
        assert!(line.contains("14:30"), "no reset time in {line:?}");
        // Without a time from the engine the line names only the state.
        assert_eq!(
            provider_state_line(s, &limited(None), now, &tz),
            s.status_limit
        );
    }
}

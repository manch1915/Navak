//! What the feed says about the session's agent: its mark and name in the
//! header, the full-access mark of a Codex session while that mode is
//! stored or may be in force, and the notice when Codex's Windows sandbox
//! is not set up, with the steps behind a «how to set it up» link that is
//! also a command of the palette ([`ToggleSandboxHelp`]).
//!
//! What to show comes from the session's switches
//! ([`crate::switches::Switches::notes`]); nothing here runs anything for
//! the user: the notice names the command, the user runs it.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, div,
};
use navak_core::model::AgentKind;

use super::FeedView;
use super::row::caption;
use crate::new_session::AgentNotes;
use crate::new_session::strings::SANDBOX_COMMAND;
use crate::theme::{NavakTokens, TextRoleStyle as _, mono_font};

gpui_kit::actions!(
    feed,
    [
        /// Shows or hides how to set up Codex's sandbox, under its notice.
        ToggleSandboxHelp,
    ]
);

/// The agent's mark and name, for the header's second line.
pub(super) fn agent_line(t: &NavakTokens, feed: &FeedView, agent: AgentKind) -> AnyElement {
    h_flex()
        .gap(t.space.xs)
        .items_center()
        .child(crate::agent_mark::mark(t, agent))
        .child(caption(
            t,
            crate::switches_view::agent_name(&feed.strings.switches, agent),
            t.text.tertiary,
        ))
        .into_any_element()
}

/// The header's mark of a session in a dangerous mode (Codex's full
/// access, Claude Code's `bypassPermissions`), or of a Codex session whose
/// mode is not known yet (it may be full access): words in a frame of the
/// error colour, so it reads without colour too.
pub(super) fn full_access_mark(
    t: &NavakTokens,
    feed: &FeedView,
    agent: AgentKind,
) -> Option<AnyElement> {
    let s = &feed.strings.agents;
    let words = if feed.agent_notes.full_access {
        match agent {
            AgentKind::Codex => s.full_access,
            AgentKind::Claude | AgentKind::Other(_) => s.no_questions,
        }
    } else if feed.agent_notes.access_unknown {
        s.access_unknown
    } else {
        return None;
    };
    Some(
        div()
            .flex_shrink_0()
            .px(t.space.sm)
            .h(t.size.row)
            .flex()
            .items_center()
            .rounded(t.radius.md)
            .border_1()
            .border_color(t.session.error.icon)
            .bg(t.session.error.label)
            .text_role(t.font.caption)
            .font_weight(t.font.strong.weight)
            .text_color(t.session.error.label_text)
            .child(words)
            .into_any_element(),
    )
}

/// The notice under the header when Codex's sandbox is not set up.
pub(super) fn sandbox_notice(
    t: &NavakTokens,
    feed: &FeedView,
    cx: &mut Context<FeedView>,
) -> Option<AnyElement> {
    if !feed.agent_notes.sandbox_not_ready {
        return None;
    }
    let s = &feed.strings.agents;
    let open = feed.sandbox_help;
    let responses = feed.agent_notes.responses_sandbox_not_ready;
    let view = cx.entity();
    let link = Button::new("sandbox-help")
        .link()
        .small()
        .label(if open { s.sandbox_hide } else { s.sandbox_link })
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| this.toggle_sandbox_help(cx));
        });
    let steps = (open && !responses).then(|| {
        v_flex()
            .gap(t.space.xs)
            .child(caption(t, s.sandbox_steps, t.text.secondary).whitespace_normal())
            .child(
                div()
                    .id("sandbox-command")
                    .self_start()
                    .px(t.space.sm)
                    .py(t.space.xxs)
                    .rounded(t.radius.sm)
                    .bg(t.surface.hover)
                    .font_family(mono_font())
                    .text_role(t.font.body)
                    .text_color(t.text.primary)
                    .child(SharedString::from(SANDBOX_COMMAND)),
            )
            .child(caption(t, s.sandbox_after, t.text.secondary).whitespace_normal())
    });
    Some(
        v_flex()
            .id("sandbox-notice")
            .flex_shrink_0()
            .mx(t.space.xl)
            .mt(t.space.sm)
            .p(t.space.sm)
            .gap(t.space.xs)
            .rounded(t.radius.md)
            .border_1()
            .border_color(t.session.error.icon)
            .bg(t.surface.raised)
            .child(
                h_flex()
                    .gap(t.space.sm)
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .text_role(t.font.body)
                            .text_color(t.text.primary)
                            .child(if responses {
                                s.responses_sandbox_title
                            } else {
                                s.sandbox_title
                            }),
                    )
                    .children((!responses).then_some(link)),
            )
            .children(steps)
            .into_any_element(),
    )
}

impl FeedView {
    /// What the session's switches say about its agent.
    pub fn set_agent_notes(&mut self, notes: AgentNotes, cx: &mut Context<Self>) {
        if self.agent_notes != notes {
            if !notes.sandbox_not_ready || notes.responses_sandbox_not_ready {
                self.sandbox_help = false;
            }
            self.agent_notes = notes;
            cx.emit(super::HeaderChanged);
            cx.notify();
        }
    }

    /// What the feed shows about the agent, for probes.
    pub fn agent_notes(&self) -> AgentNotes {
        self.agent_notes
    }

    /// Whether the sandbox steps show, for probes.
    pub fn sandbox_help_open(&self) -> bool {
        self.sandbox_help
    }

    /// Shows or hides the steps under the sandbox notice; nothing while
    /// there is no notice.
    pub fn toggle_sandbox_help(&mut self, cx: &mut Context<Self>) {
        if self.agent_notes.sandbox_not_ready && !self.agent_notes.responses_sandbox_not_ready {
            self.sandbox_help = !self.sandbox_help;
            cx.notify();
        }
    }

    pub(super) fn sandbox_help_action(
        &mut self,
        _: &ToggleSandboxHelp,
        _: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sandbox_help(cx);
    }
}

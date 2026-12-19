//! The updates section: the running version, local dictation model downloads, what the last check found,
//! how often updates are looked for, and the commands of updates ("Check
//! now", "Restart and update", "Revert"). The commands are the palette's:
//! the same confirmation and notifications follow.

use gpui_kit::component::{Icon, IconName, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Action, AnyElement, App, Context, Entity, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use super::SettingsView;
use super::section::{Section, SectionCx, group, row, row_button};
use super::strings::SettingsStrings;
use crate::theme::{TextRoleStyle as _, px_rems};
use crate::ui::ButtonKind;
use crate::update::view::{CheckForUpdates, RestartAndUpdate, RevertUpdate, Summary, UpdateView};
use crate::voice_models::{OPTION_COUNT, VoiceModels};

/// A command of the section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Check now.
    Check,
    /// Restart into the downloaded version.
    Apply,
    /// Back to the previous version.
    Revert,
}

/// The commands offered for `summary`, in drawing order.
pub fn commands(summary: &Summary) -> Vec<Command> {
    let mut out = Vec::new();
    if summary.can_apply {
        out.push(Command::Apply);
    }
    if summary.can_check {
        out.push(Command::Check);
    }
    if summary.can_revert {
        out.push(Command::Revert);
    }
    out
}

fn action_of(command: Command) -> Box<dyn Action> {
    match command {
        Command::Check => Box::new(CheckForUpdates),
        Command::Apply => Box::new(RestartAndUpdate),
        Command::Revert => Box::new(RevertUpdate),
    }
}

/// The interval in words; `None` is "off".
pub fn interval_text(s: &SettingsStrings, every: Option<std::time::Duration>) -> String {
    match every {
        Some(every) => {
            let hours = every.as_secs().div_ceil(3600).max(1);
            s.auto_every.replace("{n}", &hours.to_string())
        }
        None => s.auto_off.to_owned(),
    }
}

/// The updates section.
pub struct Updates {
    update: Entity<UpdateView>,
    models: VoiceModels,
}

impl Updates {
    /// Reads `update`.
    pub fn new(update: Entity<UpdateView>) -> Self {
        Self::with_models(update, VoiceModels::default())
    }

    pub(super) fn with_models(update: Entity<UpdateView>, models: VoiceModels) -> Self {
        Self { update, models }
    }
}

impl Section for Updates {
    fn id(&self) -> &'static str {
        "updates"
    }

    fn icon(&self) -> Icon {
        Icon::new(IconName::RefreshCw)
    }

    fn title(&self, s: &SettingsStrings) -> &'static str {
        s.updates
    }

    fn hint(&self, s: &SettingsStrings) -> &'static str {
        s.updates_hint
    }

    fn options(&self, cx: &App) -> usize {
        OPTION_COUNT + commands(&self.update.read(cx).summary()).len()
    }

    fn shown(&mut self, _window: &mut Window, cx: &mut Context<SettingsView>) {
        self.models.shown(cx);
    }

    fn activate(&mut self, option: usize, window: &mut Window, cx: &mut Context<SettingsView>) {
        if option < OPTION_COUNT {
            self.models.activate(option, cx);
            return;
        }
        let summary = self.update.read(cx).summary();
        if let Some(command) = commands(&summary).get(option - OPTION_COUNT) {
            window.dispatch_action(action_of(*command), cx);
        }
    }

    fn render(
        &mut self,
        scx: &SectionCx,
        _window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) -> AnyElement {
        let t = scx.tokens;
        let s = &scx.strings.settings;
        let summary = self.update.read(cx).summary();
        let buttons = commands(&summary)
            .into_iter()
            .enumerate()
            .map(|(index, command)| {
                let option = OPTION_COUNT + index;
                let (label, kind) = match command {
                    Command::Apply => (s.restart_update, ButtonKind::Primary),
                    Command::Check => (s.check_now, ButtonKind::Secondary),
                    Command::Revert => (s.revert, ButtonKind::Secondary),
                };
                row_button(
                    t,
                    ("settings-update", index),
                    kind,
                    label,
                    scx.focused(option),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate_option(option, window, cx);
                }))
                .into_any_element()
            })
            .collect::<Vec<_>>();
        let status = div()
            .max_w(px_rems(420))
            .text_role(t.font.body)
            .text_color(if summary.warning {
                t.attention.text
            } else {
                t.text.secondary
            })
            .child(summary.status.clone());
        v_flex()
            .gap(px_rems(16))
            .child(group(
                t,
                vec![
                    row(
                        t,
                        s.version,
                        None,
                        div()
                            .text_role(t.font.code)
                            .text_color(t.text.primary)
                            .child(summary.version.clone()),
                    )
                    .into_any_element(),
                    self.models.render(scx, cx),
                    v_flex()
                        .w_full()
                        .child(
                            v_flex()
                                .px(px_rems(16))
                                .py(px_rems(12))
                                .gap(px_rems(6))
                                .child(
                                    div()
                                        .text_role(t.font.strong)
                                        .text_color(t.text.primary)
                                        .child(s.status),
                                )
                                .child(status)
                                .when(!buttons.is_empty(), |column| {
                                    column.child(
                                        h_flex()
                                            .pt(px_rems(6))
                                            .flex_wrap()
                                            .gap(px_rems(8))
                                            .children(buttons),
                                    )
                                }),
                        )
                        .into_any_element(),
                    row(
                        t,
                        s.auto_check,
                        Some(s.auto_hint.into()),
                        div()
                            .text_role(t.font.body)
                            .text_color(t.text.secondary)
                            .child(interval_text(s, summary.interval)),
                    )
                    .into_any_element(),
                ],
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::update::after::After;
    use crate::update::view::summary_of;
    use crate::update::{Failure, Off, Phase};

    fn summary(phase: Phase, after: After, installed: bool) -> Summary {
        let strings = crate::i18n::Language::Russian.strings();
        summary_of(
            strings,
            &phase,
            &after,
            installed,
            Some(Duration::from_secs(6 * 3600)),
            "update.log",
        )
    }

    #[test]
    fn updates_off_offer_no_command_and_say_why() {
        let off = summary(Phase::Off(Off::NoKeys), After::Nothing, false);
        assert!(commands(&off).is_empty());
        assert_eq!(off.interval, None, "nothing is checked automatically");
        assert!(!off.status.is_empty());
    }

    #[test]
    fn idle_offers_a_check_and_a_failure_is_a_warning() {
        let idle = summary(Phase::Idle, After::Nothing, true);
        assert_eq!(commands(&idle), [Command::Check]);
        assert!(!idle.warning);
        let failed = summary(Phase::Failed(Failure::Network), After::Nothing, true);
        assert!(failed.warning);
        assert_eq!(commands(&failed), [Command::Check]);
        let checking = summary(Phase::Checking, After::Nothing, true);
        assert!(commands(&checking).is_empty(), "one check at a time");
    }

    #[test]
    fn an_engine_that_did_not_come_back_offers_the_way_back() {
        let version = crate::update::current_version();
        let after = After::EngineNotBack {
            to: version,
            rollback: Some(std::path::PathBuf::from("old.nupkg")),
        };
        let back = summary(Phase::UpToDate, after, true);
        assert!(back.warning);
        assert_eq!(commands(&back), [Command::Check, Command::Revert]);
    }

    #[test]
    fn the_interval_reads_in_hours() {
        let s = &crate::i18n::Language::English.strings().settings;
        assert_eq!(
            interval_text(s, Some(Duration::from_secs(6 * 3600))),
            "Every 6 h"
        );
        assert_eq!(interval_text(s, Some(Duration::from_secs(60))), "Every 1 h");
        assert_eq!(interval_text(s, None), "Off");
    }
}

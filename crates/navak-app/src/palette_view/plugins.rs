//! Discovery belongs to one opening of the normal palette. Only one page or activation
//! request is outstanding, and an old answer cannot populate a reopened palette.
use super::{Choice, Entry, PaletteView};
use crate::commands::Group;
use crate::engine::{ActionError, PanelOp, PanelReply, PanelRequest, RequestId};
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::{Context, EventEmitter, Task, Window};
use navak_ipc::{PluginRequest, PluginResult};
use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

pub(crate) const REQUESTS: u64 =
    (crate::settings_view::plugins::REQUESTS + crate::side_panel::cards::CARDS_REQUESTS) / 2;
pub(crate) fn owns(id: RequestId) -> bool {
    (REQUESTS..crate::side_panel::cards::CARDS_REQUESTS).contains(&id.0)
}

#[derive(PartialEq, Eq)]
struct InstalledCommandSource {
    review: String,
    uses_session: bool,
}

#[derive(Default)]
pub(super) struct Discovery {
    sequence: u64,
    pub(super) confirmed: u64,
    pub(super) unconfirmed: u64,
    pub(super) activated: usize,
    pub(super) listings: usize,
    pending: Option<(RequestId, PluginRequest)>,
    queue: VecDeque<PluginRequest>,
    installed: BTreeMap<String, InstalledCommandSource>,
    listing: BTreeMap<String, InstalledCommandSource>,
    poll: Option<Task<()>>,
}
impl Discovery {
    pub(super) fn reset(&mut self) {
        self.activated = 0;
        self.listings = 0;
        self.pending = None;
        self.queue.clear();
        self.installed.clear();
        self.listing.clear();
        self.poll = None;
    }
    fn ticket(&mut self, run: bool) -> RequestId {
        self.sequence += 1;
        RequestId(REQUESTS + self.sequence * 2 + u64::from(run))
    }
}

impl EventEmitter<PanelRequest> for PaletteView {}

impl PaletteView {
    pub(crate) fn invalidate_plugins(
        &mut self,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open || self.picker.is_some() {
            return;
        }
        self.extensions.reset();
        if self
            .corpus()
            .entries
            .iter()
            .any(|e| matches!(e.choice, Choice::Plugin { .. }))
        {
            let mut corpus = self.corpus().clone();
            corpus
                .entries
                .retain(|e| !matches!(e.choice, Choice::Plugin { .. }));
            self.refresh(corpus, window, cx);
        }
        if connected {
            self.discover_plugins(cx);
        }
    }

    pub(crate) fn discover_plugins(&mut self, cx: &mut Context<Self>) {
        self.list_if_idle(cx);
        self.extensions.poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this.update(cx, |p, cx| p.list_if_idle(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    fn list_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.open && self.picker.is_none() && self.extensions.pending.is_none() {
            self.extensions
                .queue
                .push_back(PluginRequest::List { after: None });
            self.discover_next(cx);
        }
    }

    fn finish_listing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let installed = std::mem::take(&mut self.extensions.listing);
        let current = |e: &Entry| match &e.choice {
            Choice::Plugin { id, review, .. } => {
                installed.get(id).is_some_and(|p| &p.review == review)
            }
            _ => true,
        };
        if !self.corpus().entries.iter().all(current) {
            let mut corpus = self.corpus().clone();
            corpus.entries.retain(current);
            self.refresh(corpus, window, cx);
        }
        for (id, source) in &installed {
            if self.extensions.installed.get(id) != Some(source) {
                self.extensions
                    .queue
                    .push_back(PluginRequest::ListCommands {
                        id: id.clone(),
                        review: source.review.clone(),
                    });
            }
        }
        self.extensions.installed = installed;
    }

    fn discover_next(&mut self, cx: &mut Context<Self>) {
        if let Some(op) = self.extensions.queue.pop_front() {
            let request = self.extensions.ticket(false);
            self.extensions.pending = Some((request, op.clone()));
            cx.emit(PanelRequest {
                request,
                op: PanelOp::Plugins(op),
            });
        }
    }

    pub(crate) fn run_plugin(
        &mut self,
        choice: &Choice,
        session: Option<navak_core::model::SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Choice::Plugin {
            id,
            review,
            command,
            uses_session,
        } = choice
        else {
            return;
        };
        let request = self.extensions.ticket(true);
        let op = if *uses_session {
            let Some(session) = session else {
                self.extensions.unconfirmed += 1;
                window.push_notification(
                    Notification::new().message(self.strings.palette.command_session_required),
                    cx,
                );
                return;
            };
            PluginRequest::InSession {
                id: id.to_owned(),
                review: review.to_owned(),
                session,
                operation: navak_ipc::SessionPluginAction::Command(command.to_owned()),
            }
        } else {
            PluginRequest::RunCommand {
                id: id.to_owned(),
                review: review.to_owned(),
                command: command.to_owned(),
            }
        };
        cx.emit(PanelRequest {
            request,
            op: PanelOp::Plugins(op),
        });
    }

    pub(crate) fn plugin_answer(
        &mut self,
        request: RequestId,
        outcome: Result<PanelReply, ActionError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = match outcome {
            Ok(PanelReply::Plugins(reply)) => Some(*reply),
            _ => None,
        };
        if (request.0 - REQUESTS) % 2 == 1 {
            if result == Some(PluginResult::CommandFinished) {
                self.extensions.confirmed += 1;
            } else {
                self.extensions.unconfirmed += 1;
                window.push_notification(
                    Notification::new().message(self.strings.palette.command_unconfirmed),
                    cx,
                );
            }
            return;
        }
        if !self.open
            || self.picker.is_some()
            || self
                .extensions
                .pending
                .as_ref()
                .is_none_or(|(ticket, _)| *ticket != request)
        {
            return;
        }
        let Some((_, op)) = self.extensions.pending.take() else {
            return;
        };
        match (op, result) {
            (
                PluginRequest::List { after },
                Some(PluginResult::Page {
                    plugins,
                    next_after,
                }),
            ) => {
                self.extensions.listing.extend(
                    plugins
                        .into_iter()
                        .filter(crate::settings_view::plugins::eligible)
                        .map(|p| {
                            let uses_session =
                                crate::settings_view::plugins::command_uses_session(&p);
                            (
                                p.id,
                                InstalledCommandSource {
                                    review: p.review,
                                    uses_session,
                                },
                            )
                        }),
                );
                if let Some(next) = next_after.filter(|n| Some(n) > after.as_ref()) {
                    self.extensions
                        .queue
                        .push_back(PluginRequest::List { after: Some(next) });
                } else {
                    self.extensions.listings += 1;
                    self.finish_listing(window, cx);
                }
            }
            (PluginRequest::List { .. }, _) => {
                self.extensions.listing.clear();
                self.finish_listing(window, cx);
            }
            (
                PluginRequest::ListCommands { id, review },
                Some(PluginResult::Commands { commands }),
            ) => {
                self.extensions.activated += 1;
                if commands.is_empty() {
                    self.discover_next(cx);
                    return;
                }
                let masker =
                    crate::secrets::Redaction::installed_masker(cx, self.strings.secrets.lang);
                let Some(grant) = self
                    .extensions
                    .installed
                    .get(&id)
                    .filter(|grant| grant.review == review)
                else {
                    self.discover_next(cx);
                    return;
                };
                let uses_session = grant.uses_session;
                let source = masker.mask_owned(id.clone());
                let mut corpus = self.corpus().clone();
                corpus
                    .entries
                    .extend(commands.into_iter().map(|(command, title)| Entry {
                        choice: Choice::Plugin {
                            id: id.clone(),
                            review: review.clone(),
                            command,
                            uses_session,
                        },
                        title: masker.mask_owned(title),
                        words: source.clone(),
                        detail: source.clone(),
                        group: Some(Group::Plugins),
                        inert: false,
                    }));
                self.refresh(corpus, window, cx);
            }
            _ => {}
        }
        self.discover_next(cx);
    }
}

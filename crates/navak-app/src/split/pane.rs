//! One pane of the split window: the feed, the request card, the message
//! queue, the field and its switches of one session, wired to the window.
//!
//! Every view of a pane draws its request ids above the pane's base
//! ([`super::request_base`]) and its feed reads under the pane's slot, so
//! the window hands each answer back to the pane that asked. The window's
//! handlers get the pane's slot with every request, never "the" pane.

use std::collections::HashMap;
use std::rc::Weak;

use gpui_kit::{
    AppContext as _, Context, Entity, EntityId, Focusable as _, Global, Subscription, Window,
};

use crate::composer::desk::{DraftShelf, Shelf};
use crate::composer_view::{ComposerDrafts, ComposerLeave, ComposerRequest, ComposerView};
use crate::engine::FeedTicket;
use crate::feed_view::{FeedRequest, FeedView, FocusPanel};
use crate::i18n::Strings;
use crate::queue_view::{ComposerStop, QueueCommand, QueueView};
use crate::requests_view::{RequestsChanged, RequestsLeave, RequestsRequest, RequestsView};
use crate::switches_view::{SwitchesCommand, SwitchesView};
use crate::window::MainWindow;

/// The views of one session in the window.
pub struct Pane {
    /// The pane's slot (see [`super::layout`]).
    pub slot: u8,
    /// How many panes stood in this slot before this one.
    pub generation: u64,
    /// The feed.
    pub feed: Entity<FeedView>,
    /// The message field under the feed.
    pub composer: Entity<ComposerView>,
    /// The card of what the agent asks, between the feed and the field.
    pub requests: Entity<RequestsView>,
    /// The message queue over the field.
    pub queue: Entity<QueueView>,
    /// The switches under the field.
    pub switches: Entity<SwitchesView>,
    _subscriptions: Vec<Subscription>,
}

impl Pane {
    /// A pane in `slot` for the `generation`-th time, its feed numbering
    /// its openings after `after` (the slot's last ticket).
    pub fn new(
        slot: u8,
        generation: u64,
        after: FeedTicket,
        strings: &'static Strings,
        window: &mut Window,
        cx: &mut Context<MainWindow>,
    ) -> Self {
        let base = super::request_base(slot, generation);
        let feed = cx.new(|cx| {
            let mut feed = FeedView::new(strings, window, cx);
            feed.continue_after(after);
            feed
        });
        let shelf = window_shelf(cx);
        let composer = cx.new(|cx| {
            let mut composer = ComposerView::new(strings, window, cx);
            composer.set_request_base(base);
            composer.share_drafts(shelf);
            composer
        });
        // The field's history reads the messages the feed shows.
        composer.update(cx, |composer, _| composer.set_feed(feed.clone()));
        let requests = cx.new(|cx| {
            let mut requests = RequestsView::new(strings, window, cx);
            requests.set_request_base(base);
            requests
        });
        let queue = cx.new(|cx| {
            let mut queue = QueueView::new(strings, composer.clone(), cx);
            queue.set_request_base(base);
            queue
        });
        let switches = cx.new(|cx| {
            let mut switches = SwitchesView::new(strings, cx);
            switches.set_request_base(base);
            switches
        });
        composer.update(cx, |composer, _| {
            composer.set_switches(switches.clone().into());
            composer.set_queue(queue.downgrade());
        });
        let mut subscriptions = vec![
            cx.subscribe(
                &composer,
                |this, _, op: &navak_ipc::DictationRequest, cx| {
                    this.send_dictation(*op, cx);
                },
            ),
            cx.subscribe(&feed, |this, _, request: &FeedRequest, _| {
                this.send_feed(request.0.clone());
            }),
            cx.subscribe_in(&feed, window, |this, _, _: &FocusPanel, window, cx| {
                this.focus_sidebar(window, cx);
            }),
            cx.subscribe_in(
                &composer,
                window,
                move |this, _, request: &ComposerRequest, window, cx| {
                    this.send_message(slot, request.0.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                &composer,
                window,
                move |this, _, _: &ComposerDrafts, window, cx| {
                    let others: Vec<_> = this
                        .panes_in_order()
                        .into_iter()
                        .filter(|pane| pane.slot != slot)
                        .map(|pane| pane.composer.clone())
                        .collect();
                    for composer in others {
                        composer.update(cx, |composer, cx| composer.settle(window, cx));
                    }
                },
            ),
            cx.subscribe_in(
                &composer,
                window,
                move |this, _, _: &ComposerLeave, window, cx| {
                    if let Some(pane) = this.pane(slot) {
                        let feed = pane.feed.clone();
                        feed.update(cx, |feed, cx| feed.take_focus(window, cx));
                    }
                },
            ),
            cx.subscribe_in(
                &requests,
                window,
                move |this, _, request: &RequestsRequest, window, cx| {
                    this.send_answer(slot, request.0.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                &requests,
                window,
                move |this, _, _: &RequestsLeave, window, cx| {
                    let Some(pane) = this.pane(slot) else {
                        return;
                    };
                    let (composer, feed) = (pane.composer.clone(), pane.feed.clone());
                    let taken = composer.update(cx, |composer, cx| composer.take_focus(window, cx));
                    if !taken {
                        feed.update(cx, |feed, cx| feed.take_focus(window, cx));
                    }
                },
            ),
            cx.subscribe_in(
                &feed,
                window,
                move |this, _, _: &crate::tasks_view::UseSuggestion, window, cx| {
                    if let Some(pane) = this.pane(slot) {
                        let (feed, composer) = (pane.feed.clone(), pane.composer.clone());
                        crate::tasks_view::accept(&feed, &composer, false, window, cx);
                    }
                },
            ),
            cx.subscribe(&requests, |_, _, _: &RequestsChanged, cx| {
                // The status bar counts the waiting requests.
                cx.notify();
            }),
            cx.subscribe(&queue, move |this, _, command: &QueueCommand, cx| {
                this.send_queue(slot, command.0.clone(), cx);
            }),
            cx.subscribe(&composer, move |this, _, _: &ComposerStop, cx| {
                if let Some(pane) = this.pane(slot) {
                    pane.queue.clone().update(cx, |queue, cx| queue.stop(cx));
                }
            }),
            // The window's bar repeats the header of the pane in front.
            cx.subscribe(&feed, |_, _, _: &crate::feed_view::HeaderChanged, cx| {
                cx.notify();
            }),
            cx.subscribe(&feed, move |this, _, _: &crate::feed_view::FeedStop, cx| {
                if let Some(pane) = this.pane(slot) {
                    pane.queue.clone().update(cx, |queue, cx| queue.stop(cx));
                }
            }),
            cx.subscribe(&switches, move |this, _, command: &SwitchesCommand, cx| {
                this.send_switch(slot, command.0.clone(), cx);
            }),
            // The feed's header and notice follow what the switches know
            // of the agent: full access, a sandbox that is not set up.
            cx.observe(&switches, move |this, switches, cx| {
                let notes = switches.read(cx).model().notes();
                if let Some(pane) = this.pane(slot) {
                    let feed = pane.feed.clone();
                    feed.update(cx, |feed, cx| feed.set_agent_notes(notes, cx));
                }
            }),
        ];
        // Focus moving into any of the pane's views makes it the pane the
        // user works in: the sidebar's selection and the keys follow it.
        let handles = [
            feed.read(cx).focus_handle(cx),
            composer.read(cx).input_focus(cx),
            requests.read(cx).focus().clone(),
            queue.read(cx).focus_handle(cx),
            switches.read(cx).focus_handle(cx),
        ];
        for handle in handles {
            subscriptions.push(cx.on_focus_in(&handle, window, move |this, window, cx| {
                this.pane_focused(slot, window, cx);
            }));
        }
        Self {
            slot,
            generation,
            feed,
            composer,
            requests,
            queue,
            switches,
            _subscriptions: subscriptions,
        }
    }

    /// Whether a request id was drawn by this pane.
    pub fn asked(&self, request: crate::engine::RequestId) -> bool {
        super::asked_by(request, self.slot, self.generation)
    }
}

/// The drafts shelf of each window, by its main view; held by the fields of
/// its panes, so it goes with the last of them.
#[derive(Default)]
struct Shelves(HashMap<EntityId, Weak<std::cell::RefCell<Shelf>>>);

impl Global for Shelves {}

/// The drafts shelf the fields of this window's panes share: a pane that
/// opens a session gets what another pane left of its draft.
fn window_shelf(cx: &mut Context<MainWindow>) -> DraftShelf {
    let window = cx.entity_id();
    let shelves = &mut cx.default_global::<Shelves>().0;
    shelves.retain(|_, weak| weak.strong_count() > 0);
    if let Some(shelf) = shelves.get(&window).and_then(DraftShelf::upgrade) {
        return shelf;
    }
    let shelf = DraftShelf::default();
    shelves.insert(window, shelf.downgrade());
    shelf
}

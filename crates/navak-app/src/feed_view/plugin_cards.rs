//! Host deliveries populate the cache. Virtual list rendering only reads it.

use super::*;
use crate::feed::EntryId;
use crate::plugin_panel::PluginPanel;
use navak_plugins::{PanelError, PanelTree};
use std::collections::VecDeque;

/// Up to 6,400 checked nodes in snapshots per feed (32 cards of 200 nodes).
const MAX_CARDS: usize = 32;

#[derive(Default)]
pub(super) struct Cards(VecDeque<(EntryId, Entity<PluginPanel>)>);

impl Cards {
    pub(super) fn get(&self, entry: EntryId) -> Option<&Entity<PluginPanel>> {
        self.0
            .iter()
            .find(|(id, _)| *id == entry)
            .map(|(_, view)| view)
    }

    fn set(&mut self, entry: EntryId, card: Option<Entity<PluginPanel>>) -> Option<EntryId> {
        self.0.retain(|(id, _)| *id != entry);
        if let Some(card) = card {
            self.0.push_back((entry, card));
        }
        if self.0.len() > MAX_CARDS {
            self.0.pop_front().map(|(id, _)| id)
        } else {
            None
        }
    }
}

impl FeedView {
    /// Replace or remove the snapshot of a tool call. A late delivery for a closed feed
    /// or missing call is ignored. The host can subscribe to actions on the returned view.
    ///
    /// # Errors
    /// Returns the contract error for an invalid card before changing the cache.
    pub fn set_plugin_card(
        &mut self,
        ticket: FeedTicket,
        call: &str,
        tree: Option<PanelTree>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Option<Entity<PluginPanel>>, PanelError> {
        if self.model.ticket() != ticket {
            return Ok(None);
        }
        let feed = self.model.feed();
        let Some(entry) = feed.row_of_call(call).and_then(|index| feed.id_at(index)) else {
            return Ok(None);
        };
        let card = tree
            .map(|tree| PluginPanel::new_card(tree, self.strings.secrets.lang, window, cx))
            .transpose()?;
        let evicted = self.plugin_cards.set(entry, card.clone());
        for id in [Some(entry), evicted].into_iter().flatten() {
            if let Some(index) = feed
                .index_of(id)
                .filter(|i| *i < self.list_state.item_count())
            {
                self.list_state.remeasure_items(index..index + 1);
            }
        }
        cx.notify();
        Ok(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, WindowOptions};
    use navak_plugins::Node;

    #[gpui_kit::test]
    fn installed_panel_feed_scroll_reads_the_delivered_card_without_requests(
        cx: &mut TestAppContext,
    ) {
        use crate::feed::tests::{call, page, user};
        use gpui_kit::test::TestWindowExt as _;
        use std::{cell::Cell, rc::Rc};
        cx.update(gpui_kit::init);
        let (handle, feed) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    crate::theme::ThemeChoice::Light,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                cx.new(|cx| FeedView::new(crate::i18n::Language::English.strings(), window, cx))
            })
            .unwrap()
        });
        let requests = Rc::new(Cell::new(0usize));
        cx.update_window(handle, |_, window, cx| {
            let count = requests.clone();
            cx.subscribe(&feed, move |_, _: &FeedRequest, _| {
                count.set(count.get() + 1)
            })
            .detach();
            feed.update(cx, |view, cx| {
                let _ = view.model.select(Some(SessionId("card-fixture".into())));
                let ticket = view.model.ticket();
                let mut events: Vec<_> = (0..64)
                    .map(|i| user(&format!("user-{i}"), "fixture row"))
                    .collect();
                events.push(call("message", "tool", "fixture", serde_json::json!({})));
                view.on_update(ticket, FeedUpdate::Newest(page(events, None, Some(1))), cx);
                let row = view.model.feed().row_of_call("tool").unwrap();
                view.model.feed_mut().toggle(row);
                let tree = PanelTree {
                    root: Node::Text {
                        text: "Delivered card".into(),
                    },
                    node_count: 1,
                };
                assert!(
                    view.set_plugin_card(ticket, "tool", Some(tree), window, cx)
                        .unwrap()
                        .is_some()
                );
            });
            window.render_frame(cx);
        })
        .unwrap();
        let before = requests.get();
        for _ in 0..12 {
            cx.update_window(handle, |_, window, cx| {
                for end in [false, true] {
                    feed.update(cx, |view, cx| {
                        let row = if end {
                            view.model.feed().row_of_call("tool").unwrap()
                        } else {
                            0
                        };
                        view.list_state.scroll_to_reveal_item(row);
                        cx.notify();
                    });
                    window.render_frame(cx);
                }
                assert_eq!(
                    window.find(("plugin-text", 0usize)).label(),
                    Some("Delivered card")
                );
            })
            .unwrap();
        }
        assert_eq!(requests.get(), before);
    }

    #[gpui_kit::test]
    fn plugin_panel_cache_reuses_the_delivered_view_and_bounds_residency(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, view) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                crate::theme::install(
                    crate::theme::embedded_themes().unwrap(),
                    crate::theme::ThemeChoice::Light,
                    crate::theme::Density::default(),
                    window.appearance(),
                    cx,
                );
                let tree = PanelTree {
                    node_count: 1,
                    root: Node::Text {
                        text: "sample".into(),
                    },
                };
                PluginPanel::new_card(tree, navak_redact::Lang::En, window, cx).unwrap()
            })
            .unwrap()
        });
        let first = EntryId::sample(0);
        let mut cache = Cards::default();
        cache.set(first, Some(view.clone()));
        for _ in 0..100 {
            assert_eq!(cache.get(first).unwrap().entity_id(), view.entity_id());
        }
        for i in 1..=MAX_CARDS {
            cache.set(EntryId::sample(i as u32), Some(view.clone()));
        }
        assert!(cache.get(first).is_none());
        let last = EntryId::sample(MAX_CARDS as u32);
        assert_eq!(cache.get(last).unwrap().entity_id(), view.entity_id());
        cache.set(last, None);
        assert!(cache.get(last).is_none());
    }
}

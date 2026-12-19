//! Warm draws of the stand-in's single completed answer. Validate the text
//! handed to markdown outside the measured update. Never print row content.

use std::collections::HashSet;

use gpui_kit::{App, Entity};

use super::{FeedView, SETTLE_FRAMES, stats_line};
use crate::feed::EntryView;

const FRAMES: usize = 180;

pub(super) struct Scene {
    count: usize,
    settle: u32,
    computed: Option<u64>,
    sample_next: bool,
    work: Vec<f64>,
}

impl Scene {
    pub(super) fn from_env() -> Option<Self> {
        let count = match std::env::var("NAVAK_BENCH_MASK_VALUES").ok()?.as_str() {
            "0" => 0,
            "50" => 50,
            _ => return None,
        };
        Some(Self {
            count,
            settle: SETTLE_FRAMES,
            computed: None,
            sample_next: false,
            work: Vec::with_capacity(FRAMES),
        })
    }

    pub(super) fn take_sample(&mut self) -> bool {
        std::mem::take(&mut self.sample_next)
    }

    pub(super) fn record(&mut self, ms: f64) {
        self.work.push(ms);
    }

    pub(super) fn tick(&mut self, feed: &Entity<FeedView>, cx: &mut App) -> bool {
        let view = feed.read(cx);
        if self.settle > 0 {
            self.settle -= 1;
        } else {
            let computed = view.masks.computed();
            let boundary = self.computed.is_none() || self.work.len() == FRAMES;
            if view.drawn.get() != Some((0, 0))
                || self.computed.is_some_and(|before| computed != before)
                || (boundary && !self.matches(view))
            {
                println!("BENCH mask_scene_invalid expected={}", self.count);
                cx.quit();
                return false;
            }
            self.computed = Some(computed);
            if self.work.len() == FRAMES {
                if let Some(stats) = stats_line("mask_warm_work", &self.work) {
                    println!("RESULT {stats}");
                    println!(
                        "BENCH mask_verified bytes=102400 distinct={} warm_recomputes=0 frames={FRAMES}",
                        self.count
                    );
                }
                cx.quit();
                return false;
            }
            self.sample_next = true;
        }
        feed.update(cx, |_, cx| cx.notify());
        true
    }

    fn matches(&self, view: &FeedView) -> bool {
        let feed = view.model().feed();
        let Some(EntryView::AgentText {
            text,
            streaming: false,
        }) = feed.entry(0)
        else {
            return false;
        };
        let Some(id) = feed.id_at(0) else {
            return false;
        };
        let Some(shown) = view.texts.held_text(id) else {
            return false;
        };
        if feed.len() != 1 || text.len() != 102_400 || view.masker.known_generation() == 0 {
            return false;
        }
        let Some((body, tail)) = text.rsplit_once("\n\n") else {
            return false;
        };
        let words: Vec<_> = tail.split(' ').collect();
        if words.len() != 50 || words.iter().collect::<HashSet<_>>().len() != 50 {
            return false;
        }
        let secrets = view.masks.secrets(id);
        if self.count == 0 {
            return secrets.is_empty() && shown == text;
        }
        let label = view.strings.secrets.lang.label(navak_redact::KNOWN_SECRET);
        let Some((drawn_body, labels)) = shown.rsplit_once("\n\n") else {
            return false;
        };
        drawn_body == body
            && labels == vec![label.as_str(); self.count].join(" ")
            && secrets.len() == self.count
            && secrets
                .iter()
                .zip(words)
                .all(|(secret, word)| secret.value == word && secret.label == label)
    }
}

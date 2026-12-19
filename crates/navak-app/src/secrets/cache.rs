//! The masked form of each feed row, kept by the row's revision.
//!
//! A row is masked when it is first drawn or when it changed, never again
//! for the same revision: scrolling a long feed back and forth costs
//! nothing here. Only rows that hold a secret (or a held-back tail while
//! they stream) keep a copy; the others keep their revision alone.

use std::collections::HashMap;
use std::sync::Arc;

use navak_core::event::ToolInput;
use navak_ipc::ToolOutput;
use serde_json::Value;

use super::{Masker, Secret, Shown};
use crate::feed::{EntryId, EntryView, Feed};
use crate::feed_view::session::FullText;

/// The masked parts of one row.
#[derive(Debug, Default)]
pub struct RowMask {
    /// What an answer or reasoning row shows of its text.
    text: Option<Shown>,
    /// A call's arguments.
    input: Option<Value>,
    /// A call's arguments in the form every agent shares.
    canonical: Option<ToolInput>,
    /// The arguments of a call still streaming.
    partial: Option<String>,
    /// A call's output.
    output: Option<String>,
    /// Every secret of the row, in the order the row shows them.
    secrets: Vec<Secret>,
}

/// Masked rows by id. See the module documentation.
#[derive(Debug)]
pub struct MaskCache {
    on: bool,
    rows: HashMap<EntryId, (u32, Option<Box<RowMask>>)>,
    /// The set of known values the rows were masked with
    /// ([`Masker::known_generation`]): another one masks every row again.
    known: u64,
    /// Rows masked so far: for the test that drawing again masks nothing.
    computed: u64,
}

impl MaskCache {
    /// An empty cache for a masker that is `on` or not.
    pub fn new(on: bool) -> Self {
        Self {
            on,
            rows: HashMap::new(),
            known: 0,
            computed: 0,
        }
    }

    /// Whether rows are masked.
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// Switches masking; every row is masked again.
    pub fn set_on(&mut self, on: bool) {
        if self.on != on {
            self.on = on;
            self.rows.clear();
        }
    }

    /// Forgets every row: another session.
    pub fn clear(&mut self) {
        self.rows.clear();
    }

    /// Rows masked so far.
    pub fn computed(&self) -> u64 {
        self.computed
    }

    /// Masks row `index` unless its present revision is masked already
    /// with the same set of known values; whether it masked it now.
    pub fn prepare(&mut self, feed: &Feed, index: usize, masker: &Masker) -> bool {
        if !self.on || !masker.is_on() {
            return false;
        }
        if masker.known_generation() != self.known {
            // New fingerprints: a value just learned may be in rows masked before.
            self.known = masker.known_generation();
            self.rows.clear();
        }
        let Some(id) = feed.id_at(index) else {
            return false;
        };
        let revision = feed.revision(id);
        if self
            .rows
            .get(&id)
            .is_some_and(|(held, _)| *held == revision)
        {
            return false;
        }
        let Some(view) = feed.entry(index) else {
            return false;
        };
        self.computed += 1;
        self.rows.insert(id, (revision, row_mask(&view, masker)));
        true
    }

    /// Row `index` as it is drawn and copied: masked when on. `None` for a
    /// row that would need masking and was not prepared for its present
    /// revision: it shows nothing rather than an unmasked secret.
    pub fn view<'a>(&'a self, feed: &'a Feed, index: usize) -> Option<EntryView<'a>> {
        let view = feed.entry(index)?;
        if !self.on || !needs_mask(&view) {
            return Some(view);
        }
        let id = feed.id_at(index)?;
        let (revision, mask) = self.rows.get(&id)?;
        if *revision != feed.revision(id) {
            return None;
        }
        Some(match mask {
            Some(mask) => apply(view, mask),
            None => view,
        })
    }

    /// The secrets row `id` hides, as last masked.
    pub fn secrets(&self, id: EntryId) -> &[Secret] {
        match self.rows.get(&id) {
            Some((_, Some(mask))) => &mask.secrets,
            _ => &[],
        }
    }
}

/// Whether a row carries text from the agent or a tool.
fn needs_mask(view: &EntryView<'_>) -> bool {
    matches!(
        view,
        EntryView::AgentText { .. } | EntryView::Thinking { .. } | EntryView::Tool(_)
    )
}

fn row_mask(view: &EntryView<'_>, masker: &Masker) -> Option<Box<RowMask>> {
    let mut mask = RowMask::default();
    match view {
        EntryView::AgentText { text, streaming } | EntryView::Thinking { text, streaming } => {
            let shown = masker.shown(text, *streaming);
            if let Shown::Masked(masked) = &shown {
                mask.secrets.extend(masked.secrets.iter().cloned());
            }
            if shown == Shown::Same {
                return None;
            }
            mask.text = Some(shown);
        }
        EntryView::Tool(card) => {
            let found = &mut mask.secrets;
            mask.canonical = card
                .canonical
                .and_then(|canonical| masker.mask_tool_input(canonical, found));
            mask.input = card.input.and_then(|input| masker.mask_value(input, found));
            mask.partial = card
                .partial_input
                .and_then(|partial| masker.shown_text(partial, card.streaming, found));
            mask.output = card.result.as_ref().and_then(|result| {
                masker.mask(result.content).map(|masked| {
                    found.extend(masked.secrets);
                    masked.text
                })
            });
            if mask.canonical.is_none()
                && mask.input.is_none()
                && mask.partial.is_none()
                && mask.output.is_none()
            {
                return None;
            }
        }
        _ => return None,
    }
    Some(Box::new(mask))
}

fn apply<'a>(view: EntryView<'a>, mask: &'a RowMask) -> EntryView<'a> {
    match view {
        EntryView::AgentText { text, streaming } => EntryView::AgentText {
            text: shown_text(text, mask.text.as_ref()),
            streaming,
        },
        EntryView::Thinking { text, streaming } => EntryView::Thinking {
            text: shown_text(text, mask.text.as_ref()),
            streaming,
        },
        EntryView::Tool(mut card) => {
            if let Some(input) = &mask.input {
                card.input = Some(input);
            }
            if let Some(canonical) = &mask.canonical {
                card.canonical = Some(canonical);
            }
            if let Some(partial) = &mask.partial {
                card.partial_input = Some(partial);
            }
            if let (Some(output), Some(result)) = (&mask.output, card.result.as_mut()) {
                result.content = output;
            }
            EntryView::Tool(card)
        }
        other => other,
    }
}

fn shown_text<'a>(text: &'a str, shown: Option<&'a Shown>) -> &'a str {
    match shown {
        Some(Shown::Prefix(cut)) => text.get(..*cut).unwrap_or_default(),
        Some(Shown::Masked(masked)) => &masked.text,
        _ => text,
    }
}

impl Masker {
    /// `text` as [`Masker::shown`] gives it, owned, the secrets added to
    /// `found`; `None` when it is shown as it is.
    pub fn shown_text(
        &self,
        text: &str,
        streaming: bool,
        found: &mut Vec<Secret>,
    ) -> Option<String> {
        match self.shown(text, streaming) {
            Shown::Same => None,
            Shown::Prefix(cut) => Some(text.get(..cut).unwrap_or_default().to_owned()),
            Shown::Masked(masked) => {
                found.extend(masked.secrets);
                Some(masked.text)
            }
        }
    }
}

/// Masked copies of whole tool outputs fetched for their cards, by call.
#[derive(Debug, Default)]
pub struct WholeMasks {
    /// Per call: the output masked and the copy shown for it (the same
    /// `Arc` when it holds no secret).
    outputs: HashMap<String, (Arc<FullText>, Arc<FullText>)>,
    /// The set of known values the outputs were masked with.
    known: u64,
}

impl WholeMasks {
    /// What to show of the fetched output `source` of call `tool`: masked
    /// once per fetched output.
    pub fn get(&mut self, tool: &str, source: &Arc<FullText>, masker: &Masker) -> Arc<FullText> {
        if !masker.is_on() {
            return Arc::clone(source);
        }
        if masker.known_generation() != self.known {
            self.known = masker.known_generation();
            self.outputs.clear();
        }
        if let Some((held, shown)) = self.outputs.get(tool)
            && Arc::ptr_eq(held, source)
        {
            return Arc::clone(shown);
        }
        let output = source.output();
        let shown = match masker.mask(&output.content) {
            Some(masked) => Arc::new(FullText::new(ToolOutput {
                content: masked.text,
                ..output.clone()
            })),
            None => Arc::clone(source),
        };
        self.outputs
            .insert(tool.to_owned(), (Arc::clone(source), Arc::clone(&shown)));
        shown
    }

    /// Forgets every output: another session, or masking switched.
    pub fn clear(&mut self) {
        self.outputs.clear();
    }
}

//! Secrets in the session feed: masked before they are drawn or copied,
//! shown only on request and only in this window.
//!
//! Text the agent wrote and everything a tool call carries (its arguments,
//! its output) passes through `navak-redact` before it reaches the screen;
//! a secret becomes a label such as `‹секрет: github-token›`. The owner's
//! own messages are not masked: he wrote them.
//!
//! - [`Masker`] finds and masks; off, it changes nothing.
//! - [`Known`] finds the values the engine knows to be secret (MCP secrets,
//!   provider keys, values its gateway read) by the keyed fingerprints the
//!   engine sends (`secrets.fingerprints`); the window never receives the
//!   values. A find is masked like a rule's, with the label `known-secret`,
//!   and shown on request the same way. With `[redact] feed_rules = false`
//!   in the engine's settings only these are masked, not the rules' finds.
//! - [`cache::MaskCache`] keeps the masked form of each feed row by its
//!   revision, so drawing a row again (scrolling a long feed) masks nothing.
//! - [`reveal::Reveals`] holds which secrets the owner asked to see, and
//!   hides them after [`reveal::SHOW_FOR`], on leaving the window or on
//!   request.
//!
//! A growing answer is masked whole once per frame, not per piece, and only
//! up to [`live_cut`]: the unfinished last word (a token still being
//! written, too short for any rule yet) and an unfinished private key block
//! wait until the stream goes past them. Measured on the built-in rules,
//! masking costs about 3 µs per KiB, so even a 100 KiB answer stays well
//! inside a frame.
//!
//! Nothing here draws; the feed view does.

pub mod cache;
pub mod reveal;
pub mod strings;

#[cfg(test)]
mod tests;

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use gpui_kit::Global;
use navak_core::event::ToolInput;
use navak_redact::{Fingerprints, KNOWN_SECRET, KnownSecrets, Lang, Redactor, Rules};
use serde_json::{Map, Value};

/// Whether the window masks secrets, and what it knows to find the
/// engine's known values. Masking is on unless switched off from the
/// palette for this run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redaction {
    /// Secrets are masked.
    pub on: bool,
    /// The engine's newest fingerprints; `None` until they come (or from
    /// an engine older than protocol 1.36).
    pub known: Option<Arc<Known>>,
}

impl Default for Redaction {
    fn default() -> Self {
        Self {
            on: true,
            known: None,
        }
    }
}

impl Global for Redaction {}

impl Redaction {
    /// Whether the window masks secrets now: on unless switched off.
    pub fn is_on(cx: &gpui_kit::App) -> bool {
        cx.try_global::<Self>().is_none_or(|setting| setting.on)
    }

    /// The engine's newest fingerprints, if any came.
    pub fn known(cx: &gpui_kit::App) -> Option<Arc<Known>> {
        cx.try_global::<Self>()
            .and_then(|setting| setting.known.clone())
    }

    /// Installed components follow outbound masking even while the owner reveals local text.
    pub(crate) fn installed_masker(cx: &gpui_kit::App, lang: Lang) -> Masker {
        Masker::from_setting(true, lang).with_known(Self::known(cx))
    }

    /// The masker the window's setting asks for, labels in `lang`: the rules
    /// and the known values. For request cards and anything else outside the
    /// feed: `feed_rules` does not reach them.
    pub fn masker(cx: &gpui_kit::App, lang: Lang) -> Masker {
        Masker::from_setting(Self::is_on(cx), lang).with_known(Self::known(cx))
    }

    /// [`Self::masker`] for the feed and the lines taken from it (the
    /// sidebar's preview): the rules only while the engine's `[redact]
    /// feed_rules` is on.
    pub fn feed_masker(cx: &gpui_kit::App, lang: Lang) -> Masker {
        Self::masker(cx, lang).for_feed()
    }

    /// Takes the fingerprints of a `secrets.fingerprints` event, keeping
    /// whether masking is on. Everything that observes the setting masks
    /// again.
    pub fn take_known(event: &navak_ipc::KnownFingerprints, cx: &mut gpui_kit::App) {
        let Some(known) = Known::from_event(event) else {
            return;
        };
        let on = Self::is_on(cx);
        cx.set_global(Self {
            on,
            known: Some(Arc::new(known)),
        });
    }
}

/// The fingerprints of the values the engine knows to be secret, and
/// whether the feed is masked by the rules too (`[redact] feed_rules`).
pub struct Known {
    prints: Fingerprints,
    feed_rules: bool,
    /// Unique in the process: tells two sets apart without comparing them.
    generation: u64,
}

impl Known {
    /// The set an engine sent; `None` (with a warning) when its
    /// fingerprints do not read.
    pub fn from_event(event: &navak_ipc::KnownFingerprints) -> Option<Self> {
        match serde_json::from_value::<Fingerprints>(event.fingerprints.0.clone()) {
            Ok(prints) => Some(Self::new(prints, event.feed_rules)),
            Err(error) => {
                // The error names a field, never a value: the event holds none.
                tracing::warn!(%error, "the engine's fingerprints did not read; known values are not masked");
                None
            }
        }
    }

    /// A set of `prints`, masking the rules' finds too when `feed_rules`.
    pub fn new(prints: Fingerprints, feed_rules: bool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            prints,
            feed_rules,
            generation: NEXT.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Local identity of this fingerprint update, including identical sets received after reconnect.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the rules' finds are masked too.
    pub fn feed_rules(&self) -> bool {
        self.feed_rules
    }

    /// Byte ranges of the known values in `text`.
    pub fn find(&self, text: &str) -> Vec<Range<usize>> {
        self.prints.find_ranges(text)
    }

    /// Use the engine's label on editable outbox DTOs so a hidden argument round-trips.
    pub(crate) fn mask_outbox(&self, text: &str) -> Option<String> {
        let ranges = self.find(text);
        if ranges.is_empty() {
            return None;
        }
        let label = Lang::En.label(KNOWN_SECRET);
        let mut masked = text.to_owned();
        for range in ranges.into_iter().rev() {
            masked.replace_range(range, &label);
        }
        Some(masked)
    }
}

impl std::fmt::Debug for Known {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Known")
            .field("prints", &self.prints)
            .field("feed_rules", &self.feed_rules)
            .field("generation", &self.generation)
            .finish()
    }
}

impl PartialEq for Known {
    fn eq(&self, other: &Self) -> bool {
        self.generation == other.generation
    }
}

impl Eq for Known {}

/// One masked secret of a text.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret {
    /// The label put in its place.
    pub label: String,
    /// The value, for showing on request and the explicit copy.
    pub value: String,
}

impl std::fmt::Debug for Secret {
    // A secret never reaches a log by way of `{:?}`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secret")
            .field("label", &self.label)
            .field("value", &"‹hidden›")
            .finish()
    }
}

/// A text with its secrets replaced by labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Masked {
    /// The text as shown.
    pub text: String,
    /// The secrets, in the order of the text.
    pub secrets: Vec<Secret>,
}

/// What of a text is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    /// All of it, as it is.
    Same,
    /// Only its first bytes: the rest is still being written.
    Prefix(usize),
    /// A masked copy.
    Masked(Masked),
}

/// Finds and masks secrets in text, or does nothing when off. Cheap to
/// clone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Masker {
    lang: Option<Lang>,
    known: Option<Arc<Known>>,
    /// Follows the engine's `feed_rules`; otherwise the rules always mask.
    feed: bool,
}

impl Masker {
    /// A masker that changes nothing.
    pub fn off() -> Self {
        Self {
            lang: None,
            known: None,
            feed: false,
        }
    }

    /// A masker with labels in `lang`, by the rules alone. The rules are
    /// built on first use (see [`warm`]).
    pub fn on(lang: Lang) -> Self {
        Self {
            lang: Some(lang),
            known: None,
            feed: false,
        }
    }

    /// The masker the window's setting asks for.
    pub fn from_setting(on: bool, lang: Lang) -> Self {
        if on { Self::on(lang) } else { Self::off() }
    }

    /// This masker also finding the known values of `known`. Off, it stays
    /// off. The rules keep masking whatever `feed_rules` says; see
    /// [`Self::for_feed`].
    #[must_use]
    pub fn with_known(mut self, known: Option<Arc<Known>>) -> Self {
        if self.lang.is_some() {
            self.known = known;
        }
        self
    }

    /// This masker for the feed: the rules' finds are masked only while the
    /// engine's `[redact] feed_rules` is on. Known values are masked either way.
    #[must_use]
    pub fn for_feed(mut self) -> Self {
        self.feed = true;
        self
    }

    /// Whether it masks.
    pub fn is_on(&self) -> bool {
        self.lang.is_some()
    }

    /// The set of known values it finds, as a number that changes with it;
    /// `0` for none.
    pub fn known_generation(&self) -> u64 {
        self.known.as_ref().map_or(0, |known| known.generation)
    }

    /// Byte ranges of the secrets in `text`, sorted and apart, with the rule
    /// that found each: the rules' finds (unless this masker is for the feed
    /// and the engine's settings turn them off there) and the known values.
    fn find(&self, lang: Lang, text: &str) -> Vec<(Range<usize>, Arc<str>)> {
        let rules = !self.feed || self.known.as_ref().is_none_or(|known| known.feed_rules);
        let mut finds: Vec<(Range<usize>, Arc<str>)> = Vec::new();
        if rules && let Some(redactor) = shared(lang) {
            finds.extend(
                redactor
                    .find(text)
                    .into_iter()
                    .map(|span| (span.range, span.rule)),
            );
        }
        if let Some(known) = &self.known {
            let ranges = known.find(text);
            if !ranges.is_empty() {
                let rule: Arc<str> = Arc::from(KNOWN_SECRET);
                finds.extend(ranges.into_iter().map(|range| (range, Arc::clone(&rule))));
            }
        }
        merge_finds(finds)
    }

    /// `text` masked; `None` when it holds no secret or the masker is off.
    pub fn mask(&self, text: &str) -> Option<Masked> {
        let lang = self.lang?;
        let spans = self.find(lang, text);
        if spans.is_empty() {
            return None;
        }
        let mut out = String::with_capacity(text.len());
        let mut secrets = Vec::with_capacity(spans.len());
        let mut at = 0;
        for (range, rule) in spans {
            let (Some(before), Some(value)) = (text.get(at..range.start), text.get(range.clone()))
            else {
                continue;
            };
            let label = lang.label(&rule);
            out.push_str(before);
            out.push_str(&label);
            secrets.push(Secret {
                label,
                value: value.to_owned(),
            });
            at = range.end;
        }
        out.push_str(text.get(at..).unwrap_or_default());
        Some(Masked { text: out, secrets })
    }

    /// `text` as it goes on the clipboard: masked when on.
    pub fn mask_owned(&self, text: String) -> String {
        match self.mask(&text) {
            Some(masked) => masked.text,
            None => text,
        }
    }

    /// What of `text` to show: while it streams only up to [`live_cut`],
    /// masked. Off, all of it.
    pub fn shown(&self, text: &str, streaming: bool) -> Shown {
        if !self.is_on() {
            return Shown::Same;
        }
        let cut = if streaming {
            live_cut(text)
        } else {
            text.len()
        };
        let part = text.get(..cut).unwrap_or_default();
        match self.mask(part) {
            Some(masked) => Shown::Masked(masked),
            None if cut < text.len() => Shown::Prefix(cut),
            None => Shown::Same,
        }
    }

    /// Every string in `value` masked, the secrets added to `found`;
    /// `None` when nothing changed.
    pub fn mask_value(&self, value: &Value, found: &mut Vec<Secret>) -> Option<Value> {
        match value {
            Value::String(text) => self.mask(text).map(|masked| {
                found.extend(masked.secrets);
                Value::String(masked.text)
            }),
            Value::Array(items) => {
                let mut changed = false;
                let out: Vec<Value> = items
                    .iter()
                    .map(|item| match self.mask_value(item, found) {
                        Some(new) => {
                            changed = true;
                            new
                        }
                        None => item.clone(),
                    })
                    .collect();
                changed.then_some(Value::Array(out))
            }
            Value::Object(fields) => {
                let mut changed = false;
                let out: Map<String, Value> = fields
                    .iter()
                    .map(|(key, item)| {
                        let item = match self.mask_value(item, found) {
                            Some(new) => {
                                changed = true;
                                new
                            }
                            None => item.clone(),
                        };
                        (key.clone(), item)
                    })
                    .collect();
                changed.then_some(Value::Object(out))
            }
            _ => None,
        }
    }

    /// The shown arguments of a call masked, the secrets added to `found`;
    /// `None` when nothing changed.
    pub fn mask_tool_input(&self, input: &ToolInput, found: &mut Vec<Secret>) -> Option<ToolInput> {
        let mut out = input.clone();
        let mut changed = false;
        for field in [
            &mut out.command,
            &mut out.file_path,
            &mut out.pattern,
            &mut out.url,
            &mut out.query,
            &mut out.server,
            &mut out.tool,
        ] {
            if let Some(text) = field.as_mut()
                && let Some(masked) = self.mask(text)
            {
                *text = masked.text;
                found.extend(masked.secrets);
                changed = true;
            }
        }
        changed.then_some(out)
    }
}

/// `finds` sorted by start, overlapping ones joined under the label of the
/// first: a rule's find and a known value over the same bytes mask once.
fn merge_finds(mut finds: Vec<(Range<usize>, Arc<str>)>) -> Vec<(Range<usize>, Arc<str>)> {
    finds.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    let mut merged: Vec<(Range<usize>, Arc<str>)> = Vec::with_capacity(finds.len());
    for (range, rule) in finds {
        match merged.last_mut() {
            Some((last, _)) if range.start < last.end => last.end = last.end.max(range.end),
            _ => merged.push((range, rule)),
        }
    }
    merged
}

/// How much of a growing text can be shown without showing part of a
/// secret: up to the last whitespace (a word still being written waits),
/// and never into a private key block whose end has not come.
pub fn live_cut(text: &str) -> usize {
    let mut cut = match text.chars().next_back() {
        None => 0,
        Some(last) if last.is_whitespace() => text.len(),
        Some(_) => text.rfind(char::is_whitespace).map_or(0, |at| {
            at + text[at..].chars().next().map_or(1, char::len_utf8)
        }),
    };
    if let Some(begin) = text.rfind("-----BEGIN")
        && !text[begin..].contains("-----END")
    {
        cut = cut.min(begin);
    }
    cut
}

static RU: OnceLock<Option<Redactor>> = OnceLock::new();
static EN: OnceLock<Option<Redactor>> = OnceLock::new();

/// The process's redactor for labels in `lang`, built once.
fn shared(lang: Lang) -> Option<&'static Redactor> {
    let cell = match lang {
        Lang::Ru => &RU,
        Lang::En => &EN,
    };
    cell.get_or_init(|| match Rules::builtin() {
        Ok(rules) => Some(Redactor::new(rules, KnownSecrets::new(), lang)),
        Err(error) => {
            // The built-in set is tested in its crate; should it ever fail,
            // the window still runs, masking nothing.
            tracing::error!(%error, "the built-in secret rules did not load");
            None
        }
    })
    .as_ref()
}

/// Builds the redactor for `lang` off the interface thread (about 13 ms of
/// compiling expressions), so the first row with text does not wait for it.
pub fn warm(lang: Lang) {
    let spawned = std::thread::Builder::new()
        .name("navak-redact-warm".to_owned())
        .spawn(move || {
            let _ = shared(lang);
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "secret rules will be built on first use");
    }
}

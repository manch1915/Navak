//! The engine's one set of known secret values and the masking built on it.
//!
//! Values Navak itself knows to be secret, whatever they look like: MCP secrets and
//! provider keys read from the Windows credential store when the engine starts, a secret
//! or key the owner saves while it runs, and every value the MCP gateway reads for a
//! server. All of them go into one [`SharedKnown`]. The engine masks them, with its newest
//! state, in: what the outbox shows and publishes, the output the sender keeps, the search
//! index and its excerpts, quick notes, the gateway's call log, and events over the frame
//! limit. Session feed events under the limit go to the window as they are: the window
//! masks them by the rules and finds the known values by the keyed fingerprints
//! [`FingerprintFeed`] sends it, never receiving the values.
//! Values are never taken out while the engine runs: text printed before a key was
//! replaced may still hold the old one.
//!
//! The values themselves are never logged, returned or put in an error; only their count.

use std::sync::Arc;

use navak_ipc::TextCutter;
use navak_redact::{Fingerprints, Lang, LiveRedactor, Redactor, Rules, SharedKnown};

/// The engine's masking: the shared set of known values and a redactor with the built-in
/// rules that follows it. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Masking {
    known: SharedKnown,
    pick_epoch: uuid::Uuid,
    /// `None` when the built-in rules did not load.
    live: Option<Arc<LiveRedactor>>,
}

impl std::fmt::Debug for Masking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Masking")
            .field("known", &self.known)
            .field("rules", &self.live.is_some())
            .finish()
    }
}

impl Masking {
    /// Masking with the built-in rules and the values of `known`.
    pub(crate) fn new(known: SharedKnown) -> Self {
        let live = match Rules::builtin() {
            Ok(rules) => Some(Arc::new(LiveRedactor::new(rules, known.clone(), Lang::En))),
            Err(err) => {
                tracing::error!(error = %err, "the secret rules did not load; text that needs them is refused or not kept");
                None
            }
        };
        Self {
            known,
            live,
            pick_epoch: uuid::Uuid::new_v4(),
        }
    }

    /// Masking with a set of its own, which nothing else fills: for parts made outside an
    /// engine (tests).
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        Self::new(SharedKnown::new())
    }

    #[cfg(test)]
    pub(crate) fn without_rules() -> Self {
        Self {
            known: SharedKnown::new(),
            live: None,
            pick_epoch: uuid::Uuid::new_v4(),
        }
    }

    /// Persisted selector permissions cannot survive a restart or a temporary mask's retirement.
    pub(crate) fn pick_revision(&self, generation: u64) -> String {
        format!("{}:{generation}", self.pick_epoch)
    }

    /// The shared set of known values.
    pub(crate) fn known(&self) -> &SharedKnown {
        &self.known
    }

    /// A redactor (rules and the known values as they are now), or `None` when the rules
    /// did not load. Take one per job; a value added later is in the next one.
    pub(crate) fn redactor(&self) -> Option<Arc<Redactor>> {
        self.live.as_ref().map(|live| live.get())
    }

    /// The same live rules used by the engine, including values learned after startup.
    pub(crate) fn live(&self) -> Option<Arc<LiveRedactor>> {
        self.live.clone()
    }

    /// A redactor following the same set with labels in `lang`. Compiles the rules again.
    pub(crate) fn live_in(&self, lang: Lang) -> Option<Arc<LiveRedactor>> {
        match Rules::builtin() {
            Ok(rules) => Some(Arc::new(LiveRedactor::new(rules, self.known.clone(), lang))),
            Err(_) => None,
        }
    }

    /// `text` with its secrets masked: by the rules and the known values, or by the known
    /// values alone when the rules did not load. For text that leaves the engine without
    /// the window masking it (titles, notifications).
    pub(crate) fn mask(&self, text: &str) -> String {
        match self.redactor() {
            Some(redactor) => redactor.redact(text).text,
            None => self.known.current().redact(text, Lang::En).text,
        }
    }

    /// Masks outbound text with the current rules, known values and legacy heuristics.
    /// Overlapping matches count once and use the same marker as historical estimates.
    pub(crate) fn outbound(&self, text: &str) -> (String, u32) {
        let ranges = match self.redactor() {
            Some(redactor) => redactor
                .find(text)
                .into_iter()
                .map(|span| (span.range.start, span.range.end))
                .collect(),
            None => self
                .known
                .current()
                .find_ranges(text)
                .into_iter()
                .map(|r| (r.start, r.end))
                .collect(),
        };
        crate::redact::with_ranges(text, ranges)
    }

    /// Masks `value` from now on (a secret or key the owner just saved).
    pub(crate) fn learn(&self, value: &str) {
        self.known.add([value]);
    }
}

/// Reads the complete initial mask set. A failed read must never publish a partial set.
pub(crate) fn read_store(
    mcp: &navak_mcp::CredentialSecrets,
    providers: &navak_providers::ProviderKeys,
) -> Result<Vec<navak_win::credential::Secret>, crate::startup::Vault> {
    use crate::startup::Vault;
    use navak_mcp::SecretSource as _;

    let mut found = Vec::new();
    let names = mcp.list_names(None).map_err(|_| Vault::Mcp)?;
    // MCP names cannot contain a slash. Other product credentials may share the test prefix.
    for (server, name) in names.iter().filter(|(_, name)| !name.contains('/')) {
        let value = mcp
            .get(server, name)
            .map_err(|_| Vault::Mcp)?
            .ok_or(Vault::Mcp)?;
        if value.expose_str().is_none() {
            return Err(Vault::Mcp);
        }
        found.push(value);
    }
    found.extend(providers.stored_keys().map_err(|_| Vault::Provider)?);
    Ok(found)
}

/// Registers a batch once, before its values can reach a sink.
pub(crate) fn add_all<'a>(
    known: &SharedKnown,
    secrets: impl IntoIterator<Item = &'a navak_win::credential::Secret>,
) -> usize {
    let text: Vec<_> = secrets
        .into_iter()
        .filter_map(|secret| secret.expose_str())
        .collect();
    let count = text.len();
    if count != 0 {
        known.add(text);
    }
    count
}

/// Sends the window what it needs to mask the known values without them: keyed
/// fingerprints of every form of every value, with a salt made for this run, and the
/// `[redact] feed_rules` setting (event `secrets.fingerprints`, protocol 1.36).
///
/// The bus keeps the newest event and gives it to each owner connection as it subscribes
/// with `engine.subscribe`; an agent's connection never gets it. Whenever the set grows
/// (a secret saved, a value the gateway read) the event is built again and published.
pub(crate) struct FingerprintFeed {
    known: SharedKnown,
    bus: navak_ipc::EventBus,
    salt: [u8; 32],
    feed_rules: bool,
    changed: Arc<tokio::sync::Notify>,
}

impl std::fmt::Debug for FingerprintFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FingerprintFeed")
            .field("known", &self.known)
            .field("feed_rules", &self.feed_rules)
            .finish_non_exhaustive()
    }
}

impl FingerprintFeed {
    /// Publishes the fingerprints of `known` as it is now, and watches it for growth.
    pub(crate) fn start(known: SharedKnown, bus: navak_ipc::EventBus, feed_rules: bool) -> Self {
        let changed = Arc::new(tokio::sync::Notify::new());
        let wake = Arc::clone(&changed);
        // `notify_one` keeps one wake-up when the task is busy: a burst of additions
        // becomes one or two rebuilds, never a queue of them.
        known.on_change(move || wake.notify_one());
        let feed = Self {
            known,
            bus,
            salt: new_salt(),
            feed_rules,
            changed,
        };
        feed.publish();
        feed
    }

    /// Publishes the fingerprints again after each growth of the set, until aborted.
    pub(crate) async fn run(self) {
        loop {
            self.changed.notified().await;
            self.publish();
        }
    }

    /// The event for the set as it is now.
    pub(crate) fn event(&self) -> Option<navak_ipc::Event> {
        let known = self.known.current();
        let prints = Fingerprints::build(&known, self.salt);
        drop(known);
        match serde_json::to_value(&prints) {
            Ok(value) => Some(navak_ipc::Event::SecretsFingerprints(Box::new(
                navak_ipc::KnownFingerprints {
                    feed_rules: self.feed_rules,
                    fingerprints: navak_ipc::FingerprintData(value),
                },
            ))),
            Err(err) => {
                tracing::error!(error = %err, "masking: the fingerprints could not be written");
                None
            }
        }
    }

    fn publish(&self) {
        if let Some(event) = self.event() {
            let sent = self.bus.publish(&event);
            tracing::debug!(
                values = self.known.len(),
                windows = sent,
                "masking: fingerprints sent"
            );
        }
    }
}

/// Installs the process-wide hooks of `navak-core` the agent parsers and the session
/// titles use, both following `masking`'s newest set:
///
/// - the cut guard: every cut (`shorten`, `preview`, `clip`, a title) keeps each known
///   value whole or leaves it out whole. A value cut in two would leave a piece that
///   neither the engine nor the window can find any more;
/// - the text mask: a session's title and its preview line are stored with labels in
///   place of secrets (the rules and the known values), so no place that shows a title
///   needs to mask it.
pub(crate) fn install_hooks(masking: &Masking) {
    navak_core::event::set_cut_guard(cut_guard(masking.known()));
    navak_core::event::set_text_mask(text_mask(masking));
}

/// The ranges of the known values of `known` (as they are when it runs) in a text.
pub(crate) fn cut_guard(known: &SharedKnown) -> Arc<navak_core::event::CutGuard> {
    let known = known.clone();
    Arc::new(move |text: &str| known.current().find_ranges(text))
}

/// A text with its secrets masked: by the rules and the known values, or by the known
/// values alone when the rules did not load.
pub(crate) fn text_mask(masking: &Masking) -> Arc<navak_core::event::TextMask> {
    let masking = masking.clone();
    Arc::new(move |text: &str| masking.mask(text))
}

/// 32 bytes for the fingerprints' keys, new for each run: two v4 UUIDs, which `uuid`
/// draws from the operating system's generator (244 random bits; the 12 fixed ones are
/// version and variant). Never logged or stored.
fn new_salt() -> [u8; 32] {
    let mut salt = [0u8; 32];
    salt[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    salt[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    salt
}

/// Masks every string of an event over the frame limit, then cuts the long ones: known
/// values always, the rules too when `[redact] feed_rules` is on. Masking runs on each whole
/// string before any cut, so a cut never leaves a piece of a secret that no longer matches,
/// and a cut never falls inside a label.
///
/// Events under the limit do not pass through here: the engine does not mask the feed
/// itself (the window masks it by the rules).
pub(crate) struct FrameCutter {
    masking: Masking,
    rules: bool,
}

impl FrameCutter {
    pub(crate) fn new(masking: Masking, rules: bool) -> Self {
        Self { masking, rules }
    }
}

impl TextCutter for FrameCutter {
    fn mask(&self, text: &str) -> Option<String> {
        let redactor = if self.rules {
            self.masking.redactor()
        } else {
            None
        };
        let masked = match redactor {
            Some(redactor) => redactor.redact(text),
            // Rules off, or they did not load: the known values are masked all the same.
            None => self.masking.known().current().redact(text, Lang::En),
        };
        (!masked.is_clean()).then_some(masked.text)
    }

    fn cut(&self, text: &str, max_bytes: usize) -> String {
        let mut end = navak_ipc::floor_char_boundary(text, max_bytes);
        // A label (`‹secret: …›`) the cut would split is left out whole.
        if let Some(open) = text[..end].rfind('\u{2039}')
            && !text[open..end].contains('\u{203A}')
        {
            end = open;
        }
        text[..end].to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fake and plain: no rule takes it for a key.
    const VALUE: &str = "plain-owner-value-for-tests";
    /// A key shape the built-in rules know, made up and put together at run time so that
    /// no literal in the source looks like a real token.
    fn rule_key() -> String {
        ["gh", "p_", &"Zq8wXv3Lm9".repeat(3), "TrKp2Y"].concat()
    }

    fn frame_text(cutter: &FrameCutter, text: String, limit: usize) -> String {
        let message = serde_json::json!({ "text": text });
        let line = navak_ipc::encode_frame_fitting_with(&message, limit, cutter).unwrap();
        let back: serde_json::Value = serde_json::from_slice(&line).unwrap();
        back["text"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_cut_frame_should_mask_a_known_value_plain_and_encoded_even_across_the_cut() {
        let masking = Masking::detached();
        masking.learn(VALUE);
        let cutter = FrameCutter::new(masking, true);
        // base64 of the value, as in an `Authorization: Basic` header.
        let encoded = "cGxhaW4tb3duZXItdmFsdWUtZm9yLXRlc3Rz";
        let limit = 4_000;
        // The value straddles the point the bound cuts at: a cut by bytes alone would
        // leave its first half, which matches nothing any more.
        let filler = "é".repeat(limit / 4 - 4);
        let text = format!("{filler}{VALUE} {encoded} {}", "x".repeat(limit));

        let kept = frame_text(&cutter, text, limit);

        assert!(kept.ends_with("bytes cut]"), "{kept}");
        assert!(!kept.contains("plain-own"), "{kept}");
        assert!(!kept.contains("cGxhaW4t"), "{kept}");
        assert!(!kept.contains("\u{FFFD}"), "{kept}");
    }

    #[test]
    fn feed_rules_off_should_leave_rule_finds_but_still_mask_known_values() {
        for rules in [true, false] {
            let masking = Masking::detached();
            masking.learn(VALUE);
            let cutter = FrameCutter::new(masking, rules);
            let key = rule_key();
            let text = format!("{VALUE} {key} {}", "y".repeat(5_000));

            let kept = frame_text(&cutter, text, 1_000);

            assert!(!kept.contains(VALUE), "{kept}");
            assert!(kept.contains("known-secret"), "{kept}");
            assert_eq!(kept.contains(&key), !rules, "rules {rules}: {kept}");
        }
    }

    #[test]
    fn ordinary_code_should_pass_the_cutter_unchanged_apart_from_the_cut() {
        let masking = Masking::detached();
        masking.learn(VALUE);
        let cutter = FrameCutter::new(masking, true);
        let code = "fn main() {\n    let total = items.iter().map(|item| item.price).sum::<u64>();\n    println!(\"{total}\");\n}\n";
        let text = code.repeat(40);

        let kept = frame_text(&cutter, text.clone(), 1_000);

        let body = kept.split("\u{2026}[").next().unwrap_or_default();
        assert!(text.starts_with(body), "{kept}");
        assert!(body.len() > 400, "{}", body.len());
        assert!(!kept.contains("secret"), "{kept}");
    }

    #[test]
    fn a_short_string_beside_a_huge_one_should_be_masked_too() {
        let masking = Masking::detached();
        masking.learn(VALUE);
        let cutter = FrameCutter::new(masking, true);
        let message = serde_json::json!({
            "a": VALUE,
            (format!("key {VALUE}")): 1,
            "b": "z".repeat(9 * 1024 * 1024),
        });

        let line = navak_ipc::encode_frame_fitting_with(
            &message,
            navak_ipc::DEFAULT_MAX_FRAME_BYTES,
            &cutter,
        )
        .unwrap();
        let back: serde_json::Value = serde_json::from_slice(&line).unwrap();

        assert_eq!(back["a"], "\u{2039}secret: known-secret\u{203A}");
        assert!(back["b"].as_str().unwrap().ends_with("bytes cut]"));
        assert_eq!(back["key \u{2039}secret: known-secret\u{203A}"], 1);
        assert!(!String::from_utf8_lossy(&line).contains(VALUE));
    }

    #[test]
    fn a_preview_cut_should_never_leave_a_piece_of_a_known_value() {
        // 40 characters, none of them `a` or `b`; made up and put together here.
        let value = ["Q7xZ-known", "-preview-", "VALUE", "-mn9P", "-crossing-c"].concat();
        assert_eq!(value.len(), 40);
        let masking = Masking::detached();
        masking.learn(&value);
        let guard = cut_guard(masking.known());
        let head = navak_core::event::PREVIEW_HEAD_BYTES;
        let tail = navak_core::event::PREVIEW_TAIL_BYTES;

        // Across the end of the head: 12 278 bytes, then the value, then more than 4 KiB.
        let across_head = format!("{}{value}{}", "a".repeat(12_278), "b".repeat(6_000));
        // Across the start of the tail.
        let tail_start = 20_000 - tail;
        let across_tail = format!(
            "{}{value}{}",
            "a".repeat(tail_start - 10),
            "b".repeat(20_000 - tail_start - 30)
        );

        for text in [across_head, across_tail] {
            assert!(text.len() > head + tail);
            let (kept, cut) = navak_core::event::preview_with(text, Some(guard.as_ref()));
            assert!(cut.is_some());
            assert!(
                kept.chars().all(|c| c == 'a' || c == 'b') || kept.contains(&value),
                "a piece of the value is left in the preview"
            );
            assert!(kept.len() <= head + tail);
        }
    }

    #[test]
    fn a_cut_should_not_split_a_label() {
        let cutter = FrameCutter::new(Masking::detached(), true);
        let text = format!(
            "{}\u{2039}secret: known-secret\u{203A} tail",
            "a".repeat(10)
        );
        assert_eq!(cutter.cut(&text, 15), "a".repeat(10));
        assert_eq!(cutter.cut(&text, 200), text);
    }

    /// A throwaway namespace in the real credential store, emptied on drop.
    struct Scratch(String);

    impl Drop for Scratch {
        fn drop(&mut self) {
            if let Ok(left) = navak_win::credential::list(&self.0) {
                for target in left {
                    let _ = navak_win::credential::delete(&target);
                }
            }
        }
    }

    #[test]
    fn the_store_should_yield_mcp_secrets_and_provider_keys_and_nothing_else() {
        use std::hash::{BuildHasher, RandomState};

        let a = RandomState::new().hash_one(std::process::id());
        let scratch = Scratch(format!("NavakTest/{a:016x}/masking/"));
        let mcp = navak_mcp::CredentialSecrets::with_prefix(scratch.0.clone());
        // The engine's layout: provider keys under `<prefix>provider/`, inside the MCP one.
        let keys = navak_providers::ProviderKeys::with_prefix(format!("{}provider/", scratch.0));
        let server = navak_core::mcp::ServerName::new("fs").unwrap();
        mcp.set(
            &server,
            "DB_PASS",
            &navak_win::credential::Secret::from("fake-mcp-value-0001".to_owned()),
        )
        .unwrap();
        navak_win::credential::write(
            &keys.target("p-one").unwrap(),
            &navak_win::credential::Secret::from(
                r#"{"v":1,"origin":"https://api.example.com:443","key":"fake-provider-key-0001"}"#
                    .to_owned(),
            ),
        )
        .unwrap();

        let found = read_store(&mcp, &keys).unwrap();
        let mut values: Vec<&str> = found.iter().filter_map(|s| s.expose_str()).collect();
        values.sort_unstable();

        assert_eq!(values, ["fake-mcp-value-0001", "fake-provider-key-0001"]);
        let known = SharedKnown::new();
        assert_eq!(add_all(&known, &found), 2);
        assert_eq!(known.len(), 2);
    }

    #[test]
    fn outbound_should_merge_overlaps_and_use_fresh_known_values() {
        let masking = Masking::detached();
        let key = "ghp_TestOnly1TestOnly1TestOnly1TestOnly1";
        let value = format!("prefix:{key}");
        masking.learn(&value);
        masking.learn("winter-chalk");
        assert_eq!(
            masking.outbound(&format!("π {value} / winter-chalk.")),
            ("π [redacted] / [redacted].".to_owned(), 2)
        );
    }

    #[test]
    fn debug_should_name_the_count_and_never_a_value() {
        let masking = Masking::detached();
        masking.learn(VALUE);
        let debug = format!("{masking:?}");
        assert!(!debug.contains(VALUE), "{debug}");
        assert!(debug.contains("count: 1"), "{debug}");
    }
}

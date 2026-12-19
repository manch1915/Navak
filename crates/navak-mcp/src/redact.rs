//! Masking secrets in the text the gateway keeps about calls and servers.
//!
//! The call log, the server status shown in the panel and the gateway's own `tracing` lines
//! pass every free text through [`LogRedactor`] before it is kept. The proxied traffic, what
//! goes to a server and what comes back to the agent, is outside this logger. The OAuth
//! transport withholds a message if a connector echoes its own authorization credential.
//!
//! Values the gateway itself reads from the credential store for a server's environment or
//! headers are learned through [`LearningSecrets`] and masked as known values wherever they
//! occur, even when they look nothing like a key.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use navak_core::mcp::ServerName;
use navak_redact::{Lang, LiveRedactor, Rules, SharedKnown};

use crate::secret::{Secret, SecretError, SecretSource};

/// Longest text kept. Masking looks past it (see [`LogRedactor::redact`]), so a secret the
/// cut falls inside is masked whole before the cut.
pub(crate) const MAX_REDACT_BYTES: usize = 16 * 1024;

/// Masks secrets in text that the gateway logs or shows. Cheap to share: one per gateway.
///
/// The rules are compiled once, when the gateway starts. Its `Debug` output shows how many
/// values are known, never the values.
pub(crate) struct LogRedactor {
    inner: RwLock<Inner>,
}

struct Inner {
    /// Masks with the newest known values; `None` only if no rule set could be built,
    /// and then no text is kept at all.
    redactor: Option<LiveRedactor>,
    /// The shared set learned values go to.
    known: SharedKnown,
    /// The learned values by server and secret name, so a value read again is not added
    /// again. A replaced value stays in the shared set: text written before the change
    /// may still hold it.
    values: HashMap<(ServerName, String), Secret>,
}

impl LogRedactor {
    /// A redactor masking the values of `known`, now and as they are added, and adding
    /// to it every value the gateway learns.
    pub(crate) fn new(known: SharedKnown) -> Self {
        Self::with_rules(Rules::builtin(), known)
    }

    fn with_rules(rules: Result<Rules, navak_redact::RulesError>, known: SharedKnown) -> Self {
        let redactor = match rules {
            Ok(rules) => Some(LiveRedactor::new(rules, known.clone(), Lang::En)),
            Err(err) => {
                // Only a broken built-in file can get here. A text the rules cannot check
                // is not kept, as in the engine.
                tracing::error!("secret rules did not load, no text of calls is kept: {err}");
                None
            }
        };
        Self {
            inner: RwLock::new(Inner {
                redactor,
                known,
                values: HashMap::new(),
            }),
        }
    }

    /// `text` with its secrets replaced by labels, at most [`MAX_REDACT_BYTES`] long. The
    /// text is masked before it is cut, looking past the cut by as much as a stream holds
    /// back, so a secret the cut falls inside is masked whole; the cut never splits a label.
    pub(crate) fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let Some(redactor) = self.current() else {
            return Cow::Borrowed(UNCHECKED);
        };
        if text.len() <= MAX_REDACT_BYTES {
            let masked = redactor.redact(text);
            return if masked.is_clean() {
                Cow::Borrowed(text)
            } else {
                Cow::Owned(masked.text)
            };
        }
        // Correct by construction: only the first `MAX_REDACT_BYTES` of the original text are
        // kept, and they are masked in a window reaching `margin` past them, so every secret
        // that starts in the kept part ends inside the window and is found whole. A secret
        // starting at the end of the window is never kept, however much the labels before
        // it shrank the text.
        let margin = navak_redact::MAX_HOLD + redactor.known().hold();
        let window = cut(text, MAX_REDACT_BYTES.saturating_add(margin));
        let keep = cut(text, MAX_REDACT_BYTES).len();
        let masked = redactor.redact(window);
        let lang = redactor.lang();
        let mut out = String::with_capacity(keep);
        let mut at = 0;
        for span in masked.spans.iter().filter(|span| span.range.start < keep) {
            out.push_str(text.get(at..span.range.start).unwrap_or_default());
            let label = lang.label(&span.rule);
            if out.len() + label.len() > MAX_REDACT_BYTES {
                // The label does not fit: stop before it, never inside it.
                return Cow::Owned(out);
            }
            out.push_str(&label);
            at = span.range.end;
        }
        if at < keep {
            let rest = text.get(at..keep).unwrap_or_default();
            out.push_str(cut(rest, MAX_REDACT_BYTES.saturating_sub(out.len())));
        }
        Cow::Owned(out)
    }

    /// `text` whole, with its secrets replaced by labels; nothing is cut. For what a person
    /// reads in full (the arguments of a held call), not for logs.
    pub(crate) fn redact_whole(&self, text: &str) -> String {
        match self.current() {
            Some(redactor) => redactor.redact(text).text,
            None => UNCHECKED.to_owned(),
        }
    }

    fn current(&self) -> Option<Arc<navak_redact::Redactor>> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .redactor
            .as_ref()
            .map(LiveRedactor::get)
    }

    /// `text` with only the known secret values masked (no rules: a tool's schema has
    /// strings a rule could take for a key), or `None` when none is in it.
    pub(crate) fn mask_known(&self, text: &str) -> Option<String> {
        let known = self
            .inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .known
            .current();
        let masked = known.redact(text, Lang::En);
        (!masked.is_clean()).then_some(masked.text)
    }

    /// One temporary mask for the installed OAuth grant and its live HTTP readers.
    pub(crate) fn scope(&self, value: &Secret) -> Option<navak_redact::ScopedKnown> {
        let known = self
            .inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .known
            .clone();
        known.scope(value.expose_str()?)
    }

    /// Like [`LogRedactor::redact`], owned.
    pub(crate) fn redact_owned(&self, text: String) -> String {
        let changed = match self.redact(&text) {
            Cow::Borrowed(same) if std::ptr::eq(same, text.as_str()) => None,
            other => Some(other.into_owned()),
        };
        changed.unwrap_or(text)
    }

    /// Remembers `value` as secret `name` of `server` and masks it from now on.
    pub(crate) fn learn(&self, server: &ServerName, name: &str, value: &Secret) {
        let Some(text) = value.expose_str() else {
            return;
        };
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let key = (server.clone(), name.to_owned());
        if inner
            .values
            .get(&key)
            .is_some_and(|known| known.expose() == value.expose())
        {
            return;
        }
        inner.values.insert(key, Secret::from(text.to_owned()));
        inner.known.add([text]);
    }

    #[cfg(test)]
    fn known(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .len()
    }
}

/// What stands in for a text that could not be checked: it is not kept at all.
const UNCHECKED: &str = "[text not kept: secret masking is unavailable]";

impl fmt::Debug for LogRedactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let known = self
            .inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values
            .len();
        f.debug_struct("LogRedactor")
            .field("known", &known)
            .finish_non_exhaustive()
    }
}

/// The first `max` bytes of `text`, cut back to a character boundary.
pub(crate) fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A [`SecretSource`] that tells the [`LogRedactor`] every value it hands out, so the values
/// the gateway puts into a server's environment or headers are masked in its logs.
pub(crate) struct LearningSecrets {
    inner: Arc<dyn SecretSource>,
    redactor: Arc<LogRedactor>,
}

impl LearningSecrets {
    pub(crate) fn new(inner: Arc<dyn SecretSource>, redactor: Arc<LogRedactor>) -> Self {
        Self { inner, redactor }
    }
}

impl SecretSource for LearningSecrets {
    fn get(&self, server: &ServerName, name: &str) -> Result<Option<Secret>, SecretError> {
        Ok(self.get_versioned(server, name)?.map(|(value, _)| value))
    }

    fn get_versioned(
        &self,
        server: &ServerName,
        name: &str,
    ) -> Result<Option<(Secret, Option<String>)>, SecretError> {
        let record = self.inner.get_versioned(server, name)?;
        if let Some((value, _)) = &record {
            self.redactor.learn(server, name, value);
        }
        Ok(record)
    }
}

impl fmt::Debug for LearningSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LearningSecrets")
            .field("redactor", &self.redactor)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::MemorySecrets;

    fn server() -> ServerName {
        ServerName::new("fs").unwrap()
    }

    #[test]
    fn learned_values_should_be_masked_even_when_they_do_not_look_like_keys() {
        let redactor = Arc::new(LogRedactor::new(SharedKnown::new()));
        let store = MemorySecrets::new();
        store.insert(server(), "DB_PASS", "plain words here");
        let source = LearningSecrets::new(Arc::new(store), redactor.clone());
        assert_eq!(
            redactor.redact("x plain words here y"),
            "x plain words here y"
        );

        let (value, revision) = source.get_versioned(&server(), "DB_PASS").unwrap().unwrap();
        assert!(revision.is_some());
        assert_eq!(value.expose_str(), Some("plain words here"));
        assert_eq!(
            redactor.redact("x plain words here y"),
            "x ‹secret: known-secret› y"
        );
        for debug in [format!("{redactor:?}"), format!("{source:?}")] {
            assert!(!debug.contains("plain words"), "{debug}");
            assert!(debug.contains("known: 1"), "{debug}");
        }
    }

    #[test]
    fn learned_values_should_reach_the_shared_set_of_the_engine() {
        let known = SharedKnown::new();
        let redactor = Arc::new(LogRedactor::new(known.clone()));
        let store = MemorySecrets::new();
        store.insert(server(), "DB_PASS", "plain words here");
        let source = LearningSecrets::new(Arc::new(store), redactor);
        let _ = source.get(&server(), "DB_PASS").unwrap();

        assert_eq!(known.len(), 1);
        assert_eq!(
            known
                .current()
                .redact("x plain words here y", Lang::En)
                .text,
            "x ‹secret: known-secret› y"
        );
    }

    #[test]
    fn a_new_value_should_replace_the_old_one_of_the_same_secret() {
        let redactor = Arc::new(LogRedactor::new(SharedKnown::new()));
        let store = Arc::new(MemorySecrets::new());
        let source = LearningSecrets::new(store.clone(), redactor.clone());
        store.insert(server(), "TOKEN", "first-value-1");
        let _ = source.get(&server(), "TOKEN").unwrap();
        store.insert(server(), "TOKEN", "second-value-2");
        let _ = source.get(&server(), "TOKEN").unwrap();
        let _ = source.get(&server(), "TOKEN").unwrap();
        assert_eq!(redactor.known(), 1);
        assert!(!redactor.redact("second-value-2").contains("second"));
    }

    #[test]
    fn rules_should_mask_a_bearer_header_and_leave_plain_text_borrowed() {
        let redactor = LogRedactor::new(SharedKnown::new());
        let token = ["abcDEF123", "ghiJKL456", "mnoPQR789"].concat();
        let header = format!("Authorization: Bearer {token}");
        let masked = redactor.redact(&header);
        assert!(!masked.contains(&token), "{masked}");
        assert!(matches!(
            redactor.redact("MCP server fs did not answer within 5s."),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn a_known_value_straddling_the_cut_should_be_masked_before_it() {
        let value = "plain-gateway-value-0001";
        let redactor = LogRedactor::new(SharedKnown::from_known(
            navak_redact::KnownSecrets::from_values([value]),
        ));
        // The value starts 10 bytes before the cut: a cut first would keep its head.
        let text = format!(
            "{}{value}{}",
            "x".repeat(MAX_REDACT_BYTES - 10),
            "y".repeat(100)
        );

        let kept = redactor.redact(&text);

        assert!(kept.len() <= MAX_REDACT_BYTES, "{}", kept.len());
        assert!(!kept.contains("plain-gat"), "{}", &kept[kept.len() - 40..]);
        assert!(kept.starts_with("xxxx"));
    }

    #[test]
    fn many_long_known_values_should_not_let_a_half_cut_one_through() {
        // Long values whose labels are far shorter: masked, the window shrinks well below
        // the kept size, and a value cut by the window's end would be left in plain.
        let values: Vec<String> = (0..60)
            .map(|n| format!("plain-gateway-value-{n:04}-{}", "v".repeat(2_000)))
            .collect();
        let redactor = LogRedactor::new(SharedKnown::from_known(
            navak_redact::KnownSecrets::from_values(values.clone()),
        ));
        let text: String = values.iter().map(|v| format!("{v} ")).collect();
        assert!(text.len() > MAX_REDACT_BYTES + navak_redact::MAX_HOLD);

        let kept = redactor.redact(&text);

        assert!(kept.len() <= MAX_REDACT_BYTES, "{}", kept.len());
        assert!(!kept.contains("plain-gateway"), "{kept}");
        assert!(!kept.contains("vvvvvvvv"), "{kept}");
        assert!(kept.contains("known-secret"), "{kept}");
    }

    #[test]
    fn a_long_clean_text_should_be_cut_and_a_short_one_kept_as_it_is() {
        let redactor = LogRedactor::new(SharedKnown::new());
        let long = "z".repeat(MAX_REDACT_BYTES * 2);
        assert_eq!(redactor.redact(&long).len(), MAX_REDACT_BYTES);
        assert!(matches!(redactor.redact("short"), Cow::Borrowed("short")));
    }

    #[test]
    fn without_rules_no_text_should_be_kept() {
        let redactor = LogRedactor::with_rules(
            Rules::from_toml("not toml ["),
            SharedKnown::from_known(navak_redact::KnownSecrets::from_values([
                "plain-gateway-value-0001",
            ])),
        );
        assert_eq!(redactor.redact("plain words"), UNCHECKED);
        assert_eq!(redactor.redact_whole("plain words"), UNCHECKED);
    }

    #[test]
    fn cut_should_stop_on_a_character_boundary() {
        assert_eq!(cut("€€", 4), "€");
        assert_eq!(cut("ab", 4), "ab");
    }
}

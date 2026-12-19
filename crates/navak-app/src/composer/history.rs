//! `Up` and `Down` through the session's earlier messages.
//!
//! The entries are the messages the user sent, as the feed shows them,
//! oldest first. `Up` in an empty field takes the newest; each further
//! `Up` an older one, `Down` a newer one, and past the newest the field is
//! empty again. Walking only goes on while the field holds the entry it
//! recalled: once the user edits it, the keys are the field's again (the
//! caret moves between lines), and the edit is a new message. The entries
//! themselves never change: they are what was sent.

/// Where the walk stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct History {
    /// Index of the recalled entry, counted from the newest (0 = newest).
    at: Option<usize>,
    /// The text the field holds since the last recall.
    recalled: Option<String>,
}

/// A step through the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// `Up`: an older message.
    Older,
    /// `Down`: a newer one.
    Newer,
}

impl History {
    /// No walk under way.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the key belongs to the history now: the field is empty, or
    /// holds the entry last recalled, unchanged.
    pub fn owns_keys(&self, field: &str) -> bool {
        field.is_empty() || self.recalled.as_deref() == Some(field)
    }

    /// One step; `entries` are the sent messages, oldest first. Returns the
    /// text for the field, or `None` when the key is the field's (an edited
    /// text, or nothing further that way).
    pub fn step(&mut self, step: Step, field: &str, entries: &[String]) -> Option<String> {
        self.step_with(step, field, |n| entries.iter().rev().nth(n).cloned())
    }

    /// [`Self::step`] with the entries given one at a time: `nth_newest(n)`
    /// is the `n`-th message from the newest (0 = newest).
    pub fn step_with(
        &mut self,
        step: Step,
        field: &str,
        nth_newest: impl FnOnce(usize) -> Option<String>,
    ) -> Option<String> {
        if !self.owns_keys(field) {
            self.at = None;
            self.recalled = None;
            return None;
        }
        if field.is_empty() && self.recalled.is_none() {
            self.at = None;
        }
        let next = match (step, self.at) {
            (Step::Older, None) => 0,
            (Step::Older, Some(at)) => at + 1,
            (Step::Newer, None) => return None,
            (Step::Newer, Some(0)) => {
                // Past the newest: back to an empty field.
                self.at = None;
                self.recalled = None;
                return Some(String::new());
            }
            (Step::Newer, Some(at)) => at - 1,
        };
        let text = nth_newest(next)?;
        self.at = Some(next);
        self.recalled = Some(text.clone());
        Some(text)
    }

    /// The field was emptied or sent: the next `Up` starts at the newest.
    pub fn reset(&mut self) {
        self.at = None;
        self.recalled = None;
    }
}

/// The messages of a session's feed the history walks.
pub trait UserMessages {
    /// Entries of the feed.
    fn entries(&self) -> usize;
    /// The text of entry `index` when it is a message the user sent and the
    /// feed holds it whole.
    fn user_text(&self, index: usize) -> Option<&str>;
}

/// One step of `history` through the messages of `feed`; the text for the
/// field, or `None` when the key is the field's.
pub fn recall(
    history: &mut History,
    step: Step,
    field: &str,
    feed: &impl UserMessages,
) -> Option<String> {
    // From the newest back to the one asked for, copying only that one: a
    // keypress must not walk or copy the whole loaded feed.
    history.step_with(step, field, |n| {
        (0..feed.entries())
            .rev()
            .filter_map(|index| feed.user_text(index))
            .nth(n)
            .map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent() -> Vec<String> {
        ["первое", "второе", "третье"].map(str::to_owned).to_vec()
    }

    #[test]
    fn up_walks_back_from_the_newest_and_down_comes_back_to_empty() {
        let entries = sent();
        let mut history = History::new();
        let mut field = String::new();
        for want in ["третье", "второе", "первое"] {
            field = history.step(Step::Older, &field, &entries).expect("older");
            assert_eq!(field, want);
        }
        assert_eq!(
            history.step(Step::Older, &field, &entries),
            None,
            "nothing older"
        );
        for want in ["второе", "третье", ""] {
            field = history.step(Step::Newer, &field, &entries).expect("newer");
            assert_eq!(field, want);
        }
        assert_eq!(history.step(Step::Newer, &field, &entries), None);
    }

    #[test]
    fn an_edited_entry_leaves_the_keys_to_the_field_and_the_entries_as_they_were() {
        let entries = sent();
        let mut history = History::new();
        let recalled = history.step(Step::Older, "", &entries).expect("newest");
        let edited = format!("{recalled} и ещё");
        assert!(!history.owns_keys(&edited));
        assert_eq!(history.step(Step::Older, &edited, &entries), None);
        assert_eq!(entries, sent(), "the history changed with the edit");
        // Emptied, it starts at the newest again.
        assert_eq!(
            history.step(Step::Older, "", &entries).as_deref(),
            Some("третье")
        );
    }

    /// A feed of user messages and agent replies, counting what is read.
    struct Counted {
        entries: Vec<Option<String>>,
        reads: std::cell::Cell<usize>,
    }

    impl UserMessages for Counted {
        fn entries(&self) -> usize {
            self.entries.len()
        }
        fn user_text(&self, index: usize) -> Option<&str> {
            self.reads.set(self.reads.get() + 1);
            self.entries.get(index)?.as_deref()
        }
    }

    #[test]
    fn one_step_reads_only_the_messages_it_passes() {
        let feed = Counted {
            entries: (0..10_000)
                .map(|n| (n % 2 == 0).then(|| format!("сообщение {n}")))
                .collect(),
            reads: std::cell::Cell::new(0),
        };
        let mut history = History::new();
        let newest = recall(&mut history, Step::Older, "", &feed);
        assert_eq!(newest.as_deref(), Some("сообщение 9998"));
        assert!(
            feed.reads.get() <= 4,
            "one step read {} entries of the feed",
            feed.reads.get()
        );
        feed.reads.set(0);
        let field = newest.unwrap_or_default();
        let older = recall(&mut history, Step::Older, &field, &feed);
        assert_eq!(older.as_deref(), Some("сообщение 9996"));
        assert!(feed.reads.get() <= 8, "{} entries read", feed.reads.get());
        let field = older.unwrap_or_default();
        let newer = recall(&mut history, Step::Newer, &field, &feed);
        assert_eq!(newer.as_deref(), Some("сообщение 9998"));
    }

    #[test]
    fn a_field_with_its_own_text_never_walks() {
        let mut history = History::new();
        assert_eq!(history.step(Step::Older, "черновик", &sent()), None);
        assert_eq!(history.step(Step::Older, "", &[]), None, "no messages yet");
    }
}

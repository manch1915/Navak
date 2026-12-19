//! What goes into the index: session events turned into redacted, capped documents.

use navak_redact::{MAX_HOLD, Redactor};

/// Most bytes of a tool's output that are indexed. Longer output is cut at a character
/// boundary; the cut keeps the index small and lowers the chance of indexing a long
/// secret the rules do not know.
pub const TOOL_OUTPUT_CAP: usize = 2048;

/// Who produced an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// A message from the owner.
    User,
    /// A message from the agent.
    Assistant,
    /// A tool call: its name and arguments (command, path, pattern).
    ToolCall,
    /// What a tool returned.
    ToolOutput,
}

impl Role {
    /// The value stored in the index.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::ToolCall => "tool_call",
            Self::ToolOutput => "tool_output",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "tool_call" => Self::ToolCall,
            "tool_output" => Self::ToolOutput,
            _ => return None,
        })
    }
}

/// The session all events of one [`PreparedSession`] belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta {
    /// Session id; reindexing the same id replaces the session's documents.
    pub session: String,
    /// Agent CLI, such as `claude` or `codex`.
    pub agent: String,
    /// Project (working directory) as the caller names it; filters match it exactly.
    pub project: String,
}

/// One already parsed event of a session transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// Where the event is in the transcript (for instance the line number or byte offset),
    /// returned with a hit so the session can be opened at that place.
    pub position: u64,
    /// When it happened, Unix seconds.
    pub time: i64,
    /// Who produced it.
    pub role: Role,
    /// Tool name for tool calls and outputs.
    pub tool: Option<String>,
    /// The text: the message, the tool call's arguments or the tool's output.
    pub text: String,
}

/// One document ready for the index, text already redacted and capped.
#[derive(Debug, Clone)]
pub(crate) struct PreparedDoc {
    pub(crate) position: u64,
    pub(crate) time: i64,
    pub(crate) role: Role,
    pub(crate) tool: String,
    pub(crate) text: String,
}

/// A session's events turned into index documents.
///
/// Building one is the only way to get text into the index, and it always passes the
/// text through the [`Redactor`]: the index never holds a secret the redactor finds.
/// Tool output is cut to [`TOOL_OUTPUT_CAP`] bytes after masking, so a secret that
/// straddles the cut is masked whole rather than left as a fragment. Events with blank
/// text are dropped.
#[derive(Debug, Clone)]
pub struct PreparedSession {
    pub(crate) meta: SessionMeta,
    pub(crate) docs: Vec<PreparedDoc>,
    known_redactions: bool,
}

impl PreparedSession {
    /// Redacts and caps the events of `meta`'s session.
    pub fn new(
        meta: SessionMeta,
        events: impl IntoIterator<Item = Event>,
        redactor: &Redactor,
    ) -> Self {
        let mut known_redactions = false;
        let docs = events
            .into_iter()
            .filter(|e| !e.text.trim().is_empty())
            .map(|e| PreparedDoc {
                text: {
                    let (text, protected) = redact(&e.text, e.role, redactor);
                    known_redactions |= protected;
                    text
                },
                position: e.position,
                time: e.time,
                role: e.role,
                tool: e.tool.unwrap_or_default(),
            })
            .collect();
        Self {
            meta,
            docs,
            known_redactions,
        }
    }

    /// Whether a known-value mask participated in preparing these records, including
    /// labels cut at the tool-output boundary.
    pub fn has_known_redactions(&self) -> bool {
        self.known_redactions
    }

    /// The session these documents belong to.
    pub fn meta(&self) -> &SessionMeta {
        &self.meta
    }

    /// How many documents will be written.
    pub fn len(&self) -> usize {
        self.docs.len()
    }

    /// Whether there is nothing to write.
    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }
}

fn redact(text: &str, role: Role, redactor: &Redactor) -> (String, bool) {
    if role != Role::ToolOutput {
        let masked = redactor.redact(text);
        let protected = masked
            .spans
            .iter()
            .any(|s| &*s.rule == navak_redact::KNOWN_SECRET);
        return (masked.text, protected);
    }
    // Mask a window well past the cap so a secret that starts before the cut is seen
    // whole (a private key block runs a few kilobytes), then cut the masked text.
    let lookahead = redactor.known().hold().max(MAX_HOLD);
    let window = &text[..floor_boundary(text, TOOL_OUTPUT_CAP.saturating_add(lookahead))];
    let masked = redactor.redact(window);
    let mut previous = 0;
    let mut rendered = 0;
    let mut protected = false;
    for span in &masked.spans {
        rendered += span.range.start - previous;
        if rendered >= TOOL_OUTPUT_CAP {
            break;
        }
        protected |= &*span.rule == navak_redact::KNOWN_SECRET;
        rendered += redactor.lang().label(&span.rule).len();
        previous = span.range.end;
    }
    let text = if window.len() >= TOOL_OUTPUT_CAP.saturating_add(lookahead).saturating_sub(3)
        && let Some(mut cut) = redactor.known().incomplete_suffix(window)
    {
        for span in &masked.spans {
            if span.range.end > cut {
                cut = cut.min(span.range.start);
            }
        }
        let mut safe = redactor.redact(&window[..cut]).text;
        protected |= safe.len() < TOOL_OUTPUT_CAP;
        safe.push_str(&redactor.lang().label(navak_redact::KNOWN_SECRET));
        safe
    } else {
        masked.text
    };
    (bound_tool_text(text), protected)
}

/// Bound a stored tool field after masking. Previously rendered labels are plain text
/// when another mask is applied. A cut inside an old or new label omits that whole
/// label, including labels nested by successive passes.
pub(crate) fn bound_tool_text(mut text: String) -> String {
    if text.len() <= TOOL_OUTPUT_CAP {
        return text;
    }
    let end = floor_boundary(&text, TOOL_OUTPUT_CAP);
    let mut depth = 0;
    let mut outer = end;
    for (at, ch) in text[..end].char_indices() {
        if ch == '‹' && (text[at..].starts_with("‹secret: ") || text[at..].starts_with("‹секрет: "))
        {
            if depth == 0 {
                outer = at;
            }
            depth += 1;
        } else if ch == '›' && depth > 0 {
            depth -= 1;
        }
    }
    text.truncate(if depth == 0 { end } else { outer });
    text
}

/// The largest char boundary of `s` not past `at`.
fn floor_boundary(s: &str, at: usize) -> usize {
    if at >= s.len() {
        return s.len();
    }
    let mut i = at;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use navak_redact::{KnownSecrets, Lang, Rules};

    use super::*;

    fn redactor(secret: &str) -> Redactor {
        Redactor::new(
            Rules::builtin().unwrap(),
            KnownSecrets::from_values([secret]),
            Lang::En,
        )
    }

    fn event(role: Role, text: String) -> Event {
        Event {
            position: 1,
            time: 0,
            role,
            tool: Some("Bash".into()),
            text,
        }
    }

    fn meta() -> SessionMeta {
        SessionMeta {
            session: "s".into(),
            agent: "claude".into(),
            project: "p".into(),
        }
    }

    #[test]
    fn tool_output_is_capped_on_a_char_boundary() {
        let r = redactor("unused-secret-value");
        let text = "ж".repeat(5000);
        let p = PreparedSession::new(meta(), [event(Role::ToolOutput, text)], &r);
        let t = &p.docs[0].text;
        assert!(t.len() <= TOOL_OUTPUT_CAP && t.len() > TOOL_OUTPUT_CAP - 4);
    }

    #[test]
    fn a_secret_across_the_cap_leaves_no_fragment() {
        let secret = "zq9-known-secret-value-xy7";
        let r = redactor(secret);
        let text = format!("{}{secret} tail", "a ".repeat(TOOL_OUTPUT_CAP / 2 - 5));
        let p = PreparedSession::new(meta(), [event(Role::ToolOutput, text)], &r);
        assert!(!p.docs[0].text.contains("zq9-known"), "{}", p.docs[0].text);
    }

    #[test]
    fn blank_events_are_dropped_and_messages_are_not_capped() {
        let r = redactor("unused-secret-value");
        let long = "word ".repeat(1000);
        let p = PreparedSession::new(
            meta(),
            [
                event(Role::User, "  \n".into()),
                event(Role::User, long.clone()),
            ],
            &r,
        );
        assert_eq!(p.len(), 1);
        assert_eq!(p.docs[0].text, long);
    }
}
